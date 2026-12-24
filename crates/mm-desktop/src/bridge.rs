//! Runs the engine inside iced's tokio runtime and turns its outputs into
//! messages.

use std::sync::Arc;

use iced::Subscription;
use iced::futures::SinkExt;
use iced::stream;
use mm_core::{EngineConfig, FileSettings, KeyringStore, MemorySettings, SettingsStore, spawn};

use crate::app::Message;

/// This app's settings file, or settings kept in memory only when the OS has
/// no config directory.
fn settings() -> Arc<dyn SettingsStore> {
    match FileSettings::default_location() {
        Some(file) => Arc::new(file),
        None => {
            tracing::warn!("no config directory; settings will not be kept");
            Arc::new(MemorySettings::default())
        }
    }
}

/// Spawns the engine (sessions kept in the OS keychain), emits
/// `Message::EngineReady` with its intent sender, then one `Message::Engine`
/// per output. The stream runs on iced's tokio executor, so the engine's
/// `tokio::spawn` has a runtime.
pub fn engine_subscription() -> Subscription<Message> {
    Subscription::run(|| {
        stream::channel(100, async |mut tx| {
            let (intents, mut outputs) =
                spawn(EngineConfig::new(Arc::new(KeyringStore), settings()));
            if tx.send(Message::EngineReady(intents)).await.is_err() {
                return;
            }
            while let Some(output) = outputs.recv().await {
                if tx.send(Message::Engine(output)).await.is_err() {
                    return;
                }
            }
        })
    })
}

/// Window focus changes as `Message::WindowFocus`.
pub fn focus_subscription() -> Subscription<Message> {
    iced::event::listen_with(|event, _status, _id| match event {
        iced::Event::Window(iced::window::Event::Focused) => Some(Message::WindowFocus(true)),
        iced::Event::Window(iced::window::Event::Unfocused) => Some(Message::WindowFocus(false)),
        _ => None,
    })
}
