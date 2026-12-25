//! The session lifecycle: startup from a saved token, sign-in, the initial
//! load, expiry, reset and sign-out.

use mm_api::{ApiError, Client, User};
use tokio::time::Instant;

use super::{EXPIRED_NOTICE, Engine, TimerKind, describe};
use crate::session::SavedSession;
use crate::store::Store;
use crate::view::{ConnState, SessionState};

const WRONG_PASSWORD_NOTICE: &str = "Wrong username or password";

impl Engine {
    /// Forgets everything about the signed-in session (not the saved token).
    fn reset(&mut self) {
        self.client = None;
        self.store = Store::default();
        self.paging.clear();
        self.ws = None;
        self.timer = None;
        self.catch_up_timer = None;
        self.resume_attempt = 0;
        self.reconnect_attempt = 0;
        self.catch_up_attempt = 0;
        self.catch_up_since = None;
        self.fresh_load = false;
        self.error = None;
        self.conn = ConnState::Offline;
        self.hello_seen = false;
        self.drops_before_hello = 0;
        self.presence_at = None;
        self.view_throttle.clear();
        self.unreads_throttle.clear();
        self.thread_read_throttle.clear();
        self.totals_throttle.clear();
        self.thread_read_due = false;
        self.thread_reads = Default::default();
        self.media.reset();
        self.interactions = Default::default();
    }

    /// The token was rejected: clear it and ask for a new sign-in.
    pub(super) fn expire(&mut self) {
        tracing::info!("session rejected by server; signing out");
        self.config.token_store.clear();
        self.reset();
        self.set_session(SessionState::LoggedOut {
            notice: Some(EXPIRED_NOTICE.to_string()),
        });
    }

    /// Records the signed-in user (the client must be set) and this app's
    /// reply-mode choice for that account on this server.
    fn set_me(&mut self, me: User) {
        if let Some(client) = &self.client {
            let settings = self.config.settings.load();
            self.store.local_reply_mode = settings.reply_mode(client.server_url().as_str(), &me.id);
        }
        self.store.users.insert(me.id.clone(), me.clone());
        self.session = SessionState::LoggedIn {
            username: me.username.clone(),
        };
        self.store.me = Some(me);
    }

    pub(super) async fn startup(&mut self) {
        let Some(saved) = self.config.token_store.load() else {
            self.session = SessionState::LoggedOut { notice: None };
            return;
        };
        self.last_server = Some(saved.server.clone());
        match Client::new(&saved.server) {
            Ok(client) => {
                self.client = Some(client.with_token(saved.token));
                self.resume().await;
            }
            Err(error) => {
                tracing::warn!(%error, "saved session has an unusable server url");
                self.config.token_store.clear();
                self.session = SessionState::LoggedOut { notice: None };
            }
        }
    }

    /// Fetches `users/me` (unless signed in already) and runs the initial
    /// load; on a non-401 failure retries with the backoff.
    pub(super) async fn resume(&mut self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if !matches!(self.session, SessionState::LoggedIn { .. }) {
            match client.me().await {
                Ok(me) => self.set_me(me),
                Err(error) => return self.resume_failed(error),
            }
        }
        if let Err(error) = self.initial_load().await {
            self.resume_failed(error);
        }
    }

    fn resume_failed(&mut self, error: ApiError) {
        if error == ApiError::Unauthorized {
            return self.expire();
        }
        tracing::warn!(%error, "initial load failed; will retry");
        self.error = Some(describe(&error));
        self.resume_attempt += 1;
        let delay = self.config.backoff.delay(self.resume_attempt);
        self.timer = Some((Instant::now() + delay, TimerKind::Resume));
    }

