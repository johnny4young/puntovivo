//! Transparent HTTP reverse proxy to the upstream Fastify server for
//! unported routes, SSE streams, binary artifacts, and Fastify slices of mixed
//! tRPC batches.

use std::net::SocketAddr;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, Request, Response, StatusCode};
use bytes::Bytes;
use futures_util::TryStreamExt;
use serde_json::{Map, Value};

use crate::context::resolve_client_ip;
use crate::error::{TrpcCode, TrpcError};

const HOP_BY_HOP_HEADERS: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "host",
];

fn is_hop_by_hop(name: &str) -> bool {
    HOP_BY_HOP_HEADERS
        .iter()
        .any(|h| h.eq_ignore_ascii_case(name))
}

#[derive(Clone)]
pub struct FastifyProxy {
    client: reqwest::Client,
    upstream_base: String,
    authority_mode: String,
}

pub struct ForwardedSubBatch {
    pub items: Vec<Value>,
    pub set_cookies: Vec<HeaderValue>,
    pub retry_after: Option<HeaderValue>,
    pub cache_control: Option<HeaderValue>,
    pub status: StatusCode,
}

impl FastifyProxy {
    pub fn new(upstream_base: impl Into<String>, authority_mode: impl Into<String>) -> Self {
        let base = upstream_base.into().trim_end_matches('/').to_string();
        // Avoid stale HTTP/1.1 keep-alive races against Node's 5s keepAliveTimeout
        // when streaming non-replayable bodies to loopback Fastify.
        let client = crate::http_client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .pool_max_idle_per_host(0)
            .build()
            .expect("reqwest proxy client builds");
        Self {
            client,
            upstream_base: base,
            authority_mode: authority_mode.into(),
        }
    }

    /// Fastify trusts one hop in this mode, and that hop is this process.
    fn trusts_proxy(&self) -> bool {
        self.authority_mode == "site_hub"
    }

    pub fn upstream_base(&self) -> &str {
        &self.upstream_base
    }

    /// Streams any HTTP request directly to upstream Fastify, preserving
    /// method, path/query, headers, cookies, SSE streams, and binary bodies.
    pub async fn forward_raw(&self, req: Request<Body>) -> Response<Body> {
        let (parts, body) = req.into_parts();
        let path_and_query = parts
            .uri
            .path_and_query()
            .map(|pq| pq.as_str())
            .unwrap_or("/");
        let target_url = format!("{}{}", self.upstream_base, path_and_query);

        let Ok(method) = reqwest::Method::from_bytes(parts.method.as_str().as_bytes()) else {
            return bad_gateway("unsupported HTTP method");
        };

        let mut builder = self.client.request(method, &target_url);
        for (name, value) in &parts.headers {
            if is_hop_by_hop(name.as_str())
                || name.as_str().eq_ignore_ascii_case("x-forwarded-for")
                || (!self.trusts_proxy() && name.as_str().eq_ignore_ascii_case("x-forwarded-proto"))
            {
                continue;
            }
            if let Ok(req_name) = reqwest::header::HeaderName::from_bytes(name.as_str().as_bytes())
                && let Ok(req_val) = reqwest::header::HeaderValue::from_bytes(value.as_bytes())
            {
                builder = builder.header(req_name, req_val);
            }
        }

        if self.trusts_proxy() {
            let peer = parts
                .extensions
                .get::<ConnectInfo<SocketAddr>>()
                .map(|info| info.0);
            builder = builder.header(
                "x-forwarded-for",
                resolve_client_ip(&parts.headers, peer, &self.authority_mode).to_string(),
            );
        }

        let stream = body
            .into_data_stream()
            .map_err(|err| std::io::Error::other(err.to_string()));
        builder = builder.body(reqwest::Body::wrap_stream(stream));

        match builder.send().await {
            Ok(upstream_res) => build_streaming_response(upstream_res),
            Err(err) => {
                tracing::error!(error = %err, url = %target_url, "upstream Fastify proxy failed");
                bad_gateway("upstream server unavailable")
            }
        }
    }

