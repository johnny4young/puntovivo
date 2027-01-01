//! AWS credentials for Textract, resolved like the default chain of the AWS SDK
//! for JavaScript: environment keys, profiles (including SSO, assumed roles and
//! `credential_process`), web identity, container role and instance role.

use std::future::Future;
use std::time::{Duration, SystemTime};

use aws_config::Region;
use aws_config::ecs::EcsCredentialsProvider;
use aws_config::imds;
use aws_config::imds::credentials::ImdsCredentialsProvider;
use aws_config::meta::credentials::CredentialsProviderChain;
use aws_config::profile::ProfileFileCredentialsProvider;
use aws_config::provider_config::ProviderConfig;
use aws_config::web_identity_token::WebIdentityTokenCredentialsProvider;
use aws_credential_types::Credentials;
use aws_credential_types::provider::ProvideCredentials;
use aws_credential_types::provider::error::CredentialsError;
use aws_smithy_runtime_api::client::http::{
    HttpClient, HttpConnector, HttpConnectorFuture, HttpConnectorSettings, SharedHttpConnector,
};
use aws_smithy_runtime_api::client::orchestrator::{HttpRequest, HttpResponse};
use aws_smithy_runtime_api::client::result::ConnectorError;
use aws_smithy_runtime_api::client::runtime_components::RuntimeComponents;
use aws_smithy_types::body::SdkBody;
use tokio::sync::Mutex;

use crate::error::{TrpcCode, TrpcError};
use crate::procedures::ai_providers::{
    provider_client_builder, read_response_bytes_capped, textract_env_credentials,
};

/// Covers an SSO refresh or an assumed role; the invoice request waits for it.
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(10);
/// Outside AWS nothing answers the instance metadata address.
const METADATA_TIMEOUT: Duration = Duration::from_secs(1);
/// Same margin as the JavaScript SDK.
const REFRESH_BEFORE: Duration = Duration::from_secs(5 * 60);
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;

/// Credentials for one Textract call, or a configuration error when there are none.
pub(super) async fn require_textract_credentials(region: &str) -> Result<Credentials, TrpcError> {
    static CACHE: CredentialCache = CredentialCache::new();
    let resolved = match textract_env_credentials() {
        Some(credentials) => credentials,
        None => {
            CACHE
                .get(resolve_from_chain(region, ProviderHttp, RESOLVE_TIMEOUT))
                .await
        }
    };
    resolved.ok_or_else(|| {
        TrpcError::new(
            TrpcCode::BadRequest,
            "Textract is not configured (set AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY, AWS_PROFILE or an AWS role)",
        )
        .with_error_code("AI_PROVIDER_ERROR")
    })
}

async fn resolve_from_chain(
    region: &str,
    http: impl HttpClient + 'static,
    timeout: Duration,
) -> Option<Credentials> {
    let config = ProviderConfig::without_region()
        .with_region(Some(Region::new(region.to_string())))
        .with_http_client(http);
    let metadata = imds::Client::builder()
        .configure(&config)
        .connect_timeout(METADATA_TIMEOUT)
        .read_timeout(METADATA_TIMEOUT)
        .operation_attempt_timeout(METADATA_TIMEOUT)
        .operation_timeout(METADATA_TIMEOUT)
        .max_attempts(1)
        .build();
    let chain = CredentialsProviderChain::first_try(
        "Profile",
        ProfileFileCredentialsProvider::builder()
            .configure(&config)
            .build(),
    )
    .or_else(
        "WebIdentityToken",
        WebIdentityTokenCredentialsProvider::builder()
            .configure(&config)
            .build(),
    )
    .or_else(
        "Container",
        EcsCredentialsProvider::builder().configure(&config).build(),
    )
    .or_else(
        "InstanceMetadata",
        ImdsCredentialsProvider::builder()
            .configure(&config)
            .imds_client(metadata)
            .build(),
    );
    // Only the kind is logged: a source can quote a profile, a URL or a token.
    let kind = match tokio::time::timeout(timeout, chain.provide_credentials()).await {
        Ok(Ok(credentials)) => return Some(credentials),
        Ok(Err(CredentialsError::CredentialsNotLoaded(_))) => return None,
        Ok(Err(CredentialsError::InvalidConfiguration(_))) => "invalid configuration",
        Err(_) | Ok(Err(CredentialsError::ProviderTimedOut(_))) => "timed out",
        Ok(Err(_)) => "provider error",
    };
    tracing::warn!(kind, "AWS credentials could not be resolved");
    None
}

