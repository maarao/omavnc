//! Passwords, kept in the Secret Service keyring (gnome-keyring here) under
//! service `omavnc`, with a separate account per saved login. Behind a trait so
//! tests and the demo use an in-memory fake and never touch the real keyring.

use std::{collections::HashMap, sync::Mutex};

/// Only a freshly submitted password needs committing after authentication.
#[derive(Clone)]
pub enum Login {
    Stored(Option<String>),
    Entered(String),
}

pub const SERVICE: &str = "omavnc";

pub trait SecretStore: Send + Sync {
    /// The saved password, or `None` when there is none.
    fn get(&self, id: &str) -> Result<Option<String>, String>;
    fn set(&self, id: &str, password: &str) -> Result<(), String>;
    /// Deleting a password that isn't there is not an error.
    fn delete(&self, id: &str) -> Result<(), String>;
}

/// The real keyring. Calls block on D-Bus, so run them off the UI thread.
pub struct Keyring;

impl Keyring {
    fn entry(id: &str) -> Result<keyring::Entry, String> {
        keyring::Entry::new(SERVICE, id).map_err(describe)
    }
}

fn describe(e: keyring::Error) -> String {
    match e {
        keyring::Error::NoStorageAccess(_) => "the keyring is locked or unavailable".into(),
        keyring::Error::NoDefaultStore => {
            "no keyring service is running (is gnome-keyring installed?)".into()
        }
        other => format!("keyring error: {other}"),
    }
}

impl SecretStore for Keyring {
    fn get(&self, id: &str) -> Result<Option<String>, String> {
        match Self::entry(id)?.get_password() {
            Ok(p) => Ok(Some(p)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(describe(e)),
        }
    }

    fn set(&self, id: &str, password: &str) -> Result<(), String> {
        Self::entry(id)?.set_password(password).map_err(describe)
    }

    fn delete(&self, id: &str) -> Result<(), String> {
        match Self::entry(id)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(describe(e)),
        }
    }
}

/// In-memory store for tests and `--demo`.
#[derive(Default)]
pub struct MemorySecrets(Mutex<HashMap<String, String>>);

impl SecretStore for MemorySecrets {
    fn get(&self, id: &str) -> Result<Option<String>, String> {
        Ok(self.0.lock().unwrap().get(id).cloned())
    }

    fn set(&self, id: &str, password: &str) -> Result<(), String> {
        self.0
            .lock()
            .unwrap()
            .insert(id.to_string(), password.to_string());
        Ok(())
    }

    fn delete(&self, id: &str) -> Result<(), String> {
        self.0.lock().unwrap().remove(id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_store_behaves_like_the_keyring() {
        let s = MemorySecrets::default();
        assert_eq!(s.get("a").unwrap(), None);
        s.set("a", "pw").unwrap();
        assert_eq!(s.get("a").unwrap().as_deref(), Some("pw"));
        s.delete("a").unwrap();
        s.delete("a").unwrap();
        assert_eq!(s.get("a").unwrap(), None);
    }
}
