//! Runs the `Effect`s that WebSocket events return, plus the engine's
//! throttled and periodic REST work: mark-as-read, team unreads, presence,
//! sidebar categories and the sidebar intents.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mm_api::{ApiError, ChannelType, Client, SidebarCategory};
use tokio::time::Instant;

use super::{Engine, describe};
use crate::events::Effect;
use crate::sidebar::build_sidebar;

/// The system clock in milliseconds since the epoch.
pub(super) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// At most one call per key per `window`. A call refused inside the window
/// is kept pending and becomes due when the window ends, so the last
/// request is never lost.
pub(super) struct Throttle<K> {
    window: Duration,
    last: HashMap<K, Instant>,
    pending: HashSet<K>,
}

impl<K: Hash + Eq + Clone> Throttle<K> {
    pub(super) fn new(window: Duration) -> Throttle<K> {
        Throttle {
            window,
            last: HashMap::new(),
            pending: HashSet::new(),
        }
    }

    /// True (and recorded) if a call for `key` may run now; otherwise the
    /// call is queued until the window ends.
    pub(super) fn admit(&mut self, key: K, now: Instant) -> bool {
        if self
            .last
            .get(&key)
            .is_some_and(|at| now < *at + self.window)
        {
            self.pending.insert(key);
            return false;
        }
        self.note(key, now);
        true
    }

    /// True (and recorded) if a call for `key` may run now. A refused call
    /// is dropped, not queued: for calls whose late copy is worthless.
    pub(super) fn admit_or_drop(&mut self, key: K, now: Instant) -> bool {
        if self
            .last
            .get(&key)
            .is_some_and(|at| now < *at + self.window)
        {
            return false;
        }
        self.note(key, now);
        true
    }

    /// Changes the window; calls already recorded keep their times.
    pub(super) fn set_window(&mut self, window: Duration) {
        self.window = window;
    }

    /// Records a call made without asking (it also satisfies a pending one).
    pub(super) fn note(&mut self, key: K, now: Instant) {
        self.pending.remove(&key);
        self.last.insert(key, now);
    }

    /// When the earliest pending call becomes due.
    pub(super) fn next_due(&self) -> Option<Instant> {
        self.pending
            .iter()
            .filter_map(|k| self.last.get(k))
            .map(|at| *at + self.window)
            .min()
    }

    /// Pending calls that are due at `now`, recorded as made.
    pub(super) fn take_due(&mut self, now: Instant) -> Vec<K> {
        let due: Vec<K> = self
            .pending
            .iter()
            .filter(|k| self.last.get(*k).is_none_or(|at| *at + self.window <= now))
            .cloned()
            .collect();
        for key in &due {
            self.note(key.clone(), now);
        }
        due
    }

    /// A call made for `key` failed: queue it again for the end of its
    /// window.
    pub(super) fn retry(&mut self, key: K) {
        self.pending.insert(key);
    }

    /// A due call for `key` was not made after all: the next one is
    /// admitted at once.
    pub(super) fn forget(&mut self, key: &K) {
        self.pending.remove(key);
        self.last.remove(key);
    }

    pub(super) fn clear(&mut self) {
        self.last.clear();
        self.pending.clear();
    }
}

impl Engine {
    /// The result of a call that may fail without stopping the caller: a 401
    /// still signs out (`Err`); anything else is logged, shown as the error
    /// and gives `None`.
    pub(super) fn optional<T>(
        &mut self,
        result: Result<T, ApiError>,
    ) -> Result<Option<T>, ApiError> {
        match result {
            Ok(value) => Ok(Some(value)),
            Err(ApiError::Unauthorized) => Err(ApiError::Unauthorized),
            Err(error) => {
                tracing::warn!(%error, "optional request failed; continuing");
                self.error = Some(describe(&error));
                self.emit();
                Ok(None)
            }
        }
    }

    /// Runs effects in order. A 401 stops at once; other failures are
    /// reported after the rest ran. Success of a REST call clears the error.
    pub(super) async fn run_effects(
        &mut self,
        client: &Client,
        effects: Vec<Effect>,
    ) -> Result<(), ApiError> {
        let mut failure = None;
        let mut called = false;
        for effect in effects {
            match self.run_effect(client, effect).await {
                Ok(made_call) => called |= made_call,
                Err(ApiError::Unauthorized) => return Err(ApiError::Unauthorized),
                Err(error) => failure = Some(error),
            }
        }
        match failure {
            Some(error) => Err(error),
            None => {
                if called {
                    self.error = None;
                }
                Ok(())
            }
        }
    }

