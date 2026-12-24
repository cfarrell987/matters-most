//! Runs the engine inside iced's tokio runtime and turns its outputs into
//! messages.

use std::sync::Arc;

use iced::Subscription;
use iced::futures::SinkExt;
use iced::stream;
use mm_core::{EngineConfig, KeyringStore, spawn};

use crate::app::Message;

/// Spawns the engine (sessions kept in the OS keychain), emits
/// `Message::EngineReady` with its intent sender, then one `Message::Engine`
/// per output. The stream runs on iced's tokio executor, so the engine's
/// `tokio::spawn` has a runtime.
pub fn engine_subscription() -> Subscription<Message> {
    Subscription::run(|| {
        stream::channel(100, async |mut tx| {
            let (intents, mut outputs) = spawn(EngineConfig::new(Arc::new(KeyringStore)));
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
