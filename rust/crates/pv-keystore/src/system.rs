//! The secure store of each system: Keychain, Credential Manager or Secret Service.

use std::path::PathBuf;

use crate::{KeyError, SecretStore};

pub struct SystemStore {
    app_name: String,
    /// Electron's `userData`, where Windows keeps the key of its envelopes.
    #[cfg_attr(not(windows), allow(dead_code))]
    user_data_dir: PathBuf,
}

fn unavailable(err: &keyring::Error) -> KeyError {
    KeyError::StoreUnavailable(err.to_string())
}

impl SystemStore {
    pub fn new(app_name: &str, user_data_dir: PathBuf) -> Self {
        Self {
            app_name: app_name.to_string(),
            user_data_dir,
        }
    }

    fn entry(&self, name: &str) -> Result<keyring::Entry, KeyError> {
        keyring::Entry::new(&self.app_name, name).map_err(|err| unavailable(&err))
    }

    #[cfg(target_os = "macos")]
    fn open(&self, sealed: &[u8]) -> Result<Option<String>, String> {
        let service = format!("{} Safe Storage", self.app_name);
        let password = keyring::Entry::new(&service, &format!("{} Key", self.app_name))
            .and_then(|entry| entry.get_secret())
            .map_err(|err| err.to_string())?;
        Ok(crate::open_with_password(&password, sealed))
    }

    #[cfg(windows)]
    fn open(&self, sealed: &[u8]) -> Result<Option<String>, String> {
        let state =
            std::fs::read(self.user_data_dir.join("Local State")).map_err(|err| err.to_string())?;
        let protected =
            crate::electron::protected_key(&state).ok_or("Local State does not have its key")?;
        let key = windows_dpapi::decrypt_data(&protected, windows_dpapi::Scope::User, None)
            .map_err(|err| format!("{err:#}"))?;
        let key: [u8; 32] = key
            .try_into()
            .map_err(|_| "the key of Local State has another size")?;
        Ok(crate::open_with_key(&key, sealed))
    }

    /// There the desktop environment decides where Electron keeps its key, and no reading of it
    /// has been proven yet.
    #[cfg(not(any(windows, target_os = "macos")))]
    fn open(&self, _sealed: &[u8]) -> Result<Option<String>, String> {
        Err("reading it is not supported on this system".to_string())
    }
}

impl SecretStore for SystemStore {
    fn read(&self, name: &str) -> Result<Option<String>, KeyError> {
        match self.entry(name)?.get_password() {
            Ok(secret) => Ok(Some(secret)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(err) => Err(unavailable(&err)),
        }
    }

    fn write(&self, name: &str, secret: &str) -> Result<(), KeyError> {
        self.entry(name)?
            .set_password(secret)
            .map_err(|err| unavailable(&err))
    }

    fn open_electron(&self, sealed: &[u8]) -> Result<String, KeyError> {
        self.open(sealed)
            .and_then(|opened| opened.ok_or_else(|| "it was sealed with another key".to_string()))
            .map_err(KeyError::PreviousKeyUnreadable)
    }
}
