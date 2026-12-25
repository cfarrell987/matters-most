mod app;
mod bridge;
mod emoji_picker;
mod login;
mod main_view;
mod reactions_view;
mod rich_view;
mod thread_view;
mod threads_list;
mod virtual_list;

use std::time::Duration;

use iced::Subscription;
use tracing_subscriber::EnvFilter;

use crate::app::{App, Message};
use crate::bridge::{engine_subscription, focus_subscription};

/// How often the app marks on-screen images as used; the engine sweeps
/// stale ones on the same cadence.
const MEDIA_TICK: Duration = Duration::from_secs(30);

/// Window events that bear on the display scale: an opened window has its
/// scale factor asked for; a changed one is reported directly.
fn scale_events(
    event: iced::Event,
    _status: iced::event::Status,
    id: iced::window::Id,
) -> Option<Message> {
    match event {
        iced::Event::Window(iced::window::Event::Opened { .. }) => Some(Message::WindowOpened(id)),
        iced::Event::Window(iced::window::Event::Rescaled(scale)) => {
            Some(Message::ScaleFactor(scale))
        }
        _ => None,
    }
}

/// Escape, wherever focus is (a focused text input does not claim it).
fn escape_pressed(
    event: iced::Event,
    _status: iced::event::Status,
    _id: iced::window::Id,
) -> Option<Message> {
    use iced::keyboard::{Event::KeyPressed, Key, key::Named};
    match event {
        iced::Event::Keyboard(KeyPressed {
            key: Key::Named(Named::Escape),
            ..
        }) => Some(Message::ClosePicker),
        _ => None,
    }
}

fn main() -> iced::Result {
    // glibc gives each thread that allocates under contention its own arena
    // (up to 8 per core), and decode threads otherwise grow extra arenas
    // whose freed memory is never returned. Two keeps contention low.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: called first, before any other thread exists or allocates.
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, 2);
    }

    // RUST_LOG picks the filter; by default only warnings and errors.
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    iced::application(App::boot, App::update, App::view)
        .title("matters-most")
        .subscription(|app: &App| {
            let media_tick = if app.logged_in() {
                iced::time::every(MEDIA_TICK).map(|_| Message::MediaTick)
            } else {
                Subscription::none()
            };
            let escape = if app.picker_open() {
                iced::event::listen_with(escape_pressed)
            } else {
                Subscription::none()
            };
            Subscription::batch([
                engine_subscription(),
                focus_subscription(),
                iced::system::theme_changes().map(Message::SystemTheme),
                iced::window::resize_events().map(|(_, size)| Message::WindowResized(size)),
                iced::event::listen_with(scale_events),
                media_tick,
                escape,
            ])
        })
        // The app follows the OS colour scheme itself: rich text needs it.
        // Until the scheme is reported, `None` lets iced paint the first
        // frame in the scheme it read from the OS before opening the window.
        .theme(|app: &App| app.theme())
        .run()
}
