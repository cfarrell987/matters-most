//! The engine's inputs and outputs: what the UI asks for and what it gets
//! back.

use std::fmt;
use std::sync::Arc;

use crate::notify::Notice;
use crate::rich::MediaKey;
use crate::settings::ReplyMode;
use crate::view::ViewModel;

#[derive(Clone)]
pub enum Intent {
    Login {
        server: String,
        login_id: String,
        password: String,
        mfa: Option<String>,
    },
    SelectTeam(String),
    OpenChannel(String),
    LoadOlder,
    /// Post `text`; with `root_id`, as a reply in that thread.
    Send {
        channel_id: String,
        text: String,
        root_id: Option<String>,
    },
    Logout,
    /// The app window gained (`true`) or lost focus.
    WindowFocused(bool),
    /// Flip a sidebar category's collapsed flag (category id).
    ToggleCategory(String),
    /// Fetch images for posts coming into view.
    LoadMedia(Vec<MediaKey>),
    /// Open the current team's channel with this `name`, if a member.
    OpenChannelByName(String),
    /// The window's display scale factor: images decode to fit it.
    SetScale(f32),
    /// Show this thread (root id) in the side pane.
    OpenThread(String),
    CloseThread,
    /// Show the Threads inbox in place of the channel.
    ShowThreads,
    /// Fetch the inbox's next page.
    LoadMoreThreads,
    FollowThread {
        root_id: String,
        follow: bool,
    },
    SetReplyMode(ReplyMode),
    /// Add my reaction `emoji` (a name, without colons) to a post.
    AddReaction {
        post_id: String,
        emoji: String,
    },
    RemoveReaction {
        post_id: String,
        emoji: String,
    },
    /// Replace a post's message with `text`.
    EditPost {
        post_id: String,
        text: String,
    },
    /// Delete a post (id).
    DeletePost(String),
    /// I typed in a composer: in a channel, or with `root_id` in a thread.
    Typing {
        channel_id: String,
        root_id: Option<String>,
    },
    /// Fetch the server's custom emoji; a no-op once loaded.
    LoadCustomEmoji,
    /// A notification was clicked: show its channel (switching team when
    /// `team_id` is set and not current), then its thread.
    OpenNotice {
        channel_id: String,
        team_id: String,
        root_id: Option<String>,
    },
}

/// Hand-written so the password and MFA code never show up in `Debug` output.
impl fmt::Debug for Intent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Intent::Login {
                server,
                login_id,
                password: _,
                mfa,
            } => f
                .debug_struct("Login")
                .field("server", server)
                .field("login_id", login_id)
                .field("password", &"<redacted>")
                .field("mfa", &mfa.as_ref().map(|_| "<redacted>"))
                .finish(),
            Intent::SelectTeam(id) => f.debug_tuple("SelectTeam").field(id).finish(),
            Intent::OpenChannel(id) => f.debug_tuple("OpenChannel").field(id).finish(),
            Intent::LoadOlder => f.write_str("LoadOlder"),
            Intent::Send {
                channel_id,
                text,
                root_id,
            } => f
                .debug_struct("Send")
                .field("channel_id", channel_id)
                .field("text", text)
                .field("root_id", root_id)
                .finish(),
            Intent::Logout => f.write_str("Logout"),
            Intent::WindowFocused(on) => f.debug_tuple("WindowFocused").field(on).finish(),
            Intent::ToggleCategory(id) => f.debug_tuple("ToggleCategory").field(id).finish(),
            Intent::LoadMedia(keys) => f.debug_tuple("LoadMedia").field(keys).finish(),
            Intent::OpenChannelByName(n) => f.debug_tuple("OpenChannelByName").field(n).finish(),
            Intent::SetScale(s) => f.debug_tuple("SetScale").field(s).finish(),
            Intent::OpenThread(id) => f.debug_tuple("OpenThread").field(id).finish(),
            Intent::CloseThread => f.write_str("CloseThread"),
            Intent::ShowThreads => f.write_str("ShowThreads"),
            Intent::LoadMoreThreads => f.write_str("LoadMoreThreads"),
            Intent::FollowThread { root_id, follow } => f
                .debug_struct("FollowThread")
                .field("root_id", root_id)
                .field("follow", follow)
                .finish(),
            Intent::SetReplyMode(mode) => f.debug_tuple("SetReplyMode").field(mode).finish(),
            Intent::AddReaction { post_id, emoji } => f
                .debug_struct("AddReaction")
                .field("post_id", post_id)
                .field("emoji", emoji)
                .finish(),
            Intent::RemoveReaction { post_id, emoji } => f
                .debug_struct("RemoveReaction")
                .field("post_id", post_id)
                .field("emoji", emoji)
                .finish(),
            Intent::EditPost { post_id, text } => f
                .debug_struct("EditPost")
                .field("post_id", post_id)
                .field("text", text)
                .finish(),
            Intent::DeletePost(id) => f.debug_tuple("DeletePost").field(id).finish(),
            Intent::Typing {
                channel_id,
                root_id,
            } => f
                .debug_struct("Typing")
                .field("channel_id", channel_id)
                .field("root_id", root_id)
                .finish(),
            Intent::LoadCustomEmoji => f.write_str("LoadCustomEmoji"),
            Intent::OpenNotice {
                channel_id,
                team_id,
                root_id,
            } => f
                .debug_struct("OpenNotice")
                .field("channel_id", channel_id)
                .field("team_id", team_id)
                .field("root_id", root_id)
                .finish(),
        }
    }
}

#[derive(Debug, Clone)]
pub enum Output {
    View(Arc<ViewModel>),
    /// A post was sent; `root_id` is the thread it replied in, if any.
    SendOk {
        root_id: Option<String>,
    },
    SendFailed {
        text: String,
        error: String,
        root_id: Option<String>,
    },
    /// An edit was saved.
    EditOk {
        post_id: String,
    },
    /// An edit was refused; `text` is what the user tried to save.
    EditFailed {
        post_id: String,
        text: String,
        error: String,
    },
    /// Show a desktop notification.
    Notify(Notice),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_debug_redacts_password_and_mfa() {
        let s = format!(
            "{:?}",
            Intent::Login {
                server: "https://mm.example.com".into(),
                login_id: "alice".into(),
                password: "hunter2".into(),
                mfa: Some("123456".into()),
            }
        );
        assert!(!s.contains("hunter2") && !s.contains("123456"), "{s}");
        assert!(s.contains("alice") && s.contains("mm.example.com"), "{s}");
        let s = format!("{:?}", Intent::OpenChannel("c1".into()));
        assert_eq!(s, r#"OpenChannel("c1")"#);
        let s = format!("{:?}", Intent::WindowFocused(true));
        assert_eq!(s, "WindowFocused(true)");
        let s = format!("{:?}", Intent::ToggleCategory("cat".into()));
        assert_eq!(s, r#"ToggleCategory("cat")"#);
    }
}
