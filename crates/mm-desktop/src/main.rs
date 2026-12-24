mod app;
mod bridge;
mod login;
mod main_view;

use iced::{Subscription, Theme};
use tracing_subscriber::EnvFilter;

use crate::app::App;
use crate::bridge::{engine_subscription, focus_subscription};

fn main() -> iced::Result {
    // RUST_LOG picks the filter; by default only warnings and errors.
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    iced::application(App::new, App::update, App::view)
        .title("matters-most")
        .subscription(|_| Subscription::batch([engine_subscription(), focus_subscription()]))
        // `None` lets iced pick Light or Dark from the OS color scheme.
        .theme(|_: &App| None::<Theme>)
        .run()
}
