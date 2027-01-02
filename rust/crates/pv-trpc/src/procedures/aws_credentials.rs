//! AWS credentials for Textract, resolved like the default chain of the AWS SDK
//! for JavaScript: environment keys, profiles (including SSO, assumed roles and
//! `credential_process`), web identity, container role and instance role.

use std::future::Future;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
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
use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared};
use tokio::task::AbortHandle;
use tracing::instrument::WithSubscriber;
use tracing::subscriber::NoSubscriber;

use crate::error::{TrpcCode, TrpcError};
use crate::procedures::ai_providers::{
    provider_client_builder, read_response_bytes_capped, textract_env_credentials,
};

/// Covers an SSO refresh or an assumed role; no invoice request waits longer.
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(10);
/// The SDK cannot stop a hung `credential_process`, so later requests join that lookup
/// instead of starting another process, until it is given up.
const RESOLVE_LIFETIME: Duration = Duration::from_secs(60);
/// Outside AWS nothing answers the instance metadata address.
const METADATA_TIMEOUT: Duration = Duration::from_secs(1);
/// Same margin as the JavaScript SDK.
const REFRESH_BEFORE: Duration = Duration::from_secs(5 * 60);
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;

static CACHE: LazyLock<CredentialCache> = LazyLock::new(CredentialCache::default);

/// Textract rejected these, so the next call must not reuse them until they expire.
pub(super) fn forget_credentials(rejected: &Credentials) {
    CACHE.forget(rejected);
}

