use axum::body::Body;
use axum::extract::{Extension, State};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use janusly_core::rbac::Role;
use janusly_core::wire::{format_millis_utc, raw_or_null};
use janusly_db::dlq::{self as db_dlq, DeadLetterSummaryRow};
use serde::Serialize;
use serde_json::value::RawValue;

use crate::auth::{AuthContext, RouteGate};
use crate::response::{OpResult, write_unversioned, write_versioned};
use crate::routes::{authenticate_and_gate, query_first, query_pairs};
use crate::{AppState, RequestId};

const DLQ_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("dlq.read"),
};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RecoveryOverlayView {
    id: String,
    owner: Option<String>,
    severity: String,
    status: String,
    sla_target_at: Option<String>,
    resolution_reason: Option<String>,
    comments: Box<RawValue>,
    workflow_id: Option<String>,
    metadata_workflow_id: Option<String>,
    occurrence_count: i32,
    last_occurred_at: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DeadLetterSummaryView {
    id: String,
    org_id: String,
    run_id: String,
    node_id: String,
    attempt: i32,
    error_json: Box<RawValue>,
    status: String,
    replayed_at: Option<String>,
    created_at: Option<String>,
    node_type: Option<String>,
    workflow_name: Option<String>,
    recovery: Option<RecoveryOverlayView>,
}

#[derive(Serialize)]
struct DlqCountsView {
    open: i64,
    replayed: i64,
    resolved: i64,
    total: i64,
}

pub async fn list_dlq_v1(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, DLQ_READ_GATE)
        .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_versioned(&req_id, list_dlq_core(&state, &uri, &ctx).await)
}

pub async fn get_dlq_unversioned(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, DLQ_READ_GATE)
        .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    let pairs = query_pairs(&uri);
    if let Some(id) = query_first(&pairs, "id")
        && !id.is_empty()
    {
        return write_unversioned(
            crate::routes::productsurface::dlq_entry_detail_core(resolver.pool(), &ctx.org_id, id)
                .await,
        );
    }
    write_unversioned(
        crate::routes::recovery::dlq_list_items_core(resolver.pool(), &ctx, &uri).await,
    )
}

pub async fn dlq_counts_unversioned(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, DLQ_READ_GATE)
        .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(dlq_counts_core(&state, &ctx).await)
}

async fn list_dlq_core(state: &AppState, uri: &Uri, ctx: &AuthContext) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let pairs = query_pairs(uri);

    let mut limit: i32 = 50;
    if let Some(raw) = query_first(&pairs, "limit")
        && let Ok(n) = raw.parse::<i32>()
        && (1..=200).contains(&n)
    {
        limit = n;
    }

    let status = query_first(&pairs, "status").unwrap_or("");
    if !status.is_empty() && !matches!(status, "open" | "replayed" | "resolved") {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "dlq_invalid_status",
            "Invalid DLQ status",
            None,
        );
    }

    let filter_status = (!status.is_empty()).then_some(status);
    let filter_node = query_first(&pairs, "nodeId").filter(|s| !s.is_empty());
    let filter_workflow = query_first(&pairs, "workflowId").filter(|s| !s.is_empty());

    let rows = match db_dlq::list_dead_letter_summaries(
        resolver.pool(),
        &ctx.org_id,
        filter_status,
        filter_node,
        filter_workflow,
        limit,
    )
    .await
    {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    };

    let items: Vec<DeadLetterSummaryView> = rows.into_iter().map(dead_letter_view).collect();
    OpResult::ok(&items)
}

async fn dlq_counts_core(state: &AppState, ctx: &AuthContext) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let rows = match db_dlq::count_dead_letters_by_status(resolver.pool(), &ctx.org_id).await {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    };

    let mut counts = DlqCountsView {
        open: 0,
        replayed: 0,
        resolved: 0,
        total: 0,
    };
    for row in rows {
        counts.total += row.count;
        match row.status.as_str() {
            "open" => counts.open = row.count,
            "replayed" => counts.replayed = row.count,
            "resolved" => counts.resolved = row.count,
            _ => {}
        }
    }
    OpResult::ok(&counts)
}

fn dead_letter_view(row: DeadLetterSummaryRow) -> DeadLetterSummaryView {
    let recovery = row.recovery_id.map(|id| RecoveryOverlayView {
        id,
        owner: row.recovery_owner,
        severity: row.recovery_severity,
        status: row.recovery_status,
        sla_target_at: row.recovery_sla_target_at.map(format_millis_utc),
        resolution_reason: row.recovery_resolution_reason,
        comments: raw_or_null(row.recovery_comments.map(|j| j.0)),
        workflow_id: row.recovery_workflow_id,
        metadata_workflow_id: row.recovery_metadata_workflow_id,
        occurrence_count: row.recovery_occurrence_count,
        last_occurred_at: row.recovery_last_occurred_at.map(format_millis_utc),
    });

    let node_type = row.node_type.filter(|s| !s.is_empty());
    let workflow_name = (!row.workflow_name.is_empty()).then_some(row.workflow_name);

    DeadLetterSummaryView {
        id: row.id,
        org_id: row.org_id,
        run_id: row.run_id,
        node_id: row.node_id,
        attempt: row.attempt,
        error_json: raw_or_null(Some(row.error_json.0)),
        status: row.status,
        replayed_at: row.replayed_at.map(format_millis_utc),
        created_at: row.created_at.map(format_millis_utc),
        node_type,
        workflow_name,
        recovery,
    }
}
