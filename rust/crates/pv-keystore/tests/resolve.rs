//! The rules that keep a database and its key together, on a store in memory.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use pv_keystore::{Database, KeyError, SecretStore, Secrets, open_with_password, resolve};

/// Sealed by Electron 45 with `--use-mock-keychain`, which fixes this password.
const PASSWORD: &[u8] = b"mock_password";
const SEALED_DATABASE_KEY: &str = "7631302b0f1b60d5c5428a4563a5987069db25a65b651d969cab4bab9b8cd67fe2195515b1420ec74f82240e0ba42095860dad341d921a172290afe452f0612bcb51d7bcb1b93cbd18d52f0d39b23c31ff741c";
const SEALED_ANCHOR: &str = "763130f048321d5f6c737cff610a0fb1bf8db87a0be239cc597a443c6936cfd0e9202a8025f4d0d8e325898bcdf8a3116984793c4451cecf4ce6fc13f69805a28fd3a7da8a7e9e6f35bde1b8520f676ae179c2";

#[derive(Default)]
struct FakeStore {
    entries: RefCell<HashMap<String, String>>,
    is_locked: Cell<bool>,
    forgets: Cell<bool>,
}

impl FakeStore {
    fn with(entries: &[(&str, &str)]) -> Self {
        let store = Self::default();
        for (name, secret) in entries {
            store.write(name, secret).unwrap();
        }
        store
    }

    fn entry(&self, name: &str) -> Option<String> {
        self.entries.borrow().get(name).cloned()
    }
}

impl SecretStore for FakeStore {
    fn read(&self, name: &str) -> Result<Option<String>, KeyError> {
        if self.is_locked.get() {
            return Err(KeyError::StoreUnavailable("locked".to_string()));
        }
        Ok(self.entry(name))
    }

    fn write(&self, name: &str, secret: &str) -> Result<(), KeyError> {
        if !self.forgets.get() {
            let mut entries = self.entries.borrow_mut();
            entries.insert(name.to_string(), secret.to_string());
        }
        Ok(())
    }

    fn open_electron(&self, sealed: &[u8]) -> Result<String, KeyError> {
        open_with_password(PASSWORD, sealed)
            .ok_or_else(|| KeyError::PreviousKeyUnreadable("another key".to_string()))
    }
}

struct FakeDatabase<'a> {
    opens_with: &'a str,
    signed_by: Option<&'a str>,
}