/// Credentials for one Textract call, or a configuration error when there are none.
pub(super) async fn require_textract_credentials(region: &str) -> Result<Credentials, TrpcError> {
    let resolved = match textract_env_credentials() {
        Some(credentials) => credentials,
        None => {
            let region = region.to_string();
            CACHE
                .get(RESOLVE_TIMEOUT, async move {
                    resolve_from_chain(&region, ProviderHttp).await
                })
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

async fn resolve_from_chain(region: &str, http: impl HttpClient + 'static) -> Option<Credentials> {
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
    let mut profile = ProfileFileCredentialsProvider::builder().configure(&config);
    // An empty AWS_PROFILE means the default one, as in the JavaScript SDK.
    if std::env::var_os("AWS_PROFILE").is_some_and(|name| name.is_empty()) {
        profile = profile.profile_name("default");
    }
    let chain = CredentialsProviderChain::first_try("Profile", profile.build())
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
    // The SDK logs access key ids and what a credential process prints, so its log is dropped
    // whatever the configured level, and only the kind of failure is logged here.
    let resolving = chain
        .provide_credentials()
        .with_subscriber(NoSubscriber::default());
    let kind = match tokio::time::timeout(RESOLVE_LIFETIME, resolving).await {
        Ok(Ok(credentials)) => return Some(credentials),
        Ok(Err(CredentialsError::CredentialsNotLoaded(_))) => return None,
        Ok(Err(CredentialsError::InvalidConfiguration(_))) => "invalid configuration",
        Err(_) | Ok(Err(CredentialsError::ProviderTimedOut(_))) => "timed out",
        Ok(Err(_)) => "provider error",
    };
    tracing::warn!(kind, "AWS credentials could not be resolved");
    None
}

type Lookup = Shared<BoxFuture<'static, Option<Credentials>>>;

#[derive(Default)]
struct CacheState {
    /// Expiring credentials only; static ones are read again so an edited profile applies
    /// to the next invoice.
    credentials: Option<Credentials>,
    /// With its task, which also ends when nobody is left to poll the shared result.
    lookup: Option<(AbortHandle, Lookup)>,
}

/// Concurrent invoices share one lookup, which runs on its own so that none has to hold a lock.
#[derive(Clone, Default)]
struct CredentialCache(Arc<Mutex<CacheState>>);

impl CredentialCache {
    fn state(&self) -> MutexGuard<'_, CacheState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn get(
        &self,
        wait: Duration,
        resolve: impl Future<Output = Option<Credentials>> + Send + 'static,
    ) -> Option<Credentials> {
        let valid_for = |credentials: &Credentials, margin: Duration| {
            credentials
                .expiry()
                .is_some_and(|expiry| expiry > SystemTime::now() + margin)
        };
        let lookup = {
            let mut state = self.state();
            if let Some(credentials) = state.credentials.as_ref()
                && valid_for(credentials, REFRESH_BEFORE)
            {
                return Some(credentials.clone());
            }
            if state
                .lookup
                .as_ref()
                .is_none_or(|(task, _)| task.is_finished())
            {
                state.lookup = Some(self.start(resolve));
            }
            state.lookup.as_ref().map(|(_, lookup)| lookup.clone())?
        };
        let fresh = match tokio::time::timeout(wait, lookup).await {
            // Static credentials have no expiry.
            Ok(fresh) => fresh.filter(|credentials| {
                credentials.expiry().is_none() || valid_for(credentials, Duration::ZERO)
            }),
            Err(_) => {
                tracing::warn!("AWS credentials are still being resolved");
                None
            }
        };
        // A failed refresh does not waste credentials that still work.
        fresh.or_else(|| {
            let kept = self.state().credentials.clone();
            kept.filter(|credentials| valid_for(credentials, Duration::ZERO))
        })
    }

    fn start(
        &self,
        resolve: impl Future<Output = Option<Credentials>> + Send + 'static,
    ) -> (AbortHandle, Lookup) {
        let cache = self.clone();
        let task = tokio::spawn(async move {
            let fresh = resolve.await;
            if fresh.is_some() {
                cache.state().credentials.clone_from(&fresh);
            }
            fresh
        });
        let handle = task.abort_handle();
        let lookup = task.map(|finished| finished.ok().flatten());
        (handle, lookup.boxed().shared())
    }

    fn forget(&self, rejected: &Credentials) {
        self.state()
            .credentials
            .take_if(|kept| kept.access_key_id() == rejected.access_key_id());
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
    let mut client = provider_client_builder(RESOLVE_TIMEOUT);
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
    use crate::procedures::ai_providers::{
        AiProviderEnvOverrides, TEST_OVERRIDES, call_textract_analyze_expense,
        set_ai_provider_env_overrides,
    };
    use std::path::Path;
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};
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
        // The application's own log, with every level on.
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .init();
        let started = Instant::now();
        let credentials = match textract_env_credentials() {
            Some(credentials) => credentials,
            None => {
                let http = FakeAws {
                    silent: case == "silent",
                };
                resolve_from_chain("us-east-1", http).await
            }
        };
        assert!(started.elapsed() < RESOLVE_TIMEOUT);
        let key = credentials
            .as_ref()
            .map_or("none", Credentials::access_key_id);
        println!("\nRESOLVED={key};");
    }

    /// The resolved key and everything logged on the way.
    fn resolved_with(home: &Path, case: &str, env: &[(&str, &str)]) -> (String, String) {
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
        let (log, rest) = text.split_once("RESOLVED=").unwrap_or((&text, ""));
        let key = rest.split_once(';').map_or("", |(key, _)| key);
        (key.to_string(), log.to_string())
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
             [profile helper]\ncredential_process = echo '{\"Version\":1,\"AccessKeyId\":\"AKIAPROCESS\",\"SecretAccessKey\":\"s\"}'\n\
             [profile broken]\ncredential_process = echo LEAKED-TOKEN >&2 && false\n",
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
            (
                "an empty profile",
                vec![("AWS_PROFILE", "")],
                "AKIAINSTANCE",
            ),
            ("failing process", vec![("AWS_PROFILE", "broken")], "none"),
            ("silent", vec![], "none"),
        ];
        for (case, env, expected) in cases {
            let (key, log) = resolved_with(home.path(), case, &env);
            assert_eq!(key, expected, "{case}: {log}");
            for secret in ["AKIA", "LEAKED-TOKEN"] {
                assert!(!log.contains(secret), "{case}: {log}");
            }
            if case == "failing process" {
                assert!(log.contains("could not be resolved"), "{log}");
            }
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

    const WAIT: Duration = Duration::from_secs(20);

    fn key(found: Option<Credentials>) -> Option<String> {
        found.map(|c| c.access_key_id().to_string())
    }

    #[tokio::test]
    async fn expiring_credentials_are_refreshed_before_they_end() {
        let cache = CredentialCache::default();
        let keep = |credentials| cache.state().credentials = Some(credentials);
        let first = cache
            .get(WAIT, async { Some(expiring("FIRST", 3600)) })
            .await;
        assert_eq!(key(first).as_deref(), Some("FIRST"));
        let reused = cache.get(WAIT, async { panic!("still valid") }).await;
        assert_eq!(key(reused).as_deref(), Some("FIRST"));

        keep(expiring("ENDING", 60));
        let kept = cache.get(WAIT, async { None }).await;
        assert_eq!(key(kept).as_deref(), Some("ENDING"));
        let renewed = cache
            .get(WAIT, async { Some(expiring("SECOND", 3600)) })
            .await;
        assert_eq!(key(renewed).as_deref(), Some("SECOND"));

        keep(expiring("ENDED", 0));
        assert_eq!(key(cache.get(WAIT, async { None }).await), None);

        let fixed = Credentials::new("STATIC", "s", None, None, "test");
        cache.get(WAIT, async { Some(fixed) }).await;
        let edited = Credentials::new("EDITED", "s", None, None, "test");
        let edited = cache.get(WAIT, async { Some(edited) }).await;
        assert_eq!(key(edited).as_deref(), Some("EDITED"));
    }

    #[tokio::test]
    async fn a_lookup_that_ended_unwatched_is_not_joined_later() {
        let cache = CredentialCache::default();
        let fixed = |id| Credentials::new(id, "s", None, None, "test");
        let (answer, lookup) = tokio::sync::oneshot::channel();
        let first = cache.get(Duration::from_millis(20), async { lookup.await.ok() });
        assert!(first.await.is_none());
        answer.send(fixed("OLD")).unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let next = cache.get(WAIT, async move { Some(fixed("NEW")) }).await;
        assert_eq!(key(next).as_deref(), Some("NEW"));

        let ended = cache.get(WAIT, async { Some(expiring("ENDED", 0)) }).await;
        assert_eq!(key(ended), None);
    }

    /// One hung lookup must not add up across requests, nor start once per request.
    #[tokio::test]
    async fn requests_wait_together_for_one_hung_lookup() {
        let cache = CredentialCache::default();
        let (answer, lookup) = tokio::sync::oneshot::channel();
        let short = Duration::from_millis(200);
        let started = Instant::now();
        let first = cache.get(short, async { lookup.await.ok() });
        let extra = Arc::new(AtomicUsize::new(0));
        let another = || {
            let extra = Arc::clone(&extra);
            async move {
                extra.fetch_add(1, Ordering::SeqCst);
                None
            }
        };
        let others = (0..20).map(|_| cache.get(short, another()));
        let (first, others) = tokio::join!(first, futures_util::future::join_all(others));
        assert!(started.elapsed() < short * 10, "{:?}", started.elapsed());
        assert!(first.is_none() && others.iter().all(Option::is_none));

        answer.send(expiring("LATE", 3600)).unwrap();
        let late = cache.get(WAIT, another()).await;
        assert_eq!(key(late).as_deref(), Some("LATE"));
        assert_eq!(
            extra.load(Ordering::SeqCst),
            0,
            "one lookup serves everyone"
        );

        cache.state().credentials = None;
        let crashed = cache.get(WAIT, async { panic!("expected") }).await;
        assert!(crashed.is_none());
        let next = cache
            .get(WAIT, async { Some(expiring("NEXT", 3600)) })
            .await;
        assert_eq!(key(next).as_deref(), Some("NEXT"));
    }

    #[tokio::test]
    async fn credentials_that_textract_rejects_are_resolved_again() {
        let _guard = TEST_OVERRIDES.lock().await;
        let app = axum::Router::new().route(
            "/",
            axum::routing::post(|| async {
                let kind = [("x-amzn-errortype", "ExpiredTokenException")];
                (axum::http::StatusCode::BAD_REQUEST, kind, "{}")
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        set_ai_provider_env_overrides(Some(AiProviderEnvOverrides {
            textract_base_url: Some(endpoint),
            ..Default::default()
        }));

        let revoked = expiring("REVOKED", 3600);
        CACHE.state().credentials = Some(revoked.clone());
        forget_credentials(&expiring("ANOTHER", 3600));
        assert_eq!(
            key(CACHE.state().credentials.clone()).as_deref(),
            Some("REVOKED")
        );
        let answer = call_textract_analyze_expense("AAAA", "us-east-1", 0.01, &revoked).await;
        set_ai_provider_env_overrides(None);
        assert!(answer.is_err_and(|err| err.is_definitive_rejection()));
        assert_eq!(key(CACHE.state().credentials.clone()), None);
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