    /// Runs one effect; `Ok(true)` when it made a REST call that counts as a
    /// success worth clearing an error for.
    async fn run_effect(&mut self, client: &Client, effect: Effect) -> Result<bool, ApiError> {
        match effect {
            Effect::FetchChannel(id) => self.fetch_channel(client, &id).await.map(|()| true),
            Effect::RefetchCategories(team) => self.refetch_categories(client, &team).await,
            Effect::FetchMissingUsers => self.fetch_missing_users(client).await.map(|()| false),
            Effect::MarkViewed(id) => self.mark_viewed(client, id).await,
            Effect::RefreshTeamUnreads => self.refresh_team_unreads(client).await,
            Effect::ReloadOpenChannelElsewhere => self.open_default(client).await.map(|()| true),
            Effect::MarkThreadRead(id) => self.mark_thread_read(client, &id).await,
            Effect::RefreshThreadTotals => self.refresh_thread_totals(client).await,
            Effect::FetchThread(id) => self.fetch_thread(client, &id).await,
            Effect::Notify(notice) => {
                self.notify(notice);
                Ok(false)
            }
            Effect::NotifyUnloaded {
                post,
                mentions,
                meta,
                team_id,
            } => {
                self.notify_unloaded(client, &post, &mentions, &meta, &team_id)
                    .await
            }
        }
    }

    /// The current team's default channel: the first channel of the first
    /// non-empty section, else its first Open channel, else any known one.
    fn default_channel(&self) -> Option<String> {
        let team = self.store.current_team.as_deref()?;
        let first_listed = build_sidebar(&self.store, team)
            .into_iter()
            .flat_map(|s| s.channels)
            .map(|c| c.id)
            .next();
        if first_listed.is_some() {
            return first_listed;
        }
        let ids = self.store.team_channels.get(team)?;
        let kind_of = |id: &String| self.store.channels.get(id).map(|c| c.kind);
        ids.iter()
            .find(|id| kind_of(id) == Some(ChannelType::Open))
            .or_else(|| {
                ids.iter()
                    .find(|id| kind_of(id).is_some_and(|k| k != ChannelType::Unknown))
            })
            .cloned()
    }

    pub(super) async fn open_default(&mut self, client: &Client) -> Result<(), ApiError> {
        match self.default_channel() {
            Some(channel_id) => self.show_channel(client, channel_id).await,
            None => {
                self.store.open_channel = None;
                self.emit();
                Ok(())
            }
        }
    }

    /// Fetches a channel and my membership and lists it: in its team, or for
    /// a DM/GM in every loaded team. Then loads users and categories.
    async fn fetch_channel(&mut self, client: &Client, id: &str) -> Result<(), ApiError> {
        let channel = client.channel(id).await?;
        let member = client.my_channel_member(id).await?;
        if channel.delete_at > 0 {
            return Ok(());
        }
        let teams: Vec<String> = if channel.team_id.is_empty() {
            self.store.team_channels.keys().cloned().collect()
        } else if self.store.team_channels.contains_key(&channel.team_id) {
            vec![channel.team_id.clone()]
        } else {
            // A team not loaded yet lists it when it loads.
            return self.refresh_team_unreads(client).await.map(|_| ());
        };
        for team in &teams {
            let list = self.store.team_channels.entry(team.clone()).or_default();
            if !list.iter().any(|c| c == id) {
                list.push(id.to_string());
            }
        }
        let category_team = if channel.team_id.is_empty() {
            self.store.current_team.clone()
        } else {
            Some(channel.team_id.clone())
        };
        self.store.members.insert(id.to_string(), member);
        self.store.channels.insert(id.to_string(), channel);
        self.emit();
        self.fetch_missing_users(client).await?;
        if let Some(team) = category_team {
            self.refetch_categories(client, &team).await?;
        }
        Ok(())
    }

    /// Refetches a loaded team's categories; `Ok(false)` if it isn't loaded.
    async fn refetch_categories(&mut self, client: &Client, team: &str) -> Result<bool, ApiError> {
        if !self.store.team_channels.contains_key(team) {
            return Ok(false);
        }
        let me = self
            .store
            .me
            .as_ref()
            .map(|m| m.id.clone())
            .unwrap_or_default();
        let categories = client.sidebar_categories(&me, team).await?;
        self.store.categories.insert(team.to_string(), categories);
        self.emit();
        Ok(true)
    }