/// Keeps expiring credentials only; static ones are read again so an edited
/// profile applies to the next invoice.
struct CredentialCache(Mutex<Option<Credentials>>);

impl CredentialCache {
    const fn new() -> Self {
        Self(Mutex::const_new(None))
    }

    async fn get(&self, resolve: impl Future<Output = Option<Credentials>>) -> Option<Credentials> {
        // Held while resolving, so concurrent invoices refresh once.
        let mut cached = self.0.lock().await;
        let valid_for = |credentials: &Credentials, margin: Duration| {
            credentials
                .expiry()
                .is_some_and(|expiry| expiry > SystemTime::now() + margin)
        };
        if let Some(credentials) = cached.as_ref()
            && valid_for(credentials, REFRESH_BEFORE)
        {
            return Some(credentials.clone());
        }
        let fresh = resolve.await;
        if let Some(credentials) = &fresh {
            *cached = Some(credentials.clone());
            return fresh;
        }
        // A failed refresh does not waste credentials that still work.
        cached
            .clone()
            .filter(|credentials| valid_for(credentials, Duration::ZERO))
    }
}

/// Sends the SDK's requests through the provider client, so the workspace has
/// one TLS stack and one certificate policy.
#[derive(Debug)]
struct ProviderHttp;

impl HttpClient for ProviderHttp {
    fn http_connector(
        &self,
        settings: &HttpConnectorSettings,
        _components: &RuntimeComponents,
    ) -> SharedHttpConnector {
        SharedHttpConnector::new(ProviderConnector {
            connect_timeout: settings.connect_timeout(),
            read_timeout: settings.read_timeout(),
        })
    }
}

#[derive(Debug)]
struct ProviderConnector {
    connect_timeout: Option<Duration>,
    read_timeout: Option<Duration>,
}

impl HttpConnector for ProviderConnector {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        let (connect, read) = (self.connect_timeout, self.read_timeout);
        HttpConnectorFuture::new(async move { send(request, connect, read).await })
    }
}

