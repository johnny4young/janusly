pub mod auth_context;
pub mod runs;
pub mod workflows;

use axum::body::Body;
use axum::http::{HeaderMap, Method, Response, Uri};
use axum::routing::get;
use axum::Router;

use crate::auth::{check_session_csrf, AuthContext, RouteGate};
use crate::response::{write_unversioned, write_v1_unauthorized, write_versioned, OpResult};
use crate::AppState;

pub fn mount_wave1_routes(router: Router<AppState>) -> Router<AppState> {
    router
        .route("/auth/context", get(auth_context::get_auth_context))
        .route("/v1/workflows", get(workflows::list_workflows_v1))
        .route("/workflows", get(workflows::list_workflows_unversioned))
        .route("/v1/workflows/latest", get(workflows::latest_workflow_v1))
        .route("/workflows/latest", get(workflows::latest_workflow_unversioned))
        .route("/v1/workflows/versions", get(workflows::list_versions_v1))
        .route("/workflows/versions", get(workflows::list_versions_unversioned))
        .route(
            "/v1/workflows/versions/{versionId}",
            get(workflows::get_version_snapshot_v1),
        )
        .route("/v1/runs", get(runs::list_runs_v1))
        .route("/runs", get(runs::list_runs_unversioned))
        .route("/v1/run", get(runs::get_run_v1))
        .route("/run", get(runs::get_run_unversioned))
        .route("/v1/status", get(runs::get_run_v1))
        .route("/status", get(runs::get_run_unversioned))
}

pub async fn authenticate_and_gate(
    state: &AppState,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    request_id: &str,
    gate: RouteGate,
) -> Result<AuthContext, Response<Body>> {
    let is_v1 = uri.path().starts_with("/v1/");
    let Some(resolver) = state.auth.as_ref() else {
        return Err(write_rejection(is_v1, request_id, OpResult::internal_error()));
    };

    let ctx = match resolver.resolve_context(headers).await {
        Ok(Some(ctx)) => ctx,
        Ok(None) => return Err(write_v1_unauthorized(request_id)),
        Err(err) => {
            tracing::error!(error = %err, request_id = %request_id, "auth resolution failed");
            return Err(write_versioned(request_id, OpResult::internal_error()));
        }
    };

    match resolver.check_gate(&ctx, gate).await {
        Ok(None) => {}
        Ok(Some(denied)) => return Err(write_rejection(is_v1, request_id, denied)),
        Err(err) => {
            tracing::error!(error = %err, request_id = %request_id, "authz gate failed");
            return Err(write_rejection(is_v1, request_id, OpResult::internal_error()));
        }
    }

    if let Some(csrf_err) = check_session_csrf(method, headers, ctx.mode, &state.headers_policy) {
        return Err(write_rejection(is_v1, request_id, csrf_err));
    }

    Ok(ctx)
}

fn write_rejection(is_v1: bool, request_id: &str, result: OpResult) -> Response<Body> {
    if is_v1 {
        write_versioned(request_id, result)
    } else {
        write_unversioned(result)
    }
}

pub fn query_pairs(uri: &Uri) -> Vec<(String, String)> {
    uri.query()
        .map(|q| {
            url::form_urlencoded::parse(q.as_bytes())
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect()
        })
        .unwrap_or_default()
}

pub fn query_first<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    pairs
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}
