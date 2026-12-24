mod app;
mod bridge;
mod login;
mod main_view;

use iced::Theme;

use crate::app::App;
use crate::bridge::engine_subscription;

fn main() -> iced::Result {
    iced::application(App::new, App::update, App::view)
        .title("matters-most")
        .subscription(|_| engine_subscription())
        // `None` lets iced pick Light or Dark from the OS color scheme.
        .theme(|_: &App| None::<Theme>)
        .run()
}
