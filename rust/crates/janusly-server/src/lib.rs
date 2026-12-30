pub mod ai_executors;
pub mod ai_runtime;
pub mod alerts;
pub mod auth;
pub mod background_loops;
pub(crate) mod catalog_calls;
pub mod dag_engine;
pub mod db_tools;
pub mod digest;
pub mod exec_scope;
pub mod extended_tools;
pub mod integration_tools;
pub mod internal_server;
pub mod mcp_client;
mod mcp_stdio;
pub mod metrics;
pub mod migrate;
pub mod objectstore;
pub mod outbound_http;
pub mod panics;
pub mod ratelimit;
pub(crate) mod recovery_item_hook;
pub mod response;
pub mod retention;
pub mod routes;
pub mod run_engine;
pub mod seed;
pub mod semantic_recovery_engine;
pub mod stream_hub;
pub mod supabase;
pub mod telemetry;
pub mod upstream_poller;
pub mod webdist;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{MatchedPath, State};
use axum::http::header::{self, HeaderValue};
use axum::http::{Method, Request, Response, StatusCode};
use axum::middleware::{self, Next};
use axum::routing::get;
use janusly_core::headers::{BrowserHeadersPolicy, X_REQUEST_ID, resolve_request_id};
use janusly_core::secretstore::CredentialMasterKeyRing;
use tokio::sync::watch;

use crate::auth::AuthResolver;
use crate::ratelimit::RateLimiter;
use crate::routes::status_page::StatusPageCache;
use crate::routes::system_ops::QueueHealthCache;
use crate::stream_hub::StreamHub;
use crate::telemetry::RequestLog;
use crate::webdist::WebDist;

pub const DEFAULT_READINESS_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Clone, Debug)]
pub struct RequestId(pub String);

pub type ProbeFuture = Pin<Box<dyn Future<Output = Result<(), String>> + Send>>;
pub type ReadinessProbe = Arc<dyn Fn() -> ProbeFuture + Send + Sync>;

#[derive(Clone)]
pub struct AppState {
    pub headers_policy: BrowserHeadersPolicy,
    pub readiness_probe: Option<ReadinessProbe>,
    pub readiness_timeout: Duration,
    pub auth: Option<AuthResolver>,
    pub master_keys: Option<CredentialMasterKeyRing>,
    pub limiter: Option<RateLimiter>,
    pub status_pages: StatusPageCache,
    pub queue_health: QueueHealthCache,
    pub stream_hub: StreamHub,
    pub shutdown_rx: watch::Receiver<bool>,
    pub web_dist: Option<WebDist>,
}

pub fn build_router(state: AppState) -> Router {
    let middleware_state = state.clone();
    let mount_native = state.auth.is_some();

    let mut router = Router::new()
        .route("/healthz", get(healthz_handler))
        .route("/readyz", get(readyz_handler));

    if mount_native {
        router = routes::mount_native_routes(router);
    }

    router
        .fallback(spa_fallback_handler)
        .with_state(state)
        .layer(middleware::from_fn_with_state(
            middleware_state,
            browser_headers_middleware,
        ))
}

/// The registered route of a request. Probes, assets and unknown paths or
/// methods share one label, so a caller cannot add series.
fn route_pattern(req: &Request<Body>) -> String {
    let known = matches!(
        *req.method(),
        Method::GET | Method::HEAD | Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    );
    match req.extensions().get::<MatchedPath>() {
        Some(path) if known && !matches!(path.as_str(), "/healthz" | "/readyz") => {
            format!("{} {}", req.method(), path.as_str())
        }
        _ => "other".to_owned(),
    }
}

async fn browser_headers_middleware(
    State(state): State<AppState>,
    mut req: Request<Body>,
    next: Next,
) -> Response<Body> {
    let inbound_id = req
        .headers()
        .get(&X_REQUEST_ID)
        .and_then(|v| v.to_str().ok());
    let request_id = resolve_request_id(inbound_id);
    let origin = req
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

    if req.method() == Method::OPTIONS {
        let mut res = Response::builder()
            .status(StatusCode::NO_CONTENT)
            .body(Body::empty())
            .expect("204 preflight response must build");
        state
            .headers_policy
            .apply_to_response(res.headers_mut(), origin.as_deref(), &request_id);
        return res;
    }

    req.extensions_mut().insert(RequestId(request_id.clone()));
    let pattern = route_pattern(&req);
    let request = RequestLog::start(&req, pattern.clone(), request_id.clone());
    let mut res = request.scope(next.run(req)).await;
    let elapsed = request.finish(&res);
    metrics::observe_http_request(&pattern, res.status().as_u16(), elapsed);
    state
        .headers_policy
        .apply_to_response(res.headers_mut(), origin.as_deref(), &request_id);
    res
}