    /// Forwards a sub-slice of a mixed tRPC batch to upstream Fastify and
    /// returns the decoded per-item JSON envelopes, any `Set-Cookie` headers,
    /// optional `Retry-After` / `Cache-Control` headers, and the HTTP status.
    pub async fn forward_trpc_subbatch(
        &self,
        method: &Method,
        paths: &[String],
        inputs: &[Option<Value>],
        original_headers: &HeaderMap,
        client_ip: &str,
        is_batch: bool,
    ) -> Result<ForwardedSubBatch, TrpcError> {
        let joined = paths.join(",");
        let mut target_url = format!("{}/api/trpc/{joined}", self.upstream_base);
        let req_method = match *method {
            Method::POST => reqwest::Method::POST,
            Method::GET => reqwest::Method::GET,
            _ => {
                return Err(TrpcError::new(
                    TrpcCode::MethodNotSupported,
                    format!("Unsupported HTTP method {method}"),
                ));
            }
        };

        let mut body_bytes: Option<Bytes> = None;
        if req_method == reqwest::Method::GET {
            let mut query_parts = Vec::new();
            if is_batch {
                query_parts.push("batch=1".to_string());
                let mut input_map = Map::new();
                for (idx, val) in inputs.iter().enumerate() {
                    if let Some(v) = val {
                        input_map.insert(idx.to_string(), v.clone());
                    }
                }
                if !input_map.is_empty() {
                    let encoded = serde_json::to_string(&Value::Object(input_map))
                        .unwrap_or_else(|_| "{}".to_string());
                    query_parts.push(format!("input={}", urlencoding_query(&encoded)));
                }
            } else if let Some(Some(single)) = inputs.first() {
                let encoded = serde_json::to_string(single).unwrap_or_else(|_| "{}".to_string());
                query_parts.push(format!("input={}", urlencoding_query(&encoded)));
            }
            if !query_parts.is_empty() {
                target_url.push('?');
                target_url.push_str(&query_parts.join("&"));
            }
        } else {
            if is_batch {
                target_url.push_str("?batch=1");
                let mut input_map = Map::new();
                for (idx, val) in inputs.iter().enumerate() {
                    if let Some(v) = val {
                        input_map.insert(idx.to_string(), v.clone());
                    }
                }
                body_bytes = Some(Bytes::from(
                    serde_json::to_vec(&Value::Object(input_map)).unwrap_or_default(),
                ));
            } else if let Some(Some(single)) = inputs.first() {
                body_bytes = Some(Bytes::from(serde_json::to_vec(single).unwrap_or_default()));
            } else {
                body_bytes = Some(Bytes::from_static(b"{}"));
            }
        }

        let mut builder = self.client.request(req_method, &target_url);
        for (name, value) in original_headers {
            if is_hop_by_hop(name.as_str())
                || name.as_str().eq_ignore_ascii_case("content-length")
                || name.as_str().eq_ignore_ascii_case("x-forwarded-for")
                || (!self.trusts_proxy() && name.as_str().eq_ignore_ascii_case("x-forwarded-proto"))
            {
                continue;
            }
            if let Ok(req_name) = reqwest::header::HeaderName::from_bytes(name.as_str().as_bytes())
                && let Ok(req_val) = reqwest::header::HeaderValue::from_bytes(value.as_bytes())
            {
                builder = builder.header(req_name, req_val);
            }
        }
        if self.trusts_proxy() {
            builder = builder.header("x-forwarded-for", client_ip);
        }
        if let Some(bytes) = body_bytes {
            builder = builder
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(bytes);
        }

        let upstream_res = builder.send().await.map_err(|err| {
            tracing::error!(error = %err, url = %target_url, "upstream Fastify sub-batch failed");
            TrpcError::new(
                TrpcCode::InternalServerError,
                "Upstream Fastify server unavailable",
            )
        })?;

        let status = StatusCode::from_u16(upstream_res.status().as_u16())
            .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let retry_after = upstream_res
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| HeaderValue::from_bytes(v.as_bytes()).ok());
        let cache_control = upstream_res
            .headers()
            .get(reqwest::header::CACHE_CONTROL)
            .and_then(|v| HeaderValue::from_bytes(v.as_bytes()).ok());
        let mut set_cookies = Vec::new();
        for val in upstream_res.headers().get_all(reqwest::header::SET_COOKIE) {
            if let Ok(hv) = HeaderValue::from_bytes(val.as_bytes()) {
                set_cookies.push(hv);
            }
        }

        let raw = upstream_res.bytes().await.map_err(|err| {
            tracing::error!(error = %err, "failed reading upstream Fastify sub-batch body");
            TrpcError::new(
                TrpcCode::InternalServerError,
                "Failed reading upstream response",
            )
        })?;

        let parsed: Value = serde_json::from_slice(&raw).map_err(|_| {
            TrpcError::new(
                TrpcCode::InternalServerError,
                "Invalid JSON response from upstream Fastify",
            )
        })?;

        let items = if is_batch {
            match parsed {
                Value::Array(arr) => arr,
                // Pre-tRPC hooks (like CSRF/rate-limit) can return a single error object.
                other => vec![other; paths.len()],
            }
        } else {
            vec![parsed]
        };

        Ok(ForwardedSubBatch {
            items,
            set_cookies,
            retry_after,
            cache_control,
            status,
        })
    }
}

fn build_streaming_response(upstream_res: reqwest::Response) -> Response<Body> {
    let status =
        StatusCode::from_u16(upstream_res.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut builder = Response::builder().status(status);
    if let Some(headers_mut) = builder.headers_mut() {
        for (name, value) in upstream_res.headers() {
            let lower = name.as_str().to_ascii_lowercase();
            // Strip hop-by-hop and upstream CORS headers so pv-trpc's CorsLayer
            // remains the single authoritative emitter (duplicate ACAO breaks browsers).
            if is_hop_by_hop(&lower) || lower.starts_with("access-control-") {
                continue;
            }
            if let Ok(hn) = HeaderName::from_bytes(name.as_str().as_bytes())
                && let Ok(hv) = HeaderValue::from_bytes(value.as_bytes())
            {
                headers_mut.append(hn, hv);
            }
        }
    }
    let body_stream = upstream_res
        .bytes_stream()
        .map_err(|err| std::io::Error::other(err.to_string()));
    builder
        .body(Body::from_stream(body_stream))
        .unwrap_or_else(|_| bad_gateway("failed to build proxy response"))
}

fn bad_gateway(msg: &str) -> Response<Body> {
    Response::builder()
        .status(StatusCode::BAD_GATEWAY)
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            serde_json::json!({ "error": "Bad Gateway", "message": msg }).to_string(),
        ))
        .expect("static response builds")
}

fn urlencoding_query(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}
