//! Shows the engine's notices as native desktop notifications.
//!
//! Linux and the BSDs use the freedesktop notification D-Bus service (X11
//! and Wayland alike) through `notify-rust`'s pure-Rust `zbus` backend, on
//! the app's tokio runtime, and report clicks. Windows and macOS only show.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;

use iced::Task;
use iced::task::Handle;
use mm_core::Notice;

use crate::app::Message;

/// At most this many notifications wait for a click; a newer one aborts the
/// oldest wait (its notification stays on screen).
pub const MAX_WAITS: usize = 5;

pub type ShowFuture = Pin<Box<dyn Future<Output = Result<bool, String>> + Send>>;

/// Shows a notice; resolves to whether it was clicked.
pub type Backend = fn(Notice) -> ShowFuture;

pub struct Notifier {
    waits: VecDeque<Handle>,
    backend: Backend,
}

impl Default for Notifier {
    fn default() -> Self {
        Notifier::with_backend(show_native)
    }
}

impl Notifier {
    pub fn with_backend(backend: Backend) -> Notifier {
        Notifier {
            waits: VecDeque::new(),
            backend,
        }
    }

    /// How many notifications are waiting for a click.
    #[cfg(test)]
    pub fn waiting(&self) -> usize {
        self.waits.len()
    }

    /// Shows `notice`; the task yields `NoticeClicked` if it is clicked.
    pub fn show(&mut self, notice: Notice) -> Task<Message> {
        let shown = (self.backend)(notice.clone());
        let (task, handle) = Task::perform(shown, move |result| outcome(result, &notice))
            .then(|message| message.map_or_else(Task::none, Task::done))
            .abortable();
        self.waits.push_back(handle);
        while self.waits.len() > MAX_WAITS {
            if let Some(oldest) = self.waits.pop_front() {
                oldest.abort();
            }
        }
        task
    }
}

/// The message a finished notification sends, if any. A failure (no
/// notification service, say) is logged and otherwise ignored.
pub fn outcome(result: Result<bool, String>, notice: &Notice) -> Option<Message> {
    match result {
        Ok(true) => Some(Message::NoticeClicked(notice.clone())),
        Ok(false) => None,
        Err(error) => {
            tracing::warn!(%error, "couldn't show a notification");
            None
        }
    }
}

const APP_NAME: &str = "matters-most";

#[cfg(all(unix, not(target_os = "macos")))]
fn show_native(notice: Notice) -> ShowFuture {
    use notify_rust::{Hint, Notification};

    Box::pin(async move {
        let mut n = Notification::new();
        n.appname(APP_NAME)
            .summary(&notice.title)
            .body(&notice.body)
            .action("default", "Open")
            .hint(Hint::Category("im.received".into()));
        if notice.silent {
            n.hint(Hint::SuppressSound(true));
        } else {
            n.sound_name("message-new-instant");
        }
        let handle = n.show_async().await.map_err(|e| e.to_string())?;
        let mut clicked = false;
        handle
            .wait_for_action_async(|response| {
                clicked = matches!(response, notify_rust::NotificationResponse::Default)
                    || matches!(response, notify_rust::NotificationResponse::Action(a) if a == "default");
            })
            .await;
        Ok(clicked)
    })
}

#[cfg(any(target_os = "macos", windows))]
fn show_native(notice: Notice) -> ShowFuture {
    use notify_rust::Notification;

    Box::pin(async move {
        let shown = tokio::task::spawn_blocking(move || {
            let mut n = Notification::new();
            n.appname(APP_NAME)
                .summary(&notice.title)
                .body(&notice.body);
            if !notice.silent {
                n.sound_name(if cfg!(windows) { "Default" } else { "default" });
            }
            n.show().map(|_| ()).map_err(|e| e.to_string())
        });
        shown.await.map_err(|e| e.to_string())??;
        Ok(false)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notice(id: &str) -> Notice {
        Notice {
            post_id: id.into(),
            channel_id: "c1".into(),
            team_id: "t1".into(),
            root_id: None,
            title: "Town Square".into(),
            body: "@bob: hi".into(),
            silent: false,
        }
    }

    fn never(_: Notice) -> ShowFuture {
        Box::pin(std::future::pending())
    }

    #[test]
    fn show_keeps_at_most_five_waits() {
        let mut notifier = Notifier::with_backend(never);
        let handles: Vec<_> = (0..6)
            .map(|i| notifier.show(notice(&format!("p{i}"))))
            .collect();
        assert_eq!(handles.len(), 6);
        assert_eq!(notifier.waiting(), MAX_WAITS);
    }

    #[test]
    fn show_failure_is_logged_not_fatal() {
        assert!(outcome(Err("no notification service".into()), &notice("p1")).is_none());
        assert!(outcome(Ok(false), &notice("p1")).is_none());
        assert!(matches!(
            outcome(Ok(true), &notice("p1")),
            Some(Message::NoticeClicked(n)) if n.post_id == "p1"
        ));
    }
}