fn operational_status_response(status: StatusCode, ok: bool) -> Response<Body> {
    let body = if ok {
        r#"{"ok":true}"#
    } else {
        r#"{"ok":false}"#
    };
    Response::builder()
        .status(status)
        .header(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        )
        .header(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))
        .body(Body::from(body))
        .expect("operational status response must build")
}

async fn healthz_handler() -> Response<Body> {
    operational_status_response(StatusCode::OK, true)
}

async fn readyz_handler(State(state): State<AppState>) -> Response<Body> {
    let Some(probe) = state.readiness_probe.as_ref() else {
        return operational_status_response(StatusCode::SERVICE_UNAVAILABLE, false);
    };
    match tokio::time::timeout(state.readiness_timeout, probe()).await {
        Ok(Ok(())) => operational_status_response(StatusCode::OK, true),
        Ok(Err(_)) | Err(_) => operational_status_response(StatusCode::SERVICE_UNAVAILABLE, false),
    }
}

pub(crate) async fn spa_fallback_handler(
    State(state): State<AppState>,
    req: Request<Body>,
) -> Response<Body> {
    match state.web_dist.as_ref() {
        Some(dist) => dist.serve(&req),
        None => Response::builder()
            .status(StatusCode::NOT_FOUND)
            .header(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            )
            .body(Body::from(
                r#"{"error":{"code":"not_found","message":"Not found"}}"#,
            ))
            .expect("404 response must build"),
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::sync::Mutex;

    use axum::extract::Path;
    use tower::ServiceExt;

    use super::*;

    #[derive(Clone, Default)]
    struct Lines(Arc<Mutex<Vec<u8>>>);

    impl Write for Lines {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().write(bytes)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn state() -> AppState {
        AppState {
            headers_policy: BrowserHeadersPolicy::load(|_| None),
            readiness_probe: None,
            readiness_timeout: DEFAULT_READINESS_TIMEOUT,
            auth: None,
            master_keys: None,
            limiter: None,
            status_pages: StatusPageCache::new(),
            queue_health: QueueHealthCache::new(),
            stream_hub: StreamHub::new(),
            shutdown_rx: tokio::sync::watch::channel(false).1,
            web_dist: None,
        }
    }

    /// Under the default policy, which keeps failures and slow requests.
    #[tokio::test]
    async fn a_request_without_a_response_is_logged_once_as_aborted() {
        let lines = Lines::default();
        let out = lines.clone();
        let logs = tracing_subscriber::fmt()
            .json()
            .with_writer(move || out.clone());
        let _logs = tracing::subscriber::set_default(logs.finish());

        let act = |Path(action): Path<String>| async move {
            match action.as_str() {
                "panic" => panic!("a handler failed"),
                "hang" => std::future::pending().await,
                "fail" => StatusCode::BAD_GATEWAY,
                _ => StatusCode::OK,
            }
        };
        let app =
            Router::new()
                .route("/act/{action}", get(act))
                .layer(middleware::from_fn_with_state(
                    state(),
                    browser_headers_middleware,
                ));
        for action in ["panic", "hang", "fail", "work"] {
            let request = Request::builder()
                .uri(format!("/act/{action}"))
                .header(&X_REQUEST_ID, action)
                .body(Body::empty())
                .unwrap();
            let mut answer = tokio::spawn(app.clone().oneshot(request));
            let wait = tokio::time::timeout(Duration::from_millis(50), &mut answer);
            if wait.await.is_err() {
                // The server drops the future when the caller leaves.
                answer.abort();
                assert!(answer.await.unwrap_err().is_cancelled());
            }
        }

        let text = String::from_utf8(lines.0.lock().unwrap().clone()).unwrap();
        let logged: Vec<serde_json::Value> = text
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap()["fields"].take())
            .filter(|fields| fields["message"] == "http request")
            .collect();
        let of = |action: &str| -> Vec<&serde_json::Value> {
            let mine = |fields: &&serde_json::Value| fields["request_id"] == action;
            logged.iter().filter(mine).collect()
        };
        for action in ["panic", "hang"] {
            let lines = of(action);
            assert_eq!(lines.len(), 1, "{action}: {text}");
            assert_eq!(lines[0]["outcome"], "aborted");
            assert!(lines[0]["status"].is_null());
            assert_eq!(lines[0]["pattern"], "GET /act/{action}");
        }
        let failed = of("fail");
        assert_eq!(failed.len(), 1, "{text}");
        assert_eq!(failed[0]["status"], 502);
        assert!(failed[0]["outcome"].is_null());
        assert!(of("work").is_empty(), "{text}");
    }
}