async fn send(
    request: HttpRequest,
    connect_timeout: Option<Duration>,
    read_timeout: Option<Duration>,
) -> Result<HttpResponse, ConnectorError> {
    let failed = |err: reqwest::Error| {
        if err.is_timeout() {
            ConnectorError::timeout(err.into())
        } else {
            ConnectorError::io(err.into())
        }
    };
    let mut client = provider_client_builder(RESOLVE_TIMEOUT)
        .map_err(|err| ConnectorError::user(format!("{err:?}").into()))?;
    if let Some(timeout) = connect_timeout {
        client = client.connect_timeout(timeout);
    }
    if let Some(timeout) = read_timeout {
        client = client.read_timeout(timeout);
    }
    // Container and instance endpoints are plain http on the local link.
    if request.uri().starts_with("http://") {
        client = client.no_proxy();
    }
    let method = reqwest::Method::from_bytes(request.method().as_bytes())
        .map_err(|err| ConnectorError::user(err.into()))?;
    let body = request
        .body()
        .bytes()
        .ok_or_else(|| ConnectorError::user("streaming request body".into()))?
        .to_vec();
    let mut outgoing = client
        .build()
        .map_err(failed)?
        .request(method, request.uri())
        .body(body);
    for (name, value) in request.headers() {
        outgoing = outgoing.header(name, value);
    }
    let incoming = outgoing.send().await.map_err(failed)?;
    let status = incoming.status().as_u16();
    let headers = incoming.headers().clone();
    let body = read_response_bytes_capped(incoming, MAX_RESPONSE_BYTES, "AWS credentials")
        .await
        .map_err(|_| ConnectorError::io("AWS credentials response could not be read".into()))?;
    let status = status
        .try_into()
        .map_err(|_| ConnectorError::user("invalid response status".into()))?;
    let mut response = HttpResponse::new(status, SdkBody::from(body));
    for (name, value) in &headers {
        if let Ok(value) = value.to_str() {
            response
                .headers_mut()
                .append(name.as_str().to_string(), value.to_string());
        }
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::process::Command;
    use std::time::Instant;

    const CASE: &str = "PV_TEST_AWS_CREDENTIALS";
    const EXPIRES: &str = "2099-01-01T00:00:00Z";

    /// Answers every AWS service the chain can ask, or none of them.
    #[derive(Debug, Clone)]
    struct FakeAws {
        silent: bool,
    }

    impl HttpClient for FakeAws {
        fn http_connector(
            &self,
            _settings: &HttpConnectorSettings,
            _components: &RuntimeComponents,
        ) -> SharedHttpConnector {
            SharedHttpConnector::new(self.clone())
        }
    }

    impl HttpConnector for FakeAws {
        fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
            if self.silent {
                return HttpConnectorFuture::new(std::future::pending());
            }
            let body = request.body().bytes().unwrap_or_default();
            let body = String::from_utf8_lossy(body);
            let sts = |action: &str, key: &str| {
                format!(
                    "<{action}Response><{action}Result><Credentials><AccessKeyId>{key}</AccessKeyId><SecretAccessKey>s</SecretAccessKey><SessionToken>t</SessionToken><Expiration>{EXPIRES}</Expiration></Credentials></{action}Result></{action}Response>"
                )
            };
            let json = |key: &str| {
                format!(
                    r#"{{"Code":"Success","AccessKeyId":"{key}","SecretAccessKey":"s","Token":"t","Expiration":"{EXPIRES}"}}"#
                )
            };
            let uri = request.uri();
            let answer = match uri {
                _ if uri.contains("//sts.") && body.contains("AssumeRoleWithWebIdentity") => {
                    sts("AssumeRoleWithWebIdentity", "AKIAWEBIDENTITY")
                }
                _ if uri.contains("//sts.") => sts("AssumeRole", "AKIAASSUMED"),
                _ if uri.contains("//portal.sso.") => {
                    r#"{"roleCredentials":{"accessKeyId":"AKIASSO","secretAccessKey":"s","sessionToken":"t","expiration":4070908800000}}"#.to_string()
                }
                _ if uri.contains("169.254.170.2") => json("AKIACONTAINER"),
                _ if uri.ends_with("/latest/api/token") => "token".to_string(),
                _ if uri.ends_with("/security-credentials/") => "till-role".to_string(),
                _ if uri.ends_with("/security-credentials/till-role") => json("AKIAINSTANCE"),
                _ => panic!("unexpected request to {uri}"),
            };
            let mut response = HttpResponse::new(200.try_into().unwrap(), SdkBody::from(answer));
            response
                .headers_mut()
                .insert("x-aws-ec2-metadata-token-ttl-seconds", "60");
            HttpConnectorFuture::ready(Ok(response))
        }
    }

    /// Runs only in the process that [`resolved_with`] starts with its own environment.
    #[tokio::test]
    async fn resolve_in_child_process() {
        let Ok(case) = std::env::var(CASE) else {
            return;
        };
        let started = Instant::now();
        let credentials = match textract_env_credentials() {
            Some(credentials) => credentials,
            None => {
                let http = FakeAws {
                    silent: case == "silent",
                };
                resolve_from_chain("us-east-1", http, RESOLVE_TIMEOUT).await
            }
        };
        assert!(started.elapsed() < RESOLVE_TIMEOUT);
        let key = credentials
            .as_ref()
            .map_or("none", Credentials::access_key_id);
        println!("\nRESOLVED={key};");
    }

    fn resolved_with(home: &Path, case: &str, env: &[(&str, &str)]) -> String {
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "procedures::aws_credentials::tests::resolve_in_child_process",
                "--nocapture",
            ])
            .env_clear()
            .env("HOME", home)
            .env("USERPROFILE", home)
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env(CASE, case)
            .envs(env.iter().copied())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        text.split_once("RESOLVED=")
            .and_then(|(_, rest)| rest.split_once(';'))
            .map(|(key, _)| key.to_string())
            .unwrap_or(text)
    }

    #[test]
    fn credentials_come_from_the_same_sources_as_the_javascript_sdk() {
        let home = tempfile::tempdir().unwrap();
        let aws = home.path().join(".aws");
        std::fs::create_dir_all(aws.join("sso/cache")).unwrap();
        std::fs::write(
            aws.join("credentials"),
            "[shop]\naws_access_key_id = AKIASHOP\naws_secret_access_key = s\n",
        )
        .unwrap();
        std::fs::write(
            aws.join("config"),
            "[profile till]\nrole_arn = arn:aws:iam::123456789012:role/till\nsource_profile = shop\n\
             [profile staff]\nsso_start_url = https://example.awsapps.com/start\nsso_region = us-east-1\n\
             sso_account_id = 123456789012\nsso_role_name = till\n\
             [profile helper]\ncredential_process = echo '{\"Version\":1,\"AccessKeyId\":\"AKIAPROCESS\",\"SecretAccessKey\":\"s\"}'\n",
        )
        .unwrap();
        let cached_session = sha1_hex(b"https://example.awsapps.com/start");
        std::fs::write(
            aws.join(format!("sso/cache/{cached_session}.json")),
            format!(r#"{{"accessToken":"a","expiresAt":"{EXPIRES}","region":"us-east-1","startUrl":"https://example.awsapps.com/start"}}"#),
        )
        .unwrap();
        let token = home.path().join("token");
        std::fs::write(&token, "jwt").unwrap();
        let token = token.to_str().unwrap();
        const KEYS: [(&str, &str); 2] = [
            ("AWS_ACCESS_KEY_ID", "AKIAENV"),
            ("AWS_SECRET_ACCESS_KEY", "s"),
        ];
        let cases = [
            ("environment", KEYS.to_vec(), "AKIAENV"),
            ("profile", vec![("AWS_PROFILE", "shop")], "AKIASHOP"),
            (
                "a profile wins over keys",
                [&KEYS[..], &[("AWS_PROFILE", "shop")]].concat(),
                "AKIASHOP",
            ),
            ("role", vec![("AWS_PROFILE", "till")], "AKIAASSUMED"),
            ("sso", vec![("AWS_PROFILE", "staff")], "AKIASSO"),
            ("process", vec![("AWS_PROFILE", "helper")], "AKIAPROCESS"),
            (
                "web identity",
                vec![
                    ("AWS_WEB_IDENTITY_TOKEN_FILE", token),
                    ("AWS_ROLE_ARN", "arn:aws:iam::123456789012:role/till"),
                ],
                "AKIAWEBIDENTITY",
            ),
            (
                "container",
                vec![("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI", "/role")],
                "AKIACONTAINER",
            ),
            ("instance", vec![], "AKIAINSTANCE"),
            ("silent", vec![], "none"),
        ];
        for (case, env, expected) in cases {
            assert_eq!(resolved_with(home.path(), case, &env), expected, "{case}");
        }
    }

    fn sha1_hex(data: &[u8]) -> String {
        let digest = ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, data);
        hex::encode(digest)
    }

    fn expiring(key: &str, seconds: u64) -> Credentials {
        let expiry = SystemTime::now() + Duration::from_secs(seconds);
        Credentials::new(key, "s", None, Some(expiry), "test")
    }

    #[tokio::test]
    async fn expiring_credentials_are_refreshed_before_they_end() {
        let cache = CredentialCache::new();
        let key = |found: Option<Credentials>| found.map(|c| c.access_key_id().to_string());
        let first = cache.get(async { Some(expiring("FIRST", 3600)) }).await;
        assert_eq!(key(first).as_deref(), Some("FIRST"));
        let reused = cache.get(async { panic!("still valid") }).await;
        assert_eq!(key(reused).as_deref(), Some("FIRST"));

        *cache.0.lock().await = Some(expiring("ENDING", 60));
        let kept = cache.get(async { None }).await;
        assert_eq!(key(kept).as_deref(), Some("ENDING"));
        let renewed = cache.get(async { Some(expiring("SECOND", 3600)) }).await;
        assert_eq!(key(renewed).as_deref(), Some("SECOND"));

        *cache.0.lock().await = Some(expiring("ENDED", 0));
        assert_eq!(key(cache.get(async { None }).await), None);

        let fixed = Credentials::new("STATIC", "s", None, None, "test");
        cache.get(async { Some(fixed) }).await;
        let edited = Credentials::new("EDITED", "s", None, None, "test");
        let edited = cache.get(async { Some(edited) }).await;
        assert_eq!(key(edited).as_deref(), Some("EDITED"));
    }

    #[tokio::test]
    async fn the_connector_carries_method_headers_body_and_status() {
        use axum::http::{HeaderMap, StatusCode};
        let app = axum::Router::new().route(
            "/token",
            axum::routing::put(|headers: HeaderMap, body: String| async move {
                let sent = headers["x-sent"].to_str().unwrap().to_string();
                (StatusCode::ACCEPTED, [("x-answer", sent)], body + "!")
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let request = http::Request::put(format!("http://{address}/token"))
            .header("x-sent", "yes")
            .body(SdkBody::from("hi"))
            .unwrap();
        let request = HttpRequest::try_from(request).unwrap();
        let response = send(request, None, None).await.unwrap();
        assert_eq!(response.status().as_u16(), 202);
        assert_eq!(response.headers().get("x-answer"), Some("yes"));
        assert_eq!(response.body().bytes(), Some(b"hi!".as_slice()));
    }
}