    pub(super) async fn login(
        &mut self,
        server: &str,
        login_id: &str,
        password: &str,
        mfa: Option<&str>,
    ) {
        self.reset();
        self.set_session(SessionState::LoggingIn);
        let mut client = match Client::new(server) {
            Ok(client) => {
                self.last_server = Some(client.server_url().to_string());
                client
            }
            Err(error) => {
                return self.set_session(SessionState::LoggedOut {
                    notice: Some(describe(&error)),
                });
            }
        };
        let me = match client.login(login_id, password, mfa).await {
            Ok(me) => me,
            Err(ApiError::MfaRequired) => return self.set_session(SessionState::MfaNeeded),
            Err(ApiError::Unauthorized) => {
                return self.set_session(SessionState::LoggedOut {
                    notice: Some(WRONG_PASSWORD_NOTICE.to_string()),
                });
            }
            Err(error) => {
                tracing::warn!(%error, "login failed");
                return self.set_session(SessionState::LoggedOut {
                    notice: Some(describe(&error)),
                });
            }
        };
        let saved = SavedSession {
            server: client.server_url().to_string(),
            token: client.token().unwrap_or_default().to_string(),
        };
        if let Err(error) = self.config.token_store.save(&saved) {
            tracing::warn!(%error, "could not save the session");
        }
        self.client = Some(client);
        self.set_me(me);
        self.emit();
        self.resume().await;
    }

    async fn initial_load(&mut self) -> Result<(), ApiError> {
        let client = self.client.clone().ok_or(ApiError::Unauthorized)?;
        let mut teams = client.my_teams().await?;
        teams.sort_by(|a, b| {
            a.display_name
                .to_lowercase()
                .cmp(&b.display_name.to_lowercase())
                .then_with(|| a.id.cmp(&b.id))
        });
        self.store.teams = teams;
        let current_ok = self
            .store
            .current_team
            .as_ref()
            .is_some_and(|id| self.store.teams.iter().any(|t| &t.id == id));
        if !current_ok {
            self.store.current_team = self.store.teams.first().map(|t| t.id.clone());
        }
        self.emit();
        self.error = None;
        // Only teams and the current team's channels, members and categories
        // are required; any other failure shows an error and is skipped.
        if let Some(config) = self.optional(client.client_config().await)? {
            self.store.apply_client_config(&config);
            self.store.crt_server = config.collapsed_threads;
        }
        let prefs = self
            .optional(client.my_preferences().await)?
            .unwrap_or_default();
        self.store.apply_recent_emoji_pref(&prefs);
        for p in prefs {
            self.store.preferences.insert((p.category, p.name), p.value);
        }
        if let Some(team_id) = self.store.current_team.clone() {
            self.sync_team(&client, &team_id).await?;
        }
        self.resume_attempt = 0;
        let opened = self.open_default(&client).await;
        self.optional(opened)?;
        self.unreads_throttle.note((), Instant::now());
        let unreads = self.fetch_team_unreads(&client).await;
        self.optional(unreads)?;
        let presence = self.poll_presence(&client).await;
        self.optional(presence)?;
        let users = self.fetch_missing_users(&client).await;
        self.optional(users)?;
        self.emit();
        if self.ws.is_none() && self.timer.is_none() {
            // Posts between the load and the first `Hello` would be missed,
            // and so would their counts.
            let seen = self.store.newest_seen_at;
            self.catch_up_since = (seen > 0).then_some(seen);
            self.fresh_load = true;
            self.connect_ws().await;
        }
        Ok(())
    }

    pub(super) async fn logout(&mut self) {
        if let Some(client) = self.client.clone() {
            let revoke = async move {
                if let Err(error) = client.logout().await {
                    tracing::debug!(%error, "logout request failed; signing out locally");
                }
            };
            if matches!(self.session, SessionState::LoggedIn { .. }) {
                revoke.await;
            } else {
                // Still starting: the server is unreachable or failing, so
                // revoke in the background and sign out locally now.
                tokio::spawn(revoke);
            }
        }
        self.config.token_store.clear();
        self.reset();
        self.set_session(SessionState::LoggedOut { notice: None });
    }
}
