//! Reads what Electron's `safeStorage` sealed. The formats are Chromium's `OSCrypt`.

use aes::Aes128;
use aes::cipher::block_padding::Pkcs7;
use aes::cipher::{BlockDecryptMut, KeyIvInit};
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use sha1::Sha1;

const PREFIX: &[u8] = b"v10";
const NONCE_LEN: usize = 12;

/// macOS: AES-128-CBC with a key derived from the password that Electron keeps in the Keychain.
pub fn open_with_password(password: &[u8], sealed: &[u8]) -> Option<String> {
    let body = sealed.strip_prefix(PREFIX)?;
    let mut key = [0u8; 16];
    pbkdf2::pbkdf2_hmac::<Sha1>(password, b"saltysalt", 1003, &mut key);
    let plain = cbc::Decryptor::<Aes128>::new(&key.into(), &[b' '; 16].into())
        .decrypt_padded_vec_mut::<Pkcs7>(body)
        .ok()?;
    String::from_utf8(plain).ok()
}

/// Windows: AES-256-GCM with the key that DPAPI protects in `Local State`.
pub fn open_with_key(key: &[u8; 32], sealed: &[u8]) -> Option<String> {
    let (nonce, body) = sealed.strip_prefix(PREFIX)?.split_at_checked(NONCE_LEN)?;
    let plain = Aes256Gcm::new(key.into())
        .decrypt(Nonce::from_slice(nonce), body)
        .ok()?;
    String::from_utf8(plain).ok()
}

/// The sealed key inside `Local State`, still protected by DPAPI.
#[cfg(any(windows, test))]
pub(crate) fn protected_key(local_state: &[u8]) -> Option<Vec<u8>> {
    use base64::Engine as _;

    let state: serde_json::Value = serde_json::from_slice(local_state).ok()?;
    let encoded = state["os_crypt"]["encrypted_key"].as_str()?;
    let sealed = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()?;
    Some(sealed.strip_prefix(b"DPAPI")?.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_protected_key_in_local_state() {
        let state = br#"{"os_crypt":{"encrypted_key":"RFBBUEkBAgM="}}"#;
        assert_eq!(protected_key(state), Some(vec![1, 2, 3]));
        assert_eq!(
            protected_key(br#"{"os_crypt":{"encrypted_key":"AQID"}}"#),
            None
        );
        assert_eq!(protected_key(b"{}"), None);
    }
}
