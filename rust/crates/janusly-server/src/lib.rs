pub mod ai_executors;
pub mod ai_runtime;
pub mod alerts;
pub mod auth;
pub mod background_loops;
pub mod dag_engine;
pub mod extended_tools;
pub mod integration_tools;
pub mod internal_server;
pub mod mcp_client;
pub mod migrate;
pub mod objectstore;
pub mod outbound_http;
pub mod proxy;
pub mod ratelimit;
pub mod response;
pub mod routes;
pub mod run_engine;
pub mod semantic_recovery_engine;
pub mod stream_hub;
pub mod supabase;
pub mod webdist;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::header::{self, HeaderValue};
use axum::http::{Method, Request, Response, StatusCode};
use axum::middleware::{self, Next};
use axum::routing::get;
use axum::Router;
use janusly_core::headers::{resolve_request_id, BrowserHeadersPolicy, X_REQUEST_ID};
use janusly_core::secretstore::CredentialMasterKeyRing;
use tokio::sync::watch;

use crate::auth::AuthResolver;
use crate::proxy::ReverseProxy;
use crate::ratelimit::RateLimiter;
use crate::routes::status_page::StatusPageCache;
use crate::routes::system_ops::QueueHealthCache;
use crate::stream_hub::StreamHub;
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
    pub proxy: Option<ReverseProxy>,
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
        .fallback(proxy_fallback_handler)
        .with_state(state)
        .layer(middleware::from_fn_with_state(
            middleware_state,
            browser_headers_middleware,
        ))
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
    let mut res = next.run(req).await;
    state
        .headers_policy
        .apply_to_response(res.headers_mut(), origin.as_deref(), &request_id);
    res
}

fn operational_status_response(status: StatusCode, ok: bool) -> Response<Body> {
    let body = if ok { r#"{"ok":true}"# } else { r#"{"ok":false}"# };
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, HeaderValue::from_static("application/json"))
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

pub(crate) async fn proxy_fallback_handler(
    State(state): State<AppState>,
    req: Request<Body>,
) -> Response<Body> {
    let request_id = req
        .extensions()
        .get::<RequestId>()
        .map(|id| id.0.clone())
        .unwrap_or_else(|| resolve_request_id(None));

    match state.proxy.as_ref() {
        Some(proxy) => proxy.forward(req, &request_id).await,
        None => match state.web_dist.as_ref() {
            Some(dist) => dist.serve(&req),
            None => Response::builder()
                .status(StatusCode::NOT_FOUND)
                .header(header::CONTENT_TYPE, HeaderValue::from_static("application/json"))
                .body(Body::from(
                    r#"{"error":{"code":"not_found","message":"Not found"}}"#,
                ))
                .expect("404 response must build"),
        },
    }
}