impl Database for FakeDatabase<'_> {
    fn opens_with(&self, key: &str) -> Result<bool, KeyError> {
        Ok(key == self.opens_with)
    }

    fn is_signed_by(&self, _key: Option<&str>, secret: &str) -> Result<bool, KeyError> {
        Ok(self.signed_by.is_none_or(|signer| signer == secret))
    }
}

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Folder {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("pv-keystore-{:x}", rand::random::<u64>()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn from_electron() -> Self {
        let folder = Self::new();
        folder.put(".dbkey.enc", &hex::decode(SEALED_DATABASE_KEY).unwrap());
        folder.put(".anchorkey.enc", &hex::decode(SEALED_ANCHOR).unwrap());
        folder
    }

    fn put(&self, name: &str, content: &[u8]) {
        fs::write(self.0.join(name), content).unwrap();
    }

    fn files(&self) -> HashMap<String, Vec<u8>> {
        let files = fs::read_dir(&self.0).unwrap().map(|entry| {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            (name, fs::read(entry.path()).unwrap())
        });
        files.collect()
    }

    /// A database with that key and no history.
    fn resolve(&self, store: &FakeStore, opens_with: &str) -> Result<Secrets, KeyError> {
        self.resolve_signed(store, opens_with, None)
    }

    /// `signed_by` is the secret that signed the history, if it has one.
    fn resolve_signed(
        &self,
        store: &FakeStore,
        opens_with: &str,
        signed_by: Option<&str>,
    ) -> Result<Secrets, KeyError> {
        let before = self.files();
        let database = FakeDatabase {
            opens_with,
            signed_by,
        };
        let result = resolve(&self.0.join("local.db"), store, &database);
        assert_eq!(self.files(), before, "no file may change");
        result
    }
}

fn database_key() -> String {
    "ab".repeat(32)
}

fn anchor_secret() -> String {
    "cd".repeat(32)
}

#[test]
fn a_new_installation_keeps_its_secrets_before_it_gets_them() {
    let (folder, store) = (Folder::new(), FakeStore::default());
    let first = folder.resolve(&store, "").unwrap();
    assert_eq!(
        store.entry("database-key"),
        Some(first.database_key.clone())
    );
    assert_eq!(
        store.entry("audit-anchor-key"),
        Some(first.anchor_secret.clone())
    );
    assert_ne!(first.database_key, first.anchor_secret);

    // A start that ended before the database existed, and the ones that follow it.
    let again = folder.resolve(&store, "").unwrap();
    assert_eq!(again.database_key, first.database_key);
    folder.put("local.db", b"sealed");
    let again = folder.resolve(&store, &first.database_key).unwrap();
    assert_eq!(again.database_key, first.database_key);
    assert_eq!(again.anchor_secret, first.anchor_secret);
}

#[test]
fn a_store_that_fails_or_forgets_gives_no_key() {
    let folder = Folder::new();
    let store = FakeStore::default();
    store.is_locked.set(true);
    let refused = folder.resolve(&store, "").err();
    assert!(matches!(refused, Some(KeyError::StoreUnavailable(_))));

    let store = FakeStore::default();
    store.forgets.set(true);
    let refused = folder.resolve(&store, "").err();
    assert!(matches!(refused, Some(KeyError::StoreUnavailable(_))));
}

#[test]
fn an_electron_installation_is_opened_with_its_own_secrets() {
    let folder = Folder::from_electron();
    folder.put("local.db", b"sealed");
    let store = FakeStore::default();
    for _ in 0..2 {
        let secrets = folder.resolve(&store, &database_key()).unwrap();
        assert_eq!(secrets.database_key, database_key());
        assert_eq!(secrets.anchor_secret, anchor_secret());
    }
    // From here on it does not depend on Electron's entry.
    assert_eq!(store.entry("database-key"), Some(database_key()));

    // Electron rotated the key after this app copied it.
    let stale = "ee".repeat(32);
    let store = FakeStore::with(&[("database-key", &stale)]);
    let secrets = folder.resolve(&store, &database_key()).unwrap();
    assert_eq!(secrets.database_key, database_key());
    assert_eq!(store.entry("database-key"), Some(stale));

    // The envelope outlives a database that was deleted.
    let folder = Folder::from_electron();
    let secrets = folder.resolve(&FakeStore::default(), "").unwrap();
    assert_eq!(secrets.database_key, database_key());
}

#[test]
fn a_database_whose_key_is_missing_or_wrong_never_gets_a_new_one() {
    let folder = Folder::new();
    folder.put("local.db", b"sealed");
    let store = FakeStore::default();
    let refused = folder.resolve(&store, &database_key()).err();
    assert!(matches!(refused, Some(KeyError::Missing)));
    assert!(store.entries.borrow().is_empty());

    let other = "ee".repeat(32);
    let store = FakeStore::with(&[("database-key", &other)]);
    let refused = folder.resolve(&store, &database_key()).err();
    assert!(matches!(refused, Some(KeyError::Wrong)));
    assert_eq!(store.entry("database-key"), Some(other.clone()));

    let folder = Folder::from_electron();
    folder.put("local.db", b"sealed");
    let refused = folder.resolve(&FakeStore::default(), &other).err();
    assert!(matches!(refused, Some(KeyError::Wrong)));

    folder.put(".dbkey.enc", b"v10 damaged");
    let refused = folder.resolve(&FakeStore::default(), &database_key()).err();
    assert!(matches!(refused, Some(KeyError::PreviousKeyUnreadable(_))));

    // The WAL alone is data too.
    let folder = Folder::new();
    folder.put("local.db", b"");
    folder.put("local.db-wal", b"frames");
    let refused = folder.resolve(&FakeStore::default(), "").err();
    assert!(matches!(refused, Some(KeyError::Missing)));
}

#[test]
fn a_signed_history_never_gets_a_new_secret() {
    let folder = Folder::new();
    folder.put("local.db", b"sealed");
    let store = FakeStore::with(&[("database-key", &database_key())]);
    let resolve = |folder: &Folder, store: &FakeStore, signer: &str| {
        folder.resolve_signed(store, &database_key(), Some(signer))
    };
    let refused = resolve(&folder, &store, "lost").err();
    assert!(matches!(refused, Some(KeyError::HistoryNotSigned)));
    assert_eq!(store.entry("audit-anchor-key"), None);

    // Neither of the two that are kept.
    let folder = Folder::from_electron();
    folder.put("local.db", b"sealed");
    let own = "ee".repeat(32);
    store.write("audit-anchor-key", &own).unwrap();
    let refused = resolve(&folder, &store, "lost").err();
    assert!(matches!(refused, Some(KeyError::HistoryNotSigned)));
    assert_eq!(store.entry("audit-anchor-key"), Some(own));
}

#[test]
fn each_history_gets_the_secret_that_signed_it() {
    let (own_key, own_secret) = ("11".repeat(32), "22".repeat(32));
    let both = || {
        FakeStore::with(&[
            ("database-key", &own_key),
            ("audit-anchor-key", &own_secret),
        ])
    };

    // This app, Electron again with new secrets, and back here.
    let (folder, store) = (Folder::from_electron(), both());
    folder.put("local.db", b"sealed");
    for _ in 0..2 {
        let found = folder
            .resolve_signed(&store, &database_key(), Some(&anchor_secret()))
            .unwrap();
        assert_eq!(found.anchor_secret, anchor_secret());
        assert_eq!(store.entry("audit-anchor-key"), Some(own_secret.clone()));
    }
    // From here on this app does not need the files of Electron.
    let alone = Folder::new();
    alone.put("local.db", b"sealed");
    let found = alone
        .resolve_signed(&store, &database_key(), Some(&anchor_secret()))
        .unwrap();
    assert_eq!(found.anchor_secret, anchor_secret());
    assert_eq!(store.entry("database-key"), Some(own_key.clone()));

    // With both names taken, those files still work and no entry changes.
    let taken = "33".repeat(32);
    let full = both();
    full.write("electron-database-key", &taken).unwrap();
    full.write("electron-audit-anchor-key", &taken).unwrap();
    let before = full.entries.borrow().clone();
    let found = folder
        .resolve_signed(&full, &database_key(), Some(&anchor_secret()))
        .unwrap();
    assert_eq!(found.anchor_secret, anchor_secret());
    assert_eq!(*full.entries.borrow(), before);

    // With no history yet, both secrets come from Electron.
    let found = folder.resolve(&store, &database_key()).unwrap();
    assert_eq!(found.anchor_secret, anchor_secret());

    // Electron opened the folder of this app: it left its secrets and could not open the data.
    let found = folder
        .resolve_signed(&store, &own_key, Some(&own_secret))
        .unwrap();
    assert_eq!(found.database_key, own_key);
    assert_eq!(found.anchor_secret, own_secret);

    // Electron changed only the key of the database.
    let found = folder
        .resolve_signed(&store, &database_key(), Some(&own_secret))
        .unwrap();
    assert_eq!(found.anchor_secret, own_secret);

    // Only this app was ever here.
    let folder = Folder::new();
    folder.put("local.db", b"sealed");
    let found = folder
        .resolve_signed(&both(), &own_key, Some(&own_secret))
        .unwrap();
    assert_eq!(found.anchor_secret, own_secret);
}

#[test]
fn what_electron_left_unfinished_or_in_clear_text_is_not_opened() {
    for name in [
        ".dbkey.enc.next",
        "local.db.pre-rotation.bak",
        "local.db.pre-encryption.bak",
        "local.db.restore-transaction.json",
    ] {
        let folder = Folder::from_electron();
        folder.put("local.db", b"sealed");
        folder.put(name, b"x");
        let refused = folder.resolve(&FakeStore::default(), &database_key()).err();
        assert!(matches!(refused, Some(KeyError::Unfinished(_))), "{name}");
    }

    let folder = Folder::from_electron();
    folder.put("local.db", b"SQLite format 3\0 and more");
    let refused = folder.resolve(&FakeStore::default(), &database_key()).err();
    assert!(matches!(refused, Some(KeyError::ClearText)));
}

/// Sealed with Node's `aes-256-gcm`, in the layout Electron uses on Windows.
#[test]
fn the_windows_format_opens_only_with_its_key() {
    let sealed = hex::decode("76313009090909090909090909090946e7e5f6df92a003c100aa5a8788c2bdb5d20291558c96a20ecc27c4b4166018b28786a183304b721ed1c474255682b61d36fff673f6cf2c040d60f537741becfd12fe2f7b8c26d9d8c204858ca1a58d").unwrap();
    let opened = pv_keystore::open_with_key(&[7; 32], &sealed);
    assert_eq!(opened, Some(database_key()));
    assert_eq!(pv_keystore::open_with_key(&[8; 32], &sealed), None);
}