    /// Tells the server a channel was viewed, throttled per channel.
    pub(super) async fn mark_viewed(
        &mut self,
        client: &Client,
        id: String,
    ) -> Result<bool, ApiError> {
        if !self.store.channels.contains_key(&id)
            || !self.view_throttle.admit(id.clone(), Instant::now())
        {
            return Ok(false);
        }
        let result = client.view_channel(&id, None).await;
        if result.is_err() {
            self.view_throttle.retry(id);
        }
        result.map(|()| true)
    }

    pub(super) async fn refresh_team_unreads(&mut self, client: &Client) -> Result<bool, ApiError> {
        if !self.unreads_throttle.admit((), Instant::now()) {
            return Ok(false);
        }
        self.fetch_team_unreads(client).await.map(|()| true)
    }

    pub(super) async fn fetch_team_unreads(&mut self, client: &Client) -> Result<(), ApiError> {
        self.store.team_unreads = client
            .my_teams_unread()
            .await?
            .into_iter()
            .map(|t| (t.team_id.clone(), t))
            .collect();
        self.emit();
        Ok(())
    }

    /// The other participants of the current team's Direct channels.
    fn dm_partners(&self) -> Vec<String> {
        let me = self
            .store
            .me
            .as_ref()
            .map(|m| m.id.as_str())
            .unwrap_or_default();
        let team = self.store.current_team.as_deref().unwrap_or_default();
        let mut ids: Vec<String> = self
            .store
            .team_channels
            .get(team)
            .into_iter()
            .flatten()
            .filter_map(|id| self.store.channels.get(id))
            .filter(|c| c.kind == ChannelType::Direct)
            .filter_map(|c| c.name.split("__").find(|part| *part != me))
            .map(str::to_string)
            .collect();
        ids.sort();
        ids.dedup();
        ids
    }

    /// Polls DM partners' presence and my own status (DND silences
    /// notifications).
    pub(super) async fn poll_presence(&mut self, client: &Client) -> Result<(), ApiError> {
        let mut ids = self.dm_partners();
        ids.extend(self.store.me.as_ref().map(|me| me.id.clone()));
        if ids.is_empty() {
            return Ok(());
        }
        for status in client.user_statuses(&ids).await? {
            self.store.statuses.insert(status.user_id, status.status);
        }
        self.emit();
        Ok(())
    }

