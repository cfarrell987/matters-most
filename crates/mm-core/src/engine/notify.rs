//! Desktop notifications: sends the `Notice`s events decide on, decides for
//! posts in channels that aren't loaded, and opens what a notice points at.

use std::collections::VecDeque;

use mm_api::{ApiError, Client, Post, PostedMeta};

use super::{Engine, Output};
use crate::notify::{Notice, decide};

/// How many notified post ids are remembered, so a post never notifies twice.
const RECENT: usize = 64;

#[derive(Default)]
pub(super) struct Notified(VecDeque<String>);

impl Notified {
    /// True the first time `post_id` is seen.
    fn first(&mut self, post_id: &str) -> bool {
        if self.0.iter().any(|id| id == post_id) {
            return false;
        }
        if self.0.len() == RECENT {
            self.0.pop_front();
        }
        self.0.push_back(post_id.to_string());
        true
    }
}

impl Engine {
    /// `Effect::Notify`: hands the notice to the UI, once per post.
    pub(super) fn notify(&mut self, notice: Notice) {
        if self.notified.first(&notice.post_id) {
            tracing::debug!(post = %notice.post_id, "notifying");
            let _ = self.out.send(Output::Notify(notice));
        }
    }

    /// `Effect::NotifyUnloaded`: decides with my membership, fetched unless
    /// loading the channel stored it. No membership is a skip, not an error.
    pub(super) async fn notify_unloaded(
        &mut self,
        client: &Client,
        post: &Post,
        mentions: &[String],
        meta: &PostedMeta,
        team_id: &str,
    ) -> Result<bool, ApiError> {
        let member = match self.store.members.get(&post.channel_id) {
            Some(member) => Some(member.clone()),
            None => match client.my_channel_member(&post.channel_id).await {
                Ok(member) => Some(member),
                Err(ApiError::Http {
                    status: 403 | 404, ..
                }) => None,
                Err(error) => return Err(error),
            },
        };
        match decide(&self.store, post, mentions, meta, member.as_ref(), team_id) {
            Ok(notice) => self.notify(notice),
            Err(skip) => tracing::debug!(post = %post.id, ?skip, "no notification"),
        }
        Ok(false)
    }

    /// `Intent::OpenNotice`: switches team if needed, opens the channel,
    /// then the thread.
    pub(super) async fn open_notice(
        &mut self,
        channel_id: String,
        team_id: String,
        root_id: Option<String>,
    ) {
        if !team_id.is_empty() && self.store.current_team.as_deref() != Some(team_id.as_str()) {
            self.select_team(team_id).await;
        }
        self.open_channel(channel_id).await;
        if let Some(root_id) = root_id {
            self.open_thread(root_id).await;
        }
    }
}
