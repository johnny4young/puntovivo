//! The secrets of a desktop installation, kept in the system's secure store.
//!
//! An installation made with Electron keeps its own: they are read from the envelopes that
//! `apps/desktop/src/main/db-key-store.ts` writes, which are never changed.

mod electron;
mod system;

use std::fs::{self, File};
use std::io::{ErrorKind, Read as _};
use std::path::{Path, PathBuf};

use rand::RngCore;
use thiserror::Error;

pub use electron::{open_with_key, open_with_password};
pub use system::SystemStore;

const DATABASE_KEY: &str = "database-key";
const ANCHOR_SECRET: &str = "audit-anchor-key";
const DATABASE_ENVELOPE: &str = ".dbkey.enc";
const ANCHOR_ENVELOPE: &str = ".anchorkey.enc";
const ROTATION_ENVELOPE: &str = ".dbkey.enc.next";
/// What Electron leaves next to the database while it replaces it.
const UNFINISHED_SUFFIXES: [&str; 3] = [
    ".restore-transaction.json",
    ".pre-rotation.bak",
    ".pre-encryption.bak",
];

/// No message holds a secret, so all of them can be logged.
#[derive(Debug, Error)]
pub enum KeyError {
    #[error("the system's secure store is not available: {0}")]
    StoreUnavailable(String),
    #[error("the key that the previous version stored cannot be read: {0}")]
    PreviousKeyUnreadable(String),
    #[error("the database exists but its key is not in the system's secure store")]
    Missing,
    #[error("the stored key does not open the database")]
    Wrong,
    #[error("the previous version did not finish an operation on the database: {} exists", .0.display())]
    Unfinished(PathBuf),
    #[error("the database is in clear text")]
    ClearText,
    #[error("the database could not be checked: {0}")]
    Database(String),
}

/// Where secrets live. Tests replace it, so they never touch the real store.
pub trait SecretStore {
    fn read(&self, name: &str) -> Result<Option<String>, KeyError>;
    fn write(&self, name: &str, secret: &str) -> Result<(), KeyError>;
    /// Opens a value that Electron's `safeStorage` sealed for this user.
    fn open_electron(&self, sealed: &[u8]) -> Result<String, KeyError>;
}

/// What a key shows of an existing database.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Probe {
    WrongKey,
    Opens { has_audit_history: bool },
}

pub struct Secrets {
    /// 64 hexadecimal characters.
    pub database_key: String,
    pub anchor_secret: String,
}

/// Finds the secrets of the installation whose database is `db_path`, or creates them for a new
/// one. They are in the store before this returns, so before the database exists.
pub fn resolve(
    db_path: &Path,
    store: &dyn SecretStore,
    probe: impl Fn(&str) -> Result<Probe, KeyError>,
) -> Result<Secrets, KeyError> {
    let dir = db_path.parent().unwrap_or(Path::new(""));
    assert_finished(dir, db_path)?;
    let envelope = |name: &str| read_envelope(&dir.join(name), store);

    if !has_data(db_path)? {
        return Ok(Secrets {
            database_key: stored_or(store, DATABASE_KEY, || {
                Ok(envelope(DATABASE_ENVELOPE)?.unwrap_or_else(generate))
            })?,
            anchor_secret: stored_or(store, ANCHOR_SECRET, || {
                Ok(envelope(ANCHOR_ENVELOPE)?.unwrap_or_else(generate))
            })?,
        });
    }
    if is_clear_text(db_path)? {
        return Err(KeyError::ClearText);
    }

    let own = read_secret(store, DATABASE_KEY)?;
    let own_probe = own.as_deref().map(&probe).transpose()?;
    let (database_key, has_audit_history) = match (own, own_probe) {
        (Some(key), Some(Probe::Opens { has_audit_history })) => (key, has_audit_history),
        (own, _) => {
            let Some(key) = envelope(DATABASE_ENVELOPE)? else {
                return Err(own.map_or(KeyError::Missing, |_| KeyError::Wrong));
            };
            let Probe::Opens { has_audit_history } = probe(&key)? else {
                return Err(KeyError::Wrong);
            };
            // One that opens nothing here may still open an old copy, so it is not replaced.
            if own.is_none() {
                save(store, DATABASE_KEY, &key)?;
            }
            (key, has_audit_history)
        }
    };
    let anchor_secret = stored_or(store, ANCHOR_SECRET, || match envelope(ANCHOR_ENVELOPE)? {
        Some(secret) => Ok(secret),
        // A new one would not match the signatures already there.
        None if has_audit_history => Err(KeyError::Missing),
        None => Ok(generate()),
    })?;
    Ok(Secrets {
        database_key,
        anchor_secret,
    })
}

fn generate() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

fn is_secret(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn read_secret(store: &dyn SecretStore, name: &str) -> Result<Option<String>, KeyError> {
    let secret = store.read(name)?;
    match secret {
        Some(secret) if !is_secret(&secret) => Err(KeyError::StoreUnavailable(format!(
            "the entry {name} is damaged"
        ))),
        secret => Ok(secret),
    }
}

fn stored_or(
    store: &dyn SecretStore,
    name: &str,
    find: impl FnOnce() -> Result<String, KeyError>,
) -> Result<String, KeyError> {
    if let Some(secret) = read_secret(store, name)? {
        return Ok(secret);
    }
    let secret = find()?;
    save(store, name, &secret)?;
    Ok(secret)
}

/// Reads the secret back, because data sealed with one that was not kept is lost.
fn save(store: &dyn SecretStore, name: &str, secret: &str) -> Result<(), KeyError> {
    store.write(name, secret)?;
    if read_secret(store, name)?.as_deref() == Some(secret) {
        Ok(())
    } else {
        Err(KeyError::StoreUnavailable(format!(
            "the entry {name} was not kept"
        )))
    }
}

fn read_envelope(path: &Path, store: &dyn SecretStore) -> Result<Option<String>, KeyError> {
    let sealed = match fs::read(path) {
        Ok(sealed) => sealed,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(KeyError::PreviousKeyUnreadable(err.to_string())),
    };
    let secret = store.open_electron(&sealed)?;
    if is_secret(&secret) {
        Ok(Some(secret))
    } else {
        Err(KeyError::PreviousKeyUnreadable(
            "it is not a key".to_string(),
        ))
    }
}

/// Only Electron knows how to finish what it left half done.
fn assert_finished(dir: &Path, db_path: &Path) -> Result<(), KeyError> {
    let next_to_database = UNFINISHED_SUFFIXES.iter().map(|suffix| {
        let mut path = db_path.as_os_str().to_owned();
        path.push(suffix);
        PathBuf::from(path)
    });
    match next_to_database
        .chain([dir.join(ROTATION_ENVELOPE)])
        .find(|path| path.exists())
    {
        Some(path) => Err(KeyError::Unfinished(path)),
        None => Ok(()),
    }
}

fn has_data(db_path: &Path) -> Result<bool, KeyError> {
    let mut wal = db_path.as_os_str().to_owned();
    wal.push("-wal");
    for path in [db_path, Path::new(&wal)] {
        match fs::metadata(path) {
            Ok(meta) if meta.len() > 0 => return Ok(true),
            Ok(_) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => return Err(KeyError::Database(err.to_string())),
        }
    }
    Ok(false)
}

fn is_clear_text(db_path: &Path) -> Result<bool, KeyError> {
    let mut header = Vec::new();
    File::open(db_path)
        .and_then(|file| file.take(16).read_to_end(&mut header))
        .map_err(|err| KeyError::Database(err.to_string()))?;
    Ok(header == b"SQLite format 3\0")
}