    /// The earliest of the presence poll, pending throttled calls and the
    /// next typing expiry.
    pub(super) fn next_tick(&self) -> Option<Instant> {
        [
            self.presence_at,
            self.store.typing.next_expiry().map(Instant::from_std),
            self.view_throttle.next_due(),
            self.unreads_throttle.next_due(),
            self.thread_read_throttle.next_due(),
            self.totals_throttle.next_due(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    pub(super) async fn tick(&mut self) {
        if self.store.typing.prune(std::time::Instant::now()) {
            self.emit();
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let now = Instant::now();
        let result = async {
            if self.presence_at.is_some_and(|at| at <= now) {
                self.presence_at = Some(now + self.config.presence_interval);
                self.poll_presence(&client).await?;
            }
            // Flush every due mark-as-read; a failed one is queued again.
            let mut failure = Ok(());
            for id in self.view_throttle.take_due(now) {
                if !self.store.channels.contains_key(&id) {
                    continue;
                }
                if let Err(error) = client.view_channel(&id, None).await {
                    self.view_throttle.retry(id);
                    failure = Err(error);
                }
            }
            failure?;
            if !self.unreads_throttle.take_due(now).is_empty() {
                self.fetch_team_unreads(&client).await?;
            }
            self.flush_thread_calls(&client, now).await
        }
        .await;
        if let Err(error) = result {
            self.rest_failed(error);
        }
    }

    /// Focus regained marks the open channel and the open thread read if
    /// they have anything unread.
    pub(super) async fn window_focused(&mut self, focused: bool) {
        self.store.focused = focused;
        let (true, Some(client)) = (focused, self.client.clone()) else {
            return;
        };
        if let Some(open) = self.store.open_channel.clone() {
            let unread = self.store.channel_unread(&open);
            if unread.unread || unread.mentions > 0 {
                self.store.apply_viewed(&open, now_ms());
                self.emit();
                if let Err(error) = self.mark_viewed(&client, open).await {
                    return self.rest_failed(error);
                }
            }
        }
        if let Err(error) = self.focus_open_thread(&client).await {
            self.rest_failed(error);
        }
    }

    /// Flips a category's collapsed flag; returns the updated category.
    fn flip_collapsed(&mut self, id: &str) -> Option<SidebarCategory> {
        let category = self
            .store
            .categories
            .values_mut()
            .flat_map(|set| set.categories.iter_mut())
            .find(|c| c.id == id)?;
        category.collapsed = !category.collapsed;
        Some(category.clone())
    }

    /// Optimistically flips the flag, then saves it; reverts on failure.
    pub(super) async fn toggle_category(&mut self, id: String) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some(category) = self.flip_collapsed(&id) else {
            return;
        };
        self.emit();
        match self.save_collapsed(&client, &category).await {
            Ok(()) => self.error = None,
            Err(error) => {
                self.flip_collapsed(&id);
                self.rest_failed(error);
            }
        }
    }

    /// Saves `local`'s collapsed flag onto a fresh copy of its team's
    /// categories, so changes made elsewhere aren't overwritten; then keeps
    /// that copy.
    async fn save_collapsed(
        &mut self,
        client: &Client,
        local: &SidebarCategory,
    ) -> Result<(), ApiError> {
        let me = self
            .store
            .me
            .as_ref()
            .map(|m| m.id.clone())
            .unwrap_or_default();
        let mut fresh = client.sidebar_categories(&me, &local.team_id).await?;
        if let Some(category) = fresh.categories.iter_mut().find(|c| c.id == local.id) {
            category.collapsed = local.collapsed;
            client.update_sidebar_category(category).await?;
        }
        // Gone meanwhile: nothing to save, but show the server's categories.
        self.store.categories.insert(local.team_id.clone(), fresh);
        self.emit();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn throttle_admits_once_per_window_and_keeps_the_last_call() {
        let window = Duration::from_secs(2);
        let mut t = Throttle::new(window);
        let t0 = Instant::now();
        assert!(t.admit("a", t0));
        assert!(t.admit("b", t0));
        assert_eq!(t.next_due(), None);
        assert!(!t.admit("a", t0 + Duration::from_millis(500)));
        assert!(!t.admit("a", t0 + Duration::from_millis(900)));
        assert_eq!(t.next_due(), Some(t0 + window));
        assert!(t.take_due(t0 + Duration::from_secs(1)).is_empty());
        assert_eq!(t.take_due(t0 + window), ["a"]);
        assert_eq!(t.next_due(), None);
        // The flushed call starts a new window.
        assert!(!t.admit("a", t0 + window + Duration::from_secs(1)));
        assert!(t.admit("a", t0 + window * 2));
    }

    #[test]
    fn throttle_retry_queues_a_failed_call_for_the_next_window() {
        let window = Duration::from_secs(2);
        let mut t = Throttle::new(window);
        let t0 = Instant::now();
        assert!(t.admit("a", t0));
        assert!(!t.admit("a", t0));
        assert_eq!(t.take_due(t0 + window), ["a"]);
        // The flushed call failed.
        t.retry("a");
        assert_eq!(t.next_due(), Some(t0 + window * 2));
        assert!(t.take_due(t0 + window).is_empty());
        assert_eq!(t.take_due(t0 + window * 2), ["a"]);
    }

    #[test]
    fn throttle_admit_or_drop_queues_nothing_and_follows_the_window() {
        let t0 = Instant::now();
        let mut t = Throttle::new(Duration::from_secs(5));
        assert!(t.admit_or_drop("a", t0));
        assert!(!t.admit_or_drop("a", t0 + Duration::from_secs(1)));
        assert_eq!(t.next_due(), None);
        t.set_window(Duration::from_secs(1));
        assert!(t.admit_or_drop("a", t0 + Duration::from_secs(1)));
    }

    #[test]
    fn throttle_note_satisfies_pending_and_zero_window_never_waits() {
        let t0 = Instant::now();
        let mut t = Throttle::new(Duration::from_secs(5));
        t.note((), t0);
        assert!(!t.admit((), t0));
        t.note((), t0 + Duration::from_secs(1));
        assert_eq!(t.next_due(), None);
        let mut z = Throttle::new(Duration::ZERO);
        assert!(z.admit(1, t0));
        assert!(z.admit(1, t0));
    }
}
