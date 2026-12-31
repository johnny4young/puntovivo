//! Lets the web setup page create the first business without ever holding the installation code.

use rand::RngCore;
use serde_json::Value;

use crate::is_url_within_origin;

#[derive(Debug)]
pub struct ClaimRequest {
    pub id: u64,
    pub input: Value,
}

/// Decides which messages from the WebView may claim the installation.
pub struct SetupBridge {
    page_origin: String,
    /// Only the script injected in the main frame knows it. WebKitGTK reports the top page's
    /// address for a message from any frame, so the origin alone would not tell them apart.
    key: String,
}

impl SetupBridge {
    pub fn new(page_origin: String) -> Self {
        let mut key = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut key);
        Self {
            page_origin,
            key: hex::encode(key),
        }
    }

    pub fn script(&self) -> String {
        include_str!("setup_bridge.js").replace("__KEY__", &self.key)
    }

    /// `url` is the sender's address as the WebView reports it, never as the page claims it.
    pub fn accept(&self, url: &str, message: &str) -> Option<ClaimRequest> {
        if !is_url_within_origin(url, &self.page_origin) {
            return None;
        }
        let mut message: Value = serde_json::from_str(message).ok()?;
        if message["key"].as_str() != Some(self.key.as_str()) {
            return None;
        }
        Some(ClaimRequest {
            id: message["id"].as_u64()?,
            input: message["input"].take(),
        })
    }
}

pub fn reply_script(id: u64, result: &Value) -> String {
    format!("window.__puntovivoSetupReply?.({id}, {result})")
}

/// `PUNTOVIVO_DESKTOP_URL` can open another local server. As in Electron, only a development
/// build trusts that page.
pub fn trusts_page(page_origin: &str, own_origins: &[String], is_dev: bool) -> bool {
    is_dev || own_origins.iter().any(|own| own == page_origin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const PAGE: &str = "http://localhost:8090";

    fn message(key: &str) -> String {
        json!({ "key": key, "id": 7, "input": { "ownerName": "Laura" } }).to_string()
    }

    #[test]
    fn only_the_main_frame_of_the_own_page_may_claim() {
        let bridge = SetupBridge::new(PAGE.to_string());
        let valid = message(&bridge.key);

        let claim = bridge
            .accept("http://localhost:8090/login", &valid)
            .unwrap();
        assert_eq!(claim.id, 7);
        assert_eq!(claim.input, json!({ "ownerName": "Laura" }));

        for url in [
            "http://localhost:3000/login",
            "http://localhost:8090.evil.example/",
            "http://localhost:8090@evil.example/",
            "http://192.168.1.20:8090/",
            "https://localhost:8090/",
            "about:srcdoc",
            "blob:http://localhost:8090/1",
            "",
        ] {
            assert!(bridge.accept(url, &valid).is_none(), "{url}");
        }

        let other_run = SetupBridge::new(PAGE.to_string());
        for body in [
            message(&other_run.key),
            message(""),
            json!({ "id": 7, "input": {} }).to_string(),
            json!({ "key": bridge.key, "input": {} }).to_string(),
            json!({ "key": bridge.key, "id": "7);evil(", "input": {} }).to_string(),
            "not json".to_string(),
        ] {
            assert!(bridge.accept(PAGE, &body).is_none(), "{body}");
        }
    }

    #[test]
    fn a_release_build_trusts_only_its_own_server() {
        let own = [PAGE.to_string(), "http://127.0.0.1:8090".to_string()];
        assert!(trusts_page(PAGE, &own, false));
        assert!(trusts_page("http://127.0.0.1:8090", &own, false));
        assert!(!trusts_page("http://localhost:3000", &own, false));
        assert!(trusts_page("http://localhost:3000", &own, true));
    }

    #[test]
    fn a_reply_is_data_and_cannot_add_code() {
        let script = reply_script(3, &json!({ "ok": false, "errorCode": "\");alert(1);//" }));
        assert_eq!(
            script,
            r#"window.__puntovivoSetupReply?.(3, {"ok":false,"errorCode":"\");alert(1);//"})"#
        );
    }
}
