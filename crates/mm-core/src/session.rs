use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedSession {
    pub server: String,
    pub token: String,
}

pub trait TokenStore: Send + Sync + 'static {
    fn load(&self) -> Option<SavedSession>;
    fn save(&self, s: &SavedSession) -> Result<(), String>;
    fn clear(&self);
}

pub struct KeyringStore;

#[derive(Default, Clone)]
pub struct MemoryStore(Arc<Mutex<Option<SavedSession>>>);

impl TokenStore for MemoryStore {
    fn load(&self) -> Option<SavedSession> {
        self.0.lock().ok()?.clone()
    }
    fn save(&self, s: &SavedSession) -> Result<(), String> {
        *self.0.lock().map_err(|e| e.to_string())? = Some(s.clone());
        Ok(())
    }
    fn clear(&self) {
        if let Ok(mut g) = self.0.lock() {
            *g = None;
        }
    }
}

const SERVICE: &str = "matters-most";
const ACCOUNT: &str = "session";

impl KeyringStore {
    fn entry() -> Result<keyring::Entry, keyring::Error> {
        keyring::Entry::new(SERVICE, ACCOUNT)
    }
}

impl TokenStore for KeyringStore {
    fn load(&self) -> Option<SavedSession> {
        let secret = Self::entry().ok()?.get_password().ok()?;
        serde_json::from_str(&secret).ok()
    }
    fn save(&self, s: &SavedSession) -> Result<(), String> {
        let json = serde_json::to_string(s).map_err(|e| e.to_string())?;
        Self::entry()
            .and_then(|e| e.set_password(&json))
            .map_err(|e| e.to_string())
    }
    fn clear(&self) {
        if let Ok(e) = Self::entry() {
            let _ = e.delete_credential();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> SavedSession {
        SavedSession {
            server: "https://mm.example.com".into(),
            token: "tok".into(),
        }
    }

    #[test]
    fn save_then_load_roundtrips() {
        let s = MemoryStore::default();
        assert_eq!(s.load(), None);
        s.save(&sample()).unwrap();
        assert_eq!(s.load(), Some(sample()));
    }

    #[test]
    fn clear_removes() {
        let s = MemoryStore::default();
        s.save(&sample()).unwrap();
        s.clear();
        assert_eq!(s.load(), None);
    }

    #[test]
    #[ignore = "needs a desktop keychain"]
    fn keyring_roundtrip() {
        let s = KeyringStore;
        s.save(&sample()).unwrap();
        assert_eq!(s.load(), Some(sample()));
        s.clear();
        assert_eq!(s.load(), None);
    }
}
