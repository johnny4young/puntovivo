//! Where an installation keeps its data and its secrets: the places of the Electron app, so an
//! update opens what is already there.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use pv_db::{DatabaseConfig, open_connection};
use pv_keystore::{KeyError, Probe, SystemStore, resolve};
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

    /// Fills in the secrets, from the secure store of the system.
    pub fn unlock(&self, config: &mut ServerConfig) -> Result<(), KeyError> {
        let path = self.database_path();
        let store = SystemStore::new(self.app_name, self.dir.clone());
        let secrets = resolve(&path, &store, |key| probe(&path, key))?;
        config.encryption_key = Some(secrets.database_key);
        config.audit_anchor_key = Some(secrets.anchor_secret);
        config.audit_state_dir = path.parent().map(Path::to_path_buf);
        Ok(())
    }
}

fn probe(path: &Path, key: &str) -> Result<Probe, KeyError> {
    let failed = |err: pv_db::DbError| KeyError::Database(err.to_string());
    let config = DatabaseConfig::new(path.to_string_lossy()).with_encryption_key(Some(key.into()));
    match open_connection(&config) {
        Ok(conn) => Ok(Probe::Opens {
            has_audit_history: pv_db::audit::has_history(&conn).map_err(failed)?,
        }),
        Err(err) if err.is_unreadable() => Ok(Probe::WrongKey),
        Err(err) => Err(failed(err)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(debug: bool, os: &str, vars: &[(&str, &str)]) -> Result<Option<Installation>, String> {
        Installation::find(debug, os, Some("/home/ana".into()), |name| {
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
            Path::new("/home/ana/Library/Application Support/Puntovivo/data/local.db")
        );
        assert_eq!(
            path("linux", &[("XDG_CONFIG_HOME", "")]),
            Path::new("/home/ana/.config/Puntovivo/data/local.db")
        );
        assert_eq!(
            path("linux", &[("XDG_CONFIG_HOME", "/cfg")]),
            Path::new("/cfg/Puntovivo/data/local.db")
        );
        let roaming = std::env::temp_dir();
        assert_eq!(
            path("windows", &[("APPDATA", roaming.to_str().unwrap())]),
            roaming.join("Puntovivo").join("data").join("local.db")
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
}
