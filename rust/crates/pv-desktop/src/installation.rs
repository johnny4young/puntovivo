//! Where an installation keeps its data and its secrets: the places of the Electron app, so an
//! update opens what is already there.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use pv_db::audit::{AuditAnchorKey, is_signed_by};
use pv_db::audit_anchor::{AuditAnchorStore, AuditState};
use pv_db::{DatabaseConfig, DbError, open_connection};
use pv_keystore::{Database, KeyError, SecretStore, SystemStore, resolve};
use pv_trpc::ServerConfig;

/// The name `apps/desktop` gives itself, which names its folder and its Keychain entries.
const APP_NAME: &str = "Puntovivo";
/// Keeps a development build away from the entries of the installed app.
const DEV_APP_NAME: &str = "Puntovivo Dev";

pub struct Installation {
    app_name: &'static str,
    /// Electron's `userData`.
    dir: PathBuf,
}

impl Installation {
    /// The installation this process uses when nobody chose a database. A development build
    /// has none, unless `PUNTOVIVO_DESKTOP_DATA_DIR` gives it a folder.
    pub fn find(
        is_debug_build: bool,
        os: &str,
        home: Option<PathBuf>,
        env: impl Fn(&str) -> Option<OsString>,
    ) -> Result<Option<Self>, String> {
        let env = |name: &str| env(name).filter(|value| !value.is_empty());
        if is_debug_build {
            return Ok(env("PUNTOVIVO_DESKTOP_DATA_DIR").map(|dir| Self {
                app_name: DEV_APP_NAME,
                dir: dir.into(),
            }));
        }
        let parent = match os {
            "macos" => home.map(|home| home.join("Library/Application Support")),
            "windows" => env("APPDATA").map(PathBuf::from),
            _ => env("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .or_else(|| home.map(|home| home.join(".config"))),
        };
        match parent.filter(|parent| parent.is_absolute()) {
            Some(parent) => Ok(Some(Self {
                app_name: APP_NAME,
                dir: parent.join(APP_NAME),
            })),
            None => Err("the system does not say where this user keeps app data".to_string()),
        }
    }

    pub fn database_path(&self) -> PathBuf {
        self.dir.join("data").join("local.db")
    }

    /// Makes `config` use these data. The secrets of the environment are for a database that
    /// the environment also chose, so these data never open or get sealed with them.
    pub fn select(&self, config: &mut ServerConfig) -> Result<(), String> {
        config.db_path = self
            .database_path()
            .into_os_string()
            .into_string()
            .map_err(|_| "the data folder is not valid text".to_string())?;
        config.encryption_key = None;
        config.audit_anchor_key = None;
        config.external_order_key = None;
        Ok(())
    }

    /// Fills in the secrets, from the secure store of the system.
    pub fn unlock(&self, config: &mut ServerConfig) -> Result<(), KeyError> {
        self.unlock_with(&SystemStore::new(self.app_name, self.dir.clone()), config)
    }

    fn unlock_with(
        &self,
        store: &dyn SecretStore,
        config: &mut ServerConfig,
    ) -> Result<(), KeyError> {
        let path = self.database_path();
        let data = InstalledData(&path);
        let secrets = resolve(&path, store, &data)?;
        let audit_state = AuditState::read(data.dir(), |sealed| {
            store.open_electron(sealed).map_err(|err| err.to_string())
        })
        .map_err(|detail| KeyError::AuditStateUnreadable {
            detail,
            is_upgraded: data.is_upgraded(&secrets.database_key),
        })?;
        config.encryption_key = Some(secrets.database_key);
        config.audit_anchor_key = Some(secrets.anchor_secret);
        config.audit_state = Some(audit_state);
        Ok(())
    }
}

struct InstalledData<'a>(&'a Path);

fn unchecked(err: DbError) -> KeyError {
    KeyError::Database(err.to_string())
}

impl InstalledData<'_> {
    fn config(&self, key: Option<&str>) -> DatabaseConfig {
        DatabaseConfig::new(self.0.to_string_lossy()).with_encryption_key(key.map(str::to_string))
    }

    fn dir(&self) -> &Path {
        self.0.parent().unwrap_or(Path::new(""))
    }

    /// Whether an earlier start got as far as upgrading the database.
    fn is_upgraded(&self, key: &str) -> bool {
        self.0.exists()
            && open_connection(&self.config(Some(key)))
                .is_ok_and(|conn| pv_db::schema::is_current(&conn).unwrap_or(true))
    }
}

