//! Where the device token lives: the OS keychain (macOS Keychain, the Secret
//! Service on Linux), never a plain file. Behind a trait so tests use memory.

use std::sync::Mutex;

/// Keychain service name for this app's entries.
pub const SERVICE: &str = "computer.oz.desktop";
/// Keychain account name of the device token.
pub const DEVICE_TOKEN_ACCOUNT: &str = "device-token";

/// A keychain failure, as text safe to show and log. It never holds the secret.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct SecretError(pub String);

/// One secret slot.
pub trait SecretStore: Send + Sync {
    /// The stored secret, or `None` when nothing is stored.
    fn get(&self) -> Result<Option<String>, SecretError>;
    fn set(&self, secret: &str) -> Result<(), SecretError>;
    /// Removes the secret. Removing a missing secret is not an error.
    fn delete(&self) -> Result<(), SecretError>;
}

/// The OS keychain, through the `keyring` crate.
pub struct KeyringStore {
    service: String,
    account: String,
}

impl KeyringStore {
    pub fn new(service: &str, account: &str) -> KeyringStore {
        KeyringStore {
            service: service.to_owned(),
            account: account.to_owned(),
        }
    }

    /// The slot for this app's device token.
    pub fn device_token() -> KeyringStore {
        KeyringStore::new(SERVICE, DEVICE_TOKEN_ACCOUNT)
    }

    fn entry(&self) -> Result<keyring::Entry, SecretError> {
        keyring::Entry::new(&self.service, &self.account).map_err(to_secret_error)
    }
}

fn to_secret_error(e: keyring::Error) -> SecretError {
    SecretError(e.to_string())
}

impl SecretStore for KeyringStore {
    fn get(&self) -> Result<Option<String>, SecretError> {
        match self.entry()?.get_password() {
            Ok(secret) => Ok(Some(secret)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(to_secret_error(e)),
        }
    }

    fn set(&self, secret: &str) -> Result<(), SecretError> {
        self.entry()?.set_password(secret).map_err(to_secret_error)
    }

    fn delete(&self) -> Result<(), SecretError> {
        match self.entry()?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(to_secret_error(e)),
        }
    }
}

/// A secret held in memory, for tests and for builds without a keychain.
#[derive(Default)]
pub struct MemoryStore(Mutex<Option<String>>);

impl MemoryStore {
    pub fn new() -> MemoryStore {
        MemoryStore::default()
    }

    fn slot(&self) -> std::sync::MutexGuard<'_, Option<String>> {
        // A panic while holding this lock leaves a plain Option behind, which is fine to reuse.
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl SecretStore for MemoryStore {
    fn get(&self) -> Result<Option<String>, SecretError> {
        Ok(self.slot().clone())
    }

    fn set(&self, secret: &str) -> Result<(), SecretError> {
        *self.slot() = Some(secret.to_owned());
        Ok(())
    }

    fn delete(&self) -> Result<(), SecretError> {
        *self.slot() = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_store_round_trip() {
        let store = MemoryStore::new();
        assert_eq!(store.get().unwrap(), None);
        store.set("ozd_THISISAVERYOBVIOUSTESTTOKEN").unwrap();
        assert_eq!(
            store.get().unwrap().as_deref(),
            Some("ozd_THISISAVERYOBVIOUSTESTTOKEN")
        );
        store.delete().unwrap();
        store.delete().unwrap();
        assert_eq!(store.get().unwrap(), None);
    }
}
