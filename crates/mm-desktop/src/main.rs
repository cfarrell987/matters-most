mod app;
mod bridge;
mod login;
mod main_view;
mod rich_view;
mod virtual_list;

use iced::Subscription;
use tracing_subscriber::EnvFilter;

use crate::app::{App, Message};
use crate::bridge::{engine_subscription, focus_subscription};

fn main() -> iced::Result {
    // RUST_LOG picks the filter; by default only warnings and errors.
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    iced::application(App::boot, App::update, App::view)
        .title("matters-most")
        .subscription(|_| {
            Subscription::batch([
                engine_subscription(),
                focus_subscription(),
                iced::system::theme_changes().map(Message::SystemTheme),
            ])
        })
        // The app follows the OS colour scheme itself: rich text needs it.
        .theme(|app: &App| Some(app.theme()))
        .run()
}
