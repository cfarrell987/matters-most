//! Choices made in this app that are not stored on the server. Never secrets:
//! the token lives in the OS keychain (`session.rs`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

/// How replies are shown: under their root (Collapsed Reply Threads) or in
/// the channel among other posts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReplyMode {
    Collapsed,
    Inline,
}

/// Where a reply-mode choice is stored: on the user's account (the server
/// lets the user choose) or only in this app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModeScope {
    Account,
    ThisApp,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalSettings {
    /// Keyed by `"{normalised server url}|{user id}"`.
    reply_modes: HashMap<String, ReplyMode>,
}

fn key(server: &str, user_id: &str) -> String {
    let server = mm_api::normalize_server_url(server)
        .map(|url| url.to_string())
        .unwrap_or_else(|_| server.trim().to_string());
    format!("{server}|{user_id}")
}

impl LocalSettings {
    pub fn reply_mode(&self, server: &str, user_id: &str) -> Option<ReplyMode> {
        self.reply_modes.get(&key(server, user_id)).copied()
    }

    pub fn set_reply_mode(&mut self, server: &str, user_id: &str, mode: ReplyMode) {
        self.reply_modes.insert(key(server, user_id), mode);
    }
}

pub trait SettingsStore: Send + Sync + 'static {
    fn load(&self) -> LocalSettings;
    fn save(&self, s: &LocalSettings) -> Result<(), String>;
}

/// Settings in a JSON file. A missing or unreadable file loads as default.
pub struct FileSettings {
    path: PathBuf,
}

impl FileSettings {
    pub fn at(path: PathBuf) -> Self {
        FileSettings { path }
    }

    /// `<config dir>/matters-most/settings.json`, if the OS has a config dir.
    pub fn default_location() -> Option<Self> {
        dirs::config_dir().map(|dir| Self::at(dir.join("matters-most").join("settings.json")))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl SettingsStore for FileSettings {
    fn load(&self) -> LocalSettings {
        std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    /// Writes a temporary file beside the target, then renames it over the
    /// target, so a crash never leaves a half-written settings file.
    fn save(&self, s: &LocalSettings) -> Result<(), String> {
        let json = serde_json::to_vec_pretty(s).map_err(|e| e.to_string())?;
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let mut tmp = self.path.clone().into_os_string();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        std::fs::write(&tmp, json).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &self.path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            e.to_string()
        })
    }
}

/// In-memory settings for tests; clones share the same settings.
#[derive(Default, Clone)]
pub struct MemorySettings(Arc<Mutex<LocalSettings>>);

impl SettingsStore for MemorySettings {
    fn load(&self) -> LocalSettings {
        self.0.lock().map(|s| s.clone()).unwrap_or_default()
    }

    fn save(&self, s: &LocalSettings) -> Result<(), String> {
        *self.0.lock().map_err(|e| e.to_string())? = s.clone();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "matters-most-settings-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn local_choice_is_per_server_and_user() {
        let mut s = LocalSettings::default();
        assert_eq!(s.reply_mode("https://a.example.com", "u1"), None);
        s.set_reply_mode("a.example.com", "u1", ReplyMode::Inline);
        // The same server written differently is the same key.
        assert_eq!(
            s.reply_mode(" https://a.example.com/ ", "u1"),
            Some(ReplyMode::Inline)
        );
        assert_eq!(s.reply_mode("https://a.example.com", "u2"), None);
        assert_eq!(s.reply_mode("https://b.example.com", "u1"), None);
        s.set_reply_mode("https://a.example.com", "u1", ReplyMode::Collapsed);
        assert_eq!(
            s.reply_mode("https://a.example.com", "u1"),
            Some(ReplyMode::Collapsed)
        );
    }

    #[test]
    fn reply_mode_serialises_lowercase() {
        assert_eq!(
            serde_json::to_string(&ReplyMode::Collapsed).unwrap(),
            "\"collapsed\""
        );
        assert_eq!(
            serde_json::from_str::<ReplyMode>("\"inline\"").unwrap(),
            ReplyMode::Inline
        );
    }

    #[test]
    fn file_settings_roundtrip_and_corrupt_file_is_default() {
        let dir = scratch("roundtrip");
        let path = dir.join("nested").join("settings.json");
        let store = FileSettings::at(path.clone());
        // Missing file (and missing directory): default.
        assert_eq!(store.load(), LocalSettings::default());
        let mut s = LocalSettings::default();
        s.set_reply_mode("https://a.example.com", "u1", ReplyMode::Inline);
        store.save(&s).unwrap();
        assert_eq!(store.load(), s);
        assert_eq!(FileSettings::at(path.clone()).load(), s);
        std::fs::write(&path, "{ not json").unwrap();
        assert_eq!(store.load(), LocalSettings::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_is_atomic_rename() {
        let dir = scratch("atomic");
        let path = dir.join("settings.json");
        let store = FileSettings::at(path.clone());
        let mut s = LocalSettings::default();
        s.set_reply_mode("https://a.example.com", "u1", ReplyMode::Collapsed);
        store.save(&s).unwrap();
        s.set_reply_mode("https://a.example.com", "u2", ReplyMode::Inline);
        store.save(&s).unwrap();
        let names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["settings.json"]);
        assert_eq!(store.load(), s);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_location_is_under_config_dir() {
        if let Some(store) = FileSettings::default_location() {
            assert!(store.path().ends_with("matters-most/settings.json"));
        }
    }

    #[test]
    fn memory_settings_are_shared_between_clones() {
        let a = MemorySettings::default();
        let b = a.clone();
        let mut s = LocalSettings::default();
        s.set_reply_mode("https://a.example.com", "u1", ReplyMode::Inline);
        a.save(&s).unwrap();
        assert_eq!(b.load(), s);
    }
}