impl Database for InstalledData<'_> {
    fn opens_with(&self, key: &str) -> Result<bool, KeyError> {
        match open_connection(&self.config(Some(key))) {
            Ok(_) => Ok(true),
            Err(err) if err.is_unreadable() => Ok(false),
            Err(err) => Err(unchecked(err)),
        }
    }

    fn is_signed_by(&self, key: Option<&str>, secret: &str) -> Result<bool, KeyError> {
        let conn = key
            .map(|key| open_connection(&self.config(Some(key))))
            .transpose()
            .map_err(unchecked)?;
        let store =
            AuditAnchorStore::new(self.dir(), secret, &self.config(None)).map_err(unchecked)?;
        let anchor = AuditAnchorKey::from_source(secret).with_store(store);
        is_signed_by(conn.as_ref(), &anchor).map_err(unchecked)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::fs;

    use pv_db::audit::confirm_heads;
    use pv_trpc::AppState;
    use pv_trpc::first_run::claim_installation;
    use serde_json::json;

    use super::*;

    /// An absolute path on every system.
    fn root() -> PathBuf {
        std::env::temp_dir()
    }

    fn find(debug: bool, os: &str, vars: &[(&str, &str)]) -> Result<Option<Installation>, String> {
        Installation::find(debug, os, Some(root().join("ana")), |name| {
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.into())
        })
    }

    #[test]
    fn a_release_uses_the_folder_of_the_electron_app() {
        let path = |os: &str, vars: &[(&str, &str)]| {
            let found = find(false, os, vars).unwrap().unwrap();
            assert_eq!(found.app_name, "Puntovivo");
            found.database_path()
        };
        assert_eq!(
            path("macos", &[]),
            root().join("ana/Library/Application Support/Puntovivo/data/local.db")
        );
        assert_eq!(
            path("linux", &[("XDG_CONFIG_HOME", "")]),
            root().join("ana/.config/Puntovivo/data/local.db")
        );
        assert_eq!(
            path("linux", &[("XDG_CONFIG_HOME", root().to_str().unwrap())]),
            root().join("Puntovivo/data/local.db")
        );
        assert_eq!(
            path("windows", &[("APPDATA", root().to_str().unwrap())]),
            root().join("Puntovivo/data/local.db")
        );
        assert!(find(false, "windows", &[]).is_err());
        // Only a development build can be pointed at another folder.
        assert_eq!(
            path("macos", &[("PUNTOVIVO_DESKTOP_DATA_DIR", "/tmp/x")]),
            path("macos", &[])
        );
    }

    #[test]
    fn a_development_build_never_finds_the_installed_app() {
        assert!(find(true, "macos", &[]).unwrap().is_none());
        let found = find(true, "macos", &[("PUNTOVIVO_DESKTOP_DATA_DIR", "/tmp/x")]);
        let found = found.unwrap().unwrap();
        assert_eq!(found.app_name, "Puntovivo Dev");
        assert_eq!(found.database_path(), Path::new("/tmp/x/data/local.db"));
    }

    /// Electron's secrets, "sealed" by reversing them.
    #[derive(Default)]
    struct FakeStore(RefCell<HashMap<String, String>>);

    impl SecretStore for FakeStore {
        fn read(&self, name: &str) -> Result<Option<String>, KeyError> {
            Ok(self.0.borrow().get(name).cloned())
        }

        fn write(&self, name: &str, secret: &str) -> Result<(), KeyError> {
            let mut entries = self.0.borrow_mut();
            entries.insert(name.to_string(), secret.to_string());
            Ok(())
        }

        fn open_electron(&self, sealed: &[u8]) -> Result<String, KeyError> {
            let text = String::from_utf8(sealed.iter().rev().copied().collect());
            text.map_err(|_| KeyError::PreviousKeyUnreadable("not sealed here".to_string()))
        }
    }

    fn sealed(text: &str) -> Vec<u8> {
        text.bytes().rev().collect()
    }

    struct Folder(PathBuf);

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    impl Folder {
        fn new() -> (Self, Installation) {
            let dir = root().join(format!("pv-desktop-{}", pv_db::nanoid_21()));
            fs::create_dir_all(dir.join("data")).unwrap();
            let installation = Installation {
                app_name: DEV_APP_NAME,
                dir: dir.clone(),
            };
            (Self(dir), installation)
        }

        fn put(&self, name: &str, content: &[u8]) {
            fs::write(self.0.join("data").join(name), content).unwrap();
        }
    }

    /// As a start of the app, up to an open database.
    fn start(installation: &Installation, store: &FakeStore) -> Result<AppState, String> {
        let mut config = ServerConfig::from_env();
        installation.select(&mut config)?;
        config.upstream_fastify_url = None;
        config.exclusive_database = true;
        installation
            .unlock_with(store, &mut config)
            .map_err(|err| err.to_string())?;
        AppState::open(config).map_err(|err| err.to_string())
    }

    /// Creates the business, which starts its audit history.
    fn set_up(state: &AppState) {
        let random = format!("Aa1!{}", pv_db::nanoid_21());
        let form = json!({
            "ownerName": "Ana", "email": "ana@tienda.co", "password": random,
            "businessName": "Tienda", "siteName": "Centro", "countryCode": "CO",
            "presetId": "retail"
        });
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let result = runtime.block_on(claim_installation(state, form));
        assert_eq!(result["ok"], true, "{result}");
    }

    fn is_history_trusted(state: &AppState) -> bool {
        state
            .db
            .with_conn(|conn| confirm_heads(conn, state.audit_anchor.as_ref()))
            .is_ok()
    }

    #[test]
    fn the_data_of_another_app_open_with_the_secrets_that_made_them() {
        let electron = ["ab".repeat(32), "cd".repeat(32)];
        let (folder, installation) = Folder::new();
        let own = FakeStore::default();
        let state = start(&installation, &own).unwrap();
        set_up(&state);
        drop(state);

        // Electron opens the folder, leaves its secrets, and cannot open the data.
        folder.put(".dbkey.enc", &sealed(&electron[0]));
        folder.put(".anchorkey.enc", &sealed(&electron[1]));
        assert!(is_history_trusted(&start(&installation, &own).unwrap()));

        // Its own data, on a machine whose store still has those of the other ones.
        fs::remove_dir_all(folder.0.join("data")).unwrap();
        fs::create_dir(folder.0.join("data")).unwrap();
        folder.put(".dbkey.enc", &sealed(&electron[0]));
        folder.put(".anchorkey.enc", &sealed(&electron[1]));
        set_up(&start(&installation, &FakeStore::default()).unwrap());
        assert!(is_history_trusted(&start(&installation, &own).unwrap()));

        // They stay in the store, so the files of Electron are not needed again.
        fs::remove_file(folder.0.join("data/.dbkey.enc")).unwrap();
        fs::remove_file(folder.0.join("data/.anchorkey.enc")).unwrap();
        assert!(is_history_trusted(&start(&installation, &own).unwrap()));

        // With no right secret, nothing opens and no new one is made.
        own.0.borrow_mut().remove("electron-audit-anchor-key");
        let before = own.0.borrow().clone();
        assert!(start(&installation, &own).is_err());
        assert_eq!(*own.0.borrow(), before);
    }

    const STATE: &str = pv_db::audit_anchor::STATE_FILE;

    impl Folder {
        fn state(&self) -> Vec<u8> {
            fs::read(self.0.join("data").join(STATE)).unwrap()
        }
    }

    fn run(state: &AppState, sql: &str) {
        let result = state.db.with_conn(|conn| {
            conn.execute_batch(sql)?;
            Ok::<_, DbError>(())
        });
        result.unwrap();
    }

    /// A business of Electron before 1.16, with one migration pending. Returns its state file.
    fn old_business(folder: &Folder, installation: &Installation, store: &FakeStore) -> Vec<u8> {
        let state = start(installation, store).unwrap();
        set_up(&state);
        let (tenant, counter, head_hash) = state
            .db
            .with_conn(|conn| {
                let head = conn.query_row(
                    "SELECT tenant_id, anchor_counter, head_hash FROM audit_chain_heads",
                    [],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, String>(2)?,
                        ))
                    },
                )?;
                Ok::<_, DbError>(head)
            })
            .unwrap();
        run(
            &state,
            "ALTER TABLE cash_sessions DROP cashier_closing_note;
             ALTER TABLE cash_sessions DROP cashier_closing_note_at;
             DELETE FROM __drizzle_migrations
             WHERE rowid = (SELECT max(rowid) FROM __drizzle_migrations)",
        );
        let legacy = json!({ "version": 1, "tenants": { tenant: {
            "version": 2, "pending": [],
            "confirmed": { "counter": counter, "headHash": head_hash }
        } } });
        let file = sealed(&legacy.to_string());
        folder.put(STATE, &file);
        file
    }

    #[test]
    fn an_old_audit_state_changes_only_after_the_upgrade() {
        let (folder, installation) = Folder::new();
        let store = FakeStore::default();
        let file = old_business(&folder, &installation, &store);
        let data = folder.0.join("data");
        let mut config = ServerConfig::from_env();
        installation.select(&mut config).unwrap();
        config.upstream_fastify_url = None;
        config.exclusive_database = true;
        installation.unlock_with(&store, &mut config).unwrap();
        let old_app =
            DatabaseConfig::new(&config.db_path).with_encryption_key(config.encryption_key.clone());

        // The old app is still open.
        let other = open_connection(&old_app).unwrap();
        let refused = start(&installation, &store).err().unwrap();
        assert!(refused.contains("another program"), "{refused}");
        assert_eq!(folder.state(), file);

        // It wrote between the reading of the state and the opening of the database.
        let newer = sealed(r#"{"version":1,"tenants":{}}"#);
        folder.put(STATE, &newer);
        drop(other);
        assert!(matches!(AppState::open(config).err(), Some(DbError::InUse)));
        assert_eq!(folder.state(), newer);
        folder.put(STATE, &file);

        // The copy cannot be made.
        let _ = fs::remove_dir_all(data.join("pre-migration"));
        folder.put("pre-migration", b"in the way");
        let refused = start(&installation, &store).err().unwrap();
        assert!(refused.contains("copy"), "{refused}");
        assert_eq!(folder.state(), file);
        fs::remove_file(data.join("pre-migration")).unwrap();

        // The migration fails.
        let change = |sql: &str| {
            open_connection(&old_app)
                .unwrap()
                .execute_batch(sql)
                .unwrap()
        };
        change("ALTER TABLE cash_sessions ADD cashier_closing_note_at text");
        let refused = start(&installation, &store).err().unwrap();
        assert!(refused.contains("0127"), "{refused}");
        assert_eq!(folder.state(), file);
        change("ALTER TABLE cash_sessions DROP cashier_closing_note_at");

        // It ends after the upgrade and before the state is written.
        let blocked = data.join(format!("{STATE}.tmp"));
        fs::create_dir(&blocked).unwrap();
        assert!(start(&installation, &store).is_err());
        assert_eq!(folder.state(), file);
        assert!(pv_db::schema::is_current(&open_connection(&old_app).unwrap()).unwrap());
        fs::remove_dir(&blocked).unwrap();

        assert!(is_history_trusted(&start(&installation, &store).unwrap()));
        assert!(folder.state().starts_with(b"PVA1"));
        assert!(is_history_trusted(&start(&installation, &store).unwrap()));
    }

    #[test]
    fn an_old_audit_state_that_does_not_open_says_whether_going_back_works() {
        let (folder, installation) = Folder::new();
        let store = FakeStore::default();
        old_business(&folder, &installation, &store);
        let unreadable = [0xff; 40];
        folder.put(STATE, &unreadable);
        let mut config = ServerConfig::from_env();
        installation.select(&mut config).unwrap();
        for expected in [false, true] {
            let refused = installation.unlock_with(&store, &mut config).err();
            assert!(
                matches!(refused, Some(KeyError::AuditStateUnreadable { is_upgraded, .. })
                    if is_upgraded == expected)
            );
            assert_eq!(folder.state(), unreadable);
            // The next round has an upgraded database.
            fs::remove_file(folder.0.join("data").join(STATE)).unwrap();
            let secrets = resolve(
                &installation.database_path(),
                &store,
                &InstalledData(&installation.database_path()),
            )
            .unwrap();
            let mut plain = config.clone();
            plain.encryption_key = Some(secrets.database_key);
            plain.upstream_fastify_url = None;
            drop(AppState::open(plain).unwrap());
            folder.put(STATE, &unreadable);
        }
    }

    #[test]
    fn the_secrets_of_the_environment_never_reach_the_installed_data() {
        let mut config = ServerConfig::from_env();
        config.encryption_key = Some("ab".repeat(32));
        config.audit_anchor_key = Some("cd".repeat(32));
        config.external_order_key = Some("ef".repeat(32));
        let installation = find(false, "macos", &[]).unwrap().unwrap();
        installation.select(&mut config).unwrap();
        assert_eq!(Path::new(&config.db_path), installation.database_path());
        assert_eq!(
            (
                config.encryption_key,
                config.audit_anchor_key,
                config.external_order_key
            ),
            (None, None, None)
        );
    }
}
