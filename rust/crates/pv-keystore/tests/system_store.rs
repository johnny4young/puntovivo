//! Round trip in the real store. It refuses to run outside a hosted runner.

#![cfg(any(windows, target_os = "macos"))]

use pv_keystore::{SecretStore, SystemStore};

/// On macOS the entries go to the default keychain, which must be the one made for this run.
fn assert_disposable() {
    assert_eq!(std::env::var("GITHUB_ACTIONS").as_deref(), Ok("true"));
    #[cfg(target_os = "macos")]
    {
        let expected = std::env::var("PUNTOVIVO_TEST_KEYCHAIN").unwrap();
        let output = std::process::Command::new("security")
            .args(["default-keychain", "-d", "user"])
            .output()
            .unwrap();
        let current = String::from_utf8(output.stdout).unwrap();
        assert!(expected.ends_with(".keychain-db") && current.contains(&expected));
    }
}

#[test]
#[ignore = "writes to the real store of a hosted runner"]
fn the_real_store_keeps_what_it_gets() {
    assert_disposable();
    let dir = std::env::temp_dir().join(format!("pv-store-{:x}", rand::random::<u64>()));
    let app_name = format!("Puntovivo CI {:x}", rand::random::<u64>());
    let store = SystemStore::new(&app_name, dir.clone());
    assert_eq!(store.read("database-key").unwrap(), None);
    for value in ["ab".repeat(32), "cd".repeat(32)] {
        store.write("database-key", &value).unwrap();
        assert_eq!(store.read("database-key").unwrap(), Some(value));
    }
    #[cfg(windows)]
    opens_what_electron_seals(&store, &dir);
}

/// Seals as Electron does on Windows: AES-GCM, with a key that DPAPI protects.
#[cfg(windows)]
fn opens_what_electron_seals(store: &SystemStore, dir: &std::path::Path) {
    use aes_gcm::aead::{Aead, KeyInit};
    use aes_gcm::{Aes256Gcm, Nonce};
    use base64::Engine as _;

    let key: [u8; 32] = rand::random();
    let protected = windows_dpapi::encrypt_data(&key, windows_dpapi::Scope::User, None).unwrap();
    let encoded = base64::engine::general_purpose::STANDARD
        .encode([b"DPAPI".as_slice(), &protected].concat());
    let state = serde_json::json!({ "os_crypt": { "encrypted_key": encoded } });
    std::fs::create_dir(dir).unwrap();
    std::fs::write(dir.join("Local State"), state.to_string()).unwrap();

    let nonce: [u8; 12] = rand::random();
    let body = Aes256Gcm::new(&key.into())
        .encrypt(Nonce::from_slice(&nonce), b"sealed by Electron".as_slice())
        .unwrap();
    let sealed = [b"v10".as_slice(), &nonce, &body].concat();
    assert_eq!(store.open_electron(&sealed).unwrap(), "sealed by Electron");
    std::fs::remove_dir_all(dir).unwrap();
}
