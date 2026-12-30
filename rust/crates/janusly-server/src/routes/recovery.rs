use std::collections::{HashMap, HashSet};

use axum::body::{Body, to_bytes};
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use chrono::{Duration, Utc};
use janusly_core::causal::{DecisionCandidate, replay_decision};
use janusly_core::orgconfig::{get_definition, json_number, resolve_model_price, resolve_one};
use janusly_core::rbac::Role;
use janusly_core::recovery::{
    self, RECOVERY_ITEM_COMMENT_BODY_MAX, RECOVERY_QUEUE_PAGE_DEFAULT, RECOVERY_QUEUE_PAGE_MAX,
};
use janusly_core::signature::{self, FailureSample, SignatureContext};
use janusly_core::wire::{
    escape_like_pattern, format_millis_utc, format_rfc3339_nano, format_rfc3339_nano_local,
    parse_text_search_query, raw_or_null,
};
use janusly_db::credentials::{NewAuditLog, insert_audit_log_row};
use janusly_db::org_admin as db_org;
use janusly_db::recovery::{
    self as db_rec, QueueCursorParams, RecoveryCaseRow, RecoveryDashboardSignalsRow,
    RecoveryItemHandoffRow, RecoveryItemRow, RecoveryQueueDbRow, RecoveryQueueFilter,
    ResolvedRecoveryFailureRow, TimeToFirstActionRow, VerifiedRecoveryStatsRow,
};
use janusly_db::runs as db_runs;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::{AuthContext, RouteGate};
use crate::response::{OpResult, write_unversioned, write_versioned};
use crate::routes::{authenticate_and_gate, query_first, query_pairs};
use crate::{AppState, RequestId};

const MAX_BODY_BYTES: usize = 1 << 20;

const DLQ_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("dlq.read"),
};
const RECOVERY_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("recovery.read"),
};
const RECOVERY_WRITE_GATE: RouteGate = RouteGate {
    role: Some(Role::Editor),
    permission: Some("recovery.write"),
};
const RUNS_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("runs.read"),
};

/* ----------------------------- DLQ queue ----------------------------- */

pub(crate) fn queue_row_view(org_id: &str, row: &RecoveryQueueDbRow) -> Value {
    let recovery = row.ri_id.as_ref().map(|ri_id| {
        json!({
            "id": ri_id,
            "owner": row.ri_owner,
            "severity": row.ri_severity.as_deref().unwrap_or(""),
            "status": row.ri_status.as_deref().unwrap_or(""),
            "slaTargetAt": row.ri_sla_target_at.map(format_rfc3339_nano),
            "resolutionReason": row.ri_resolution_reason,
            "comments": raw_or_null(row.ri_comments.as_ref().map(|j| j.0.clone())),
            "workflowId": row.ri_workflow_id,
            "metadataWorkflowId": row.metadata_workflow_id,
            "occurrenceCount": row.ri_occurrence_count.unwrap_or(0),
            "lastOccurredAt": row.ri_last_occurred_at.map(format_rfc3339_nano),
        })
    });
    json!({
        "id": row.id,
        "orgId": org_id,
        "runId": row.run_id,
        "nodeId": row.node_id,
        "attempt": row.attempt,
        "errorJson": raw_or_null(row.error_json.as_ref().map(|j| j.0.clone())),
        "status": row.status,
        "replayedAt": row.replayed_at.map(format_rfc3339_nano),
        "createdAt": row.created_at.map(format_rfc3339_nano),
        "nodeType": row.node_type,
        "workflowName": row.workflow_name,
        "recovery": recovery,
    })
}

pub(crate) async fn dlq_list_items_core(pool: &PgPool, ctx: &AuthContext, uri: &Uri) -> OpResult {
    let pairs = query_pairs(uri);
    let status = query_first(&pairs, "status").unwrap_or("");
    if !status.is_empty() && !recovery::is_valid_dlq_status(status) {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "dlq_invalid_status",
            "Invalid DLQ status",
            None,
        );
    }
    let severity = query_first(&pairs, "severity").unwrap_or("");
    if !severity.is_empty() && !recovery::is_valid_severity(severity) {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "dlq_invalid_severity",
            "Invalid severity",
            None,
        );
    }
    let raw_sort = query_first(&pairs, "sort").unwrap_or("");
    if !raw_sort.is_empty() && !recovery::is_valid_queue_sort(raw_sort) {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "dlq_invalid_sort",
            "Invalid sort",
            None,
        );
    }
    let sort = if raw_sort.is_empty() {
        "newest"
    } else {
        raw_sort
    };
    let owner_owned = query_first(&pairs, "owner")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            if s == "me" {
                ctx.user_id.clone()
            } else {
                s.to_owned()
            }
        });
    let search_owned =
        match parse_text_search_query(query_first(&pairs, "search").unwrap_or(""), "search") {
            Ok(s) => s,
            Err(err) => {
                return OpResult::error(
                    StatusCode::BAD_REQUEST,
                    err.code,
                    err.message,
                    Some(err.params),
                );
            }
        };
    let search_like =
        (!search_owned.is_empty()).then(|| format!("%{}%", escape_like_pattern(&search_owned)));
    let mut limit: i64 = 100;
    if let Some(raw_limit) = query_first(&pairs, "limit")
        && let Ok(parsed) = raw_limit.parse::<i64>()
        && parsed > 0
    {
        limit = parsed.min(200);
    }
    let filter = RecoveryQueueFilter {
        status: (!status.is_empty()).then_some(status),
        severity: (!severity.is_empty()).then_some(severity),
        owner: owner_owned.as_deref(),
        search_like_pattern: search_like.as_deref(),
        day_range: None,
        sort,
        cursor: None,
        limit,
    };
    let rows = match db_rec::list_recovery_queue(pool, &ctx.org_id, &filter).await {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    };
    let items: Vec<Value> = rows
        .iter()
        .map(|row| queue_row_view(&ctx.org_id, row))
        .collect();
    OpResult::ok(&items)
}

pub async fn get_dlq_queue(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &request_id.0,
        DLQ_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    let pairs = query_pairs(&uri);
    let status = query_first(&pairs, "status").unwrap_or("");
    if !status.is_empty() && !recovery::is_valid_dlq_status(status) {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "dlq_invalid_status",
            "Invalid DLQ status",
            None,
        ));
    }
    let severity = query_first(&pairs, "severity").unwrap_or("");
    if !severity.is_empty() && !recovery::is_valid_severity(severity) {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "dlq_invalid_severity",
            "Invalid severity",
            None,
        ));
    }
    let raw_sort = query_first(&pairs, "sort").unwrap_or("");
    if !raw_sort.is_empty() && !recovery::is_valid_queue_sort(raw_sort) {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "dlq_invalid_sort",
            "Invalid sort",
            None,
        ));
    }
    let sort = if raw_sort.is_empty() {
        "newest"
    } else {
        raw_sort
    };

    let owner_owned = query_first(&pairs, "owner")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            if s == "me" {
                ctx.user_id.clone()
            } else {
                s.to_owned()
            }
        });

    let search_owned =
        match parse_text_search_query(query_first(&pairs, "search").unwrap_or(""), "search") {
            Ok(s) => s,
            Err(err) => {
                return write_unversioned(OpResult::error(
                    StatusCode::BAD_REQUEST,
                    err.code,
                    err.message,
                    Some(err.params),
                ));
            }
        };

    let day_range = query_first(&pairs, "day")
        .filter(|s| !s.is_empty())
        .and_then(recovery::parse_day_range);
    let search_like =
        (!search_owned.is_empty()).then(|| format!("%{}%", escape_like_pattern(&search_owned)));
    let mut page_size = RECOVERY_QUEUE_PAGE_DEFAULT;
    if let Some(raw_limit) = query_first(&pairs, "limit")
        && let Ok(parsed) = raw_limit.parse::<i64>()
        && parsed > 0
    {
        page_size = parsed.min(RECOVERY_QUEUE_PAGE_MAX);
    }

    let cursor =
        query_first(&pairs, "cursor").and_then(|raw| recovery::decode_queue_cursor(raw, sort));
    let cursor_params = cursor.as_ref().map(|c| {
        let sla_key = if sort == "sla" {
            c.key
                .as_deref()
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.with_timezone(&Utc))
        } else {
            None
        };
        QueueCursorParams {
            created_at: c.created_at,
            id: &c.id,
            severity_key: if sort == "severity" {
                c.key.as_deref()
            } else {
                None
            },
            sla_key,
        }
    });

    let filter = RecoveryQueueFilter {
        status: (!status.is_empty()).then_some(status),
        owner: owner_owned.as_deref(),
        severity: (!severity.is_empty()).then_some(severity),
        search_like_pattern: search_like.as_deref(),
        day_range,
        sort,
        cursor: cursor_params,
        limit: page_size + 1,
    };

    let Ok(mut rows) = db_rec::list_recovery_queue(pool, &ctx.org_id, &filter).await else {
        return write_unversioned(OpResult::internal_error());
    };

    let has_more = (rows.len() as i64) > page_size;
    if has_more {
        rows.truncate(page_size as usize);
    }
    let next_cursor: Option<String> = if has_more {
        rows.last().map(|last| {
            let created_at = last
                .created_at
                .unwrap_or_else(|| chrono::DateTime::from_timestamp(0, 0).unwrap());
            recovery::encode_queue_cursor(
                sort,
                created_at,
                &last.id,
                last.ri_severity.as_deref(),
                last.ri_sla_target_at,
            )
        })
    } else {
        None
    };

    let items: Vec<Value> = rows
        .iter()
        .map(|r| queue_row_view(&ctx.org_id, r))
        .collect();
    write_unversioned(OpResult::ok(&json!({
        "items": items,
        "nextCursor": next_cursor,
        "hasMore": has_more,
    })))
}

/* ----------------------------- recovery items ----------------------------- */

pub(crate) fn recovery_item_view(row: &RecoveryItemRow) -> Value {
    json!({
        "id": row.id,
        "orgId": row.org_id,
        "deadLetterId": row.dead_letter_id,
        "workflowId": row.workflow_id,
        "owner": row.owner,
        "severity": row.severity,
        "status": row.status,
        "slaTargetAt": format_rfc3339_nano_local(row.sla_target_at),
        "resolutionReason": row.resolution_reason,
        "resolvedBy": row.resolved_by,
        "resolvedAt": row.resolved_at.map(format_millis_utc),
        "comments": raw_or_null(Some(row.comments.0.clone())),
        "errorSignature": row.error_signature,
        "occurrenceCount": row.occurrence_count,
        "firstActionAt": row.first_action_at.map(format_millis_utc),
        "createdAt": format_rfc3339_nano_local(row.created_at),
    })
}

fn recovery_item_handoff_view(row: &RecoveryItemHandoffRow) -> Value {
    json!({
        "id": row.id,
        "orgId": row.org_id,
        "recoveryItemId": row.recovery_item_id,
        "destination": row.destination,
        "credentialName": row.credential_name,
        "externalId": row.external_id,
        "externalUrl": row.external_url,
        "idempotencyKey": row.idempotency_key,
        "lastOutcome": row.last_outcome,
        "lastStatusCode": row.last_status_code,
        "lastError": row.last_error,
        "lastLatencyMs": row.last_latency_ms,
        "dispatchCount": row.dispatch_count,
        "firstDispatchedAt": format_rfc3339_nano_local(row.first_dispatched_at),
        "lastDispatchedAt": format_rfc3339_nano_local(row.last_dispatched_at),
        "createdBy": row.created_by,
    })
}

pub async fn list_recovery_items(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &request_id.0,
        RECOVERY_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    let Ok(rows) = db_rec::list_recovery_items(pool, &ctx.org_id).await else {
        return write_unversioned(OpResult::internal_error());
    };
    let items: Vec<Value> = rows.iter().map(recovery_item_view).collect();
    write_unversioned(OpResult::ok(&json!({ "items": items })))
}

pub async fn get_recovery_item(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &request_id.0,
        RECOVERY_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    let item = match db_rec::get_recovery_item_by_id(pool, &ctx.org_id, &id).await {
        Ok(Some(r)) => r,
        Ok(None) => {
            return write_unversioned(OpResult::error(
                StatusCode::NOT_FOUND,
                "recovery_item_not_found",
                "Recovery item not found",
                None,
            ));
        }
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };
    let Ok(handoff_rows) = db_rec::list_recovery_item_handoffs(pool, &ctx.org_id, &id).await else {
        return write_unversioned(OpResult::internal_error());
    };
    let handoffs: Vec<Value> = handoff_rows
        .iter()
        .map(recovery_item_handoff_view)
        .collect();
    write_unversioned(OpResult::ok(&json!({
        "item": recovery_item_view(&item),
        "handoffs": handoffs,
    })))
}

pub async fn get_recovery_item_children(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &request_id.0,
        RECOVERY_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    match db_rec::get_recovery_item_by_id(pool, &ctx.org_id, &id).await {
        Ok(Some(_)) => {}
        Ok(None) => {
            return write_unversioned(OpResult::error(
                StatusCode::NOT_FOUND,
                "recovery_item_not_found",
                "Recovery item not found",
                None,
            ));
        }
        Err(_) => return write_unversioned(OpResult::internal_error()),
    }
    let Ok(rows) = db_rec::list_recovery_item_children(pool, &ctx.org_id, &id).await else {
        return write_unversioned(OpResult::internal_error());
    };
    let children: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "id": r.id,
                "deadLetterId": r.dead_letter_id,
                "occurredAt": format_millis_utc(r.occurred_at),
            })
        })
        .collect();
    let total = children.len();
    write_unversioned(OpResult::ok(&json!({
        "children": children,
        "total": total,
    })))
}

pub async fn post_recovery_item_action(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path((id, action)): Path<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &request_id.0,
        RECOVERY_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    if action == "handoff" {
        return write_unversioned(recovery_item_handoff_core(pool, &ctx, &id, body).await);
    }
    write_unversioned(recovery_item_action_core(pool, &ctx, &id, &action, body).await)
}

async fn recovery_item_handoff_core(
    pool: &PgPool,
    ctx: &AuthContext,
    id: &str,
    body: Body,
) -> OpResult {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct HandoffBody {
        #[serde(default)]
        destination: Option<String>,
        #[serde(default)]
        credential_name: Option<String>,
        #[serde(default)]
        idempotency_key: Option<String>,
    }
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "recovery_item_invalid_body",
            "destination must be one of slack, linear, github, webhook",
            None,
        );
    };
    let Ok(parsed) = serde_json::from_slice::<HandoffBody>(&bytes) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "recovery_item_invalid_body",
            "destination must be one of slack, linear, github, webhook",
            None,
        );
    };
    let destination = parsed.destination.unwrap_or_default();
    if !recovery::is_valid_handoff_destination(&destination) {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "recovery_item_invalid_body",
            "destination must be one of slack, linear, github, webhook",
            None,
        );
    }
    match db_rec::get_recovery_item_by_id(pool, &ctx.org_id, id).await {
        Ok(Some(_)) => {}
        Ok(None) => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "recovery_item_not_found",
                "Recovery item not found",
                None,
            );
        }
        Err(_) => return OpResult::internal_error(),
    }

    let credential_name = parsed.credential_name.unwrap_or_default();
    let idempotency_key = parsed
        .idempotency_key
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("{id}:{destination}"));
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let handoff_id = Uuid::new_v4().to_string();
    let Ok(row) = db_rec::upsert_recovery_item_handoff(
        pool,
        &handoff_id,
        &ctx.org_id,
        id,
        &destination,
        &credential_name,
        &idempotency_key,
        "delivery_failed",
        Some("dispatcher_unavailable"),
        actor_id,
    )
    .await
    else {
        return OpResult::internal_error();
    };

    let audit_action = if destination == "webhook" {
        "recovery.handoff.slack".to_owned()
    } else {
        format!("recovery.handoff.{destination}")
    };
    let audit_id = Uuid::new_v4().to_string();
    let meta = json!({ "destination": destination, "outcome": row.last_outcome });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: &audit_action,
            target_type: Some("recovery-item"),
            target_id: Some(id),
            metadata: &meta,
        },
    )
    .await;

    OpResult::ok(&json!({
        "handoff": {
            "destination": row.destination,
            "outcome": row.last_outcome,
            "error": row.last_error,
            "dispatchCount": row.dispatch_count,
        }
    }))
}

async fn recovery_item_action_core(
    pool: &PgPool,
    ctx: &AuthContext,
    id: &str,
    action: &str,
    body: Body,
) -> OpResult {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct ActionBody {
        #[serde(default)]
        owner: Option<String>,
        #[serde(default)]
        severity: Option<String>,
        #[serde(default)]
        resolution_reason: Option<String>,
        #[serde(default)]
        comment: Option<String>,
    }
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "recovery_item_invalid_body",
            "Invalid request body",
            None,
        );
    };
    let parsed: ActionBody = if bytes.is_empty() {
        ActionBody {
            owner: None,
            severity: None,
            resolution_reason: None,
            comment: None,
        }
    } else {
        match serde_json::from_slice(&bytes) {
            Ok(p) => p,
            Err(_) => {
                return OpResult::error(
                    StatusCode::BAD_REQUEST,
                    "recovery_item_invalid_body",
                    "Invalid request body",
                    None,
                );
            }
        }
    };

    let item = match db_rec::get_recovery_item_by_id(pool, &ctx.org_id, id).await {
        Ok(Some(r)) => r,
        Ok(None) => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "recovery_item_not_found",
                "Recovery item not found",
                None,
            );
        }
        Err(_) => return OpResult::internal_error(),
    };

    let owner_in = parsed.owner.unwrap_or_default();
    let severity_in = parsed.severity.unwrap_or_default();
    let resolution_in = parsed.resolution_reason.unwrap_or_default();
    let comment_in = parsed.comment.unwrap_or_default();

    let mut new_owner: Option<&str> = None;
    let mut new_severity: Option<&str> = None;
    let mut resolution: Option<&str> = None;
    let current_status_slice = [item.status.as_str()];
    let (from_statuses, to_status, audit_action): (&[&str], &str, &str) = match action {
        "assign" => {
            if owner_in.is_empty() {
                return OpResult::error(
                    StatusCode::BAD_REQUEST,
                    "recovery_item_invalid_body",
                    "owner is required",
                    None,
                );
            }
            new_owner = Some(&owner_in);
            (
                &current_status_slice,
                item.status.as_str(),
                "recovery.item.assigned",
            )
        }
        "escalate" => {
            new_severity = Some(recovery::escalate_severity(&item.severity));
            (
                &current_status_slice,
                item.status.as_str(),
                "recovery.item.escalated",
            )
        }
        "acknowledge" | "in_progress" | "waiting_external" | "resolve" | "reopen" => {
            let Some((pre, target)) = recovery::allowed_pre_states(action) else {
                return OpResult::error(
                    StatusCode::NOT_FOUND,
                    "recovery_item_not_found",
                    "Unknown action",
                    None,
                );
            };
            let audit_name = match action {
                "acknowledge" => {
                    if !owner_in.is_empty() {
                        new_owner = Some(&owner_in);
                    }
                    if !severity_in.is_empty() {
                        if !recovery::is_valid_severity(&severity_in) {
                            return OpResult::error(
                                StatusCode::BAD_REQUEST,
                                "recovery_item_invalid_body",
                                "invalid severity",
                                None,
                            );
                        }
                        new_severity = Some(&severity_in);
                    }
                    "recovery.item.acknowledged"
                }
                "in_progress" => "recovery.item.in_progress",
                "waiting_external" => "recovery.item.waiting_external",
                "resolve" => {
                    if !recovery::is_operator_resolution_reason(&resolution_in) {
                        return OpResult::error(
                            StatusCode::BAD_REQUEST,
                            "recovery_item_invalid_body",
                            "resolutionReason must be one of the operator-closed set",
                            None,
                        );
                    }
                    resolution = Some(&resolution_in);
                    "recovery.item.resolved"
                }
                _ => "recovery.item.reopened",
            };
            (pre, target, audit_name)
        }
        _ => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "recovery_item_not_found",
                "Unknown action",
                None,
            );
        }
    };

    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let moved = match db_rec::transition_recovery_item(
        pool,
        &ctx.org_id,
        id,
        to_status,
        new_owner,
        new_severity,
        resolution,
        actor_id,
        from_statuses,
    )
    .await
    {
        Ok(n) => n,
        Err(_) => return OpResult::internal_error(),
    };
    if moved == 0 {
        let mut params = Map::new();
        params.insert("status".to_owned(), Value::String(item.status));
        return OpResult::error(
            StatusCode::CONFLICT,
            "recovery_item_conflict",
            "Recovery item changed state — refresh and retry",
            Some(params),
        );
    }

    if !comment_in.is_empty() {
        // Match Go's byte-slice truncation cap on valid UTF-8 boundary.
        let bounded = if comment_in.len() > RECOVERY_ITEM_COMMENT_BODY_MAX {
            let mut end = RECOVERY_ITEM_COMMENT_BODY_MAX;
            while !comment_in.is_char_boundary(end) {
                end -= 1;
            }
            &comment_in[..end]
        } else {
            &comment_in
        };
        let comment_arr = json!([{
            "id": Uuid::new_v4().to_string(),
            "authorUserId": ctx.user_id,
            "body": bounded,
            "createdAt": format_millis_utc(Utc::now()),
        }]);
        let _ = db_rec::append_recovery_item_comment(pool, &ctx.org_id, id, &comment_arr).await;
    }

    let audit_id = Uuid::new_v4().to_string();
    let meta = json!({ "from": item.status, "to": to_status });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: audit_action,
            target_type: Some("recovery-item"),
            target_id: Some(id),
            metadata: &meta,
        },
    )
    .await;

    let Ok(Some(updated)) = db_rec::get_recovery_item_by_id(pool, &ctx.org_id, id).await else {
        return OpResult::internal_error();
    };
    OpResult::ok(&json!({ "item": recovery_item_view(&updated) }))
}

/* ----------------------------- recovery reads ---------------------------- */

fn recovery_case_view(row: &RecoveryCaseRow) -> Value {
    json!({
        "id": row.id,
        "orgId": row.org_id,
        "runId": row.run_id,
        "workflowId": row.workflow_id,
        "workflowVersionId": row.workflow_version_id,
        "source": row.source,
        "detectorId": row.detector_id,
        "sourceNodeId": row.source_node_id,
        "detectorKind": row.detector_kind,
        "action": row.action,
        "message": row.message,
        "detailsJson": raw_or_null(row.details_json.as_ref().map(|j| j.0.clone())),
        "state": row.state,
        "revision": row.revision,
        "createdBy": row.created_by,
        "createdAt": format_rfc3339_nano_local(row.created_at),
        "updatedAt": format_rfc3339_nano_local(row.updated_at),
        "resolvedAt": row.resolved_at.map(format_rfc3339_nano_local),
    })
}

async fn recovery_cases_core(pool: &PgPool, ctx: &AuthContext, uri: &Uri) -> OpResult {
    let pairs = query_pairs(uri);
    let mut limit = 100_i32;
    if let Some(raw) = query_first(&pairs, "limit")
        && let Ok(parsed) = raw.parse::<i32>()
    {
        limit = parsed.clamp(1, 200);
    }
    let run_id = query_first(&pairs, "runId").filter(|s| !s.is_empty());
    let open_only = query_first(&pairs, "openOnly") != Some("false");
    let Ok(rows) = db_rec::list_recovery_cases(pool, &ctx.org_id, run_id, open_only, limit).await
    else {
        return OpResult::internal_error();
    };
    let cases: Vec<Value> = rows.iter().map(recovery_case_view).collect();
    OpResult::ok(&json!({ "cases": cases }))
}

async fn recovery_ledger_core(pool: &PgPool, ctx: &AuthContext) -> OpResult {
    let mut total_recovered = 0_i32;
    let mut downtime_ended_ms = 0_i64;
    let mut since_iso: Option<String> = None;
    if let Ok(Some(row)) = db_rec::get_recovery_impact_rollup(pool, &ctx.org_id).await {
        total_recovered = row.total_recovered.max(0);
        downtime_ended_ms = row.downtime_ended_ms.max(0);
        since_iso = row.first_recovered_at.map(format_rfc3339_nano);
    }
    OpResult::ok(&json!({
        "totalRecovered": total_recovered,
        "downtimeEndedMs": downtime_ended_ms,
        "sinceIso": since_iso,
    }))
}

async fn recovery_my_wins_core(pool: &PgPool, ctx: &AuthContext, uri: &Uri) -> OpResult {
    let pairs = query_pairs(uri);
    let mut window_days = 30_i64;
    if let Some(raw) = query_first(&pairs, "days")
        && let Ok(parsed) = raw.parse::<i64>()
    {
        window_days = parsed.clamp(1, 90);
    }
    let since = Utc::now() - Duration::days(window_days);
    let Ok(recovered) =
        db_rec::count_operator_recoveries(pool, &ctx.org_id, &ctx.user_id, since).await
    else {
        return OpResult::internal_error();
    };
    OpResult::ok(&json!({
        "recovered": recovered,
        "windowDays": window_days,
    }))
}

pub async fn list_recovery_cases_unversioned(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &request_id.0,
        RECOVERY_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    write_unversioned(recovery_cases_core(pool, &ctx, &uri).await)
}

pub async fn list_recovery_cases_v1(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &request_id.0,
        RECOVERY_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_versioned(&request_id.0, OpResult::internal_error());
    };
    write_versioned(&request_id.0, recovery_cases_core(pool, &ctx, &uri).await)
}

pub async fn get_recovery_ledger_unversioned(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &request_id.0,
        RECOVERY_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    write_unversioned(recovery_ledger_core(pool, &ctx).await)
}

pub async fn get_recovery_ledger_v1(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &request_id.0,
        RECOVERY_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_versioned(&request_id.0, OpResult::internal_error());
    };
    write_versioned(&request_id.0, recovery_ledger_core(pool, &ctx).await)
}

pub async fn get_recovery_my_wins_unversioned(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &request_id.0,
        RECOVERY_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    write_unversioned(recovery_my_wins_core(pool, &ctx, &uri).await)
}

pub async fn get_recovery_my_wins_v1(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &request_id.0,
        RECOVERY_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_versioned(&request_id.0, OpResult::internal_error());
    };
    write_versioned(&request_id.0, recovery_my_wins_core(pool, &ctx, &uri).await)
}

/* ---------------------------- recovery metrics ---------------------------- */

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LongContextWire {
    threshold_tokens: i64,
    input_usd_per1_m: Value,
    output_usd_per1_m: Value,
    long_input_usd_per1_m: Value,
    long_output_usd_per1_m: Value,
}

fn effective_long_context(model: &str) -> Option<LongContextWire> {
    let lookup_env = |name: &str| std::env::var(name).ok();
    let price = resolve_model_price(model, &lookup_env)?;
    let tier = price.long_context?;
    Some(LongContextWire {
        threshold_tokens: tier.threshold_tokens,
        input_usd_per1_m: json_number(price.input_usd_per_1m),
        output_usd_per1_m: json_number(price.output_usd_per_1m),
        long_input_usd_per1_m: json_number(tier.input_usd_per_1m),
        long_output_usd_per1_m: json_number(tier.output_usd_per_1m),
    })
}

fn display_provider(provider: &str) -> &str {
    match provider {
        "anthropic" => "Anthropic",
        "openai" => "OpenAI",
        "ollama" => "Ollama",
        "google" => "Google",
        "mistral" => "Mistral",
        other => other,
    }
}

fn format_duration_ms(value: f64) -> String {
    if value.is_nan() || value.is_infinite() || value < 0.0 {
        return "—".to_owned();
    }
    if value < 1000.0 {
        return format!("{:.0}ms", value.round());
    }
    if value < 60_000.0 {
        return format!("{:.1}s", value / 1000.0);
    }
    let minutes = (value / 60_000.0).floor() as i64;
    let seconds = ((value % 60_000.0) / 1000.0).floor() as i64;
    if minutes < 60 {
        if seconds > 0 {
            return format!("{minutes}m {seconds}s");
        }
        return format!("{minutes}m");
    }
    let hours = minutes / 60;
    let remaining = minutes % 60;
    if remaining > 0 {
        format!("{hours}h {remaining}m")
    } else {
        format!("{hours}h")
    }
}

fn recovery_metric(
    value: Value,
    display: impl Into<String>,
    severity: &str,
    rationale: impl Into<String>,
    code: &str,
    meta: Option<Value>,
) -> Map<String, Value> {
    let mut map = Map::new();
    map.insert("value".to_owned(), value);
    map.insert("display".to_owned(), Value::String(display.into()));
    map.insert("severity".to_owned(), Value::String(severity.to_owned()));
    map.insert("rationale".to_owned(), Value::String(rationale.into()));
    map.insert("rationaleCode".to_owned(), Value::String(code.to_owned()));
    if let Some(m) = meta {
        map.insert("rationaleMeta".to_owned(), m);
    }
    map
}

/// Percentage of finished runs that succeeded; a cancelled run counts as finished.
pub(crate) fn success_rate(succeeded: i64, failed: i64, cancelled: i64) -> Option<f64> {
    let terminal = succeeded + failed + cancelled;
    (terminal > 0).then_some(succeeded as f64 / terminal as f64 * 100.0)
}

fn success_rate_projection(row: &RecoveryDashboardSignalsRow) -> Value {
    let terminal = row.succeeded + row.failed + row.cancelled;
    let rate = success_rate(
        row.succeeded.into(),
        row.failed.into(),
        row.cancelled.into(),
    );
    let Some(rate) = rate else {
        return Value::Object(recovery_metric(
            Value::Null,
            "—",
            "neutral",
            "No terminal runs in the window yet.",
            "success_rate.empty",
            None,
        ));
    };
    let severity = if rate >= 95.0 {
        "healthy"
    } else if rate >= 85.0 {
        "warn"
    } else {
        "unhealthy"
    };
    Value::Object(recovery_metric(
        json_number(rate),
        format!("{rate:.1}%"),
        severity,
        format!("{} of {} terminal runs succeeded.", row.succeeded, terminal),
        "success_rate.summary",
        Some(json!({ "succeeded": row.succeeded, "terminal": terminal })),
    ))
}

fn verified_recovery_projection(stats: &VerifiedRecoveryStatsRow) -> Value {
    if stats.sample_size == 0 || stats.p50_ms < 0.0 || stats.p90_ms < 0.0 {
        let mut map = recovery_metric(
            Value::Null,
            "—",
            "neutral",
            "No production workflow has reached a generation-bound verified recovery in this window.",
            "verified_recovery.empty",
            None,
        );
        map.insert("definitionVersion".to_owned(), json!("1"));
        map.insert("metric".to_owned(), json!("time_to_verified_recovery"));
        map.insert("unit".to_owned(), json!("milliseconds"));
        map.insert("sampleSize".to_owned(), json!(0));
        map.insert("p50Ms".to_owned(), Value::Null);
        map.insert("p90Ms".to_owned(), Value::Null);
        return Value::Object(map);
    }
    let p50 = stats.p50_ms.round();
    let p90 = stats.p90_ms.round();
    let severity = if p50 <= 120_000.0 {
        "healthy"
    } else if p50 <= 900_000.0 {
        "warn"
    } else {
        "unhealthy"
    };
    let p50_display = format_duration_ms(p50);
    let p90_display = format_duration_ms(p90);
    let mut map = recovery_metric(
        json_number(p50),
        p50_display.clone(),
        severity,
        format!(
            "Median {p50_display} across {} verified recoveries · p90 {p90_display}.",
            stats.sample_size
        ),
        "verified_recovery.summary",
        Some(json!({
            "count": stats.sample_size,
            "p50": p50_display,
            "p90": p90_display,
        })),
    );
    map.insert("definitionVersion".to_owned(), json!("1"));
    map.insert("metric".to_owned(), json!("time_to_verified_recovery"));
    map.insert("unit".to_owned(), json!("milliseconds"));
    map.insert("sampleSize".to_owned(), json!(stats.sample_size));
    map.insert("p50Ms".to_owned(), json_number(p50));
    map.insert("p90Ms".to_owned(), json_number(p90));
    Value::Object(map)
}

fn mttr_projection(stats: &VerifiedRecoveryStatsRow) -> Value {
    if stats.sample_size == 0 || stats.mttr_avg_ms < 0.0 {
        return Value::Object(recovery_metric(
            Value::Null,
            "—",
            "neutral",
            "No replays in the window — fallback when there's nothing to recover from.",
            "mttr.empty",
            None,
        ));
    }
    let severity = if stats.mttr_avg_ms <= 120_000.0 {
        "healthy"
    } else if stats.mttr_avg_ms <= 900_000.0 {
        "warn"
    } else {
        "unhealthy"
    };
    let display = format_duration_ms(stats.mttr_avg_ms);
    Value::Object(recovery_metric(
        json_number(stats.mttr_avg_ms),
        display.clone(),
        severity,
        format!("Avg {display} across {} replays.", stats.sample_size),
        "mttr.summary",
        Some(json!({ "avg": display, "count": stats.sample_size })),
    ))
}

fn latency_projection(p95: f64) -> Value {
    if p95 < 0.0 {
        return Value::Object(recovery_metric(
            Value::Null,
            "—",
            "neutral",
            "Need at least 5 runs in the window to surface a stable p95.",
            "latency.insufficient",
            None,
        ));
    }
    let severity = if p95 <= 5000.0 {
        "healthy"
    } else if p95 <= 30_000.0 {
        "warn"
    } else {
        "unhealthy"
    };
    Value::Object(recovery_metric(
        json_number(p95),
        format_duration_ms(p95),
        severity,
        "p95 across all runs in the window.",
        "latency.summary",
        None,
    ))
}

fn approvals_projection(count: i32) -> Value {
    let severity = if count == 0 {
        "healthy"
    } else if count <= 5 {
        "neutral"
    } else {
        "warn"
    };
    let (rationale, code) = if count == 0 {
        (
            "Current state: no human approvals are blocking a run right now.".to_owned(),
            "approvals.none",
        )
    } else {
        (
            format!("Current state: {count} runs paused at an approval node."),
            "approvals.blocked",
        )
    };
    Value::Object(recovery_metric(
        json!(count),
        count.to_string(),
        severity,
        rationale,
        code,
        Some(json!({ "count": count })),
    ))
}

fn replay_projection(row: &RecoveryDashboardSignalsRow) -> Value {
    let denom = row.replayed_success + row.replayed_and_reopened;
    if denom == 0 {
        return Value::Object(recovery_metric(
            Value::Null,
            "—",
            "neutral",
            "No replay attempts in the window yet.",
            "replay.empty",
            None,
        ));
    }
    let rate = f64::from(row.replayed_success) / f64::from(denom) * 100.0;
    let severity = if rate >= 90.0 {
        "healthy"
    } else if rate >= 70.0 {
        "warn"
    } else {
        "unhealthy"
    };
    Value::Object(recovery_metric(
        json_number(rate),
        format!("{rate:.1}%"),
        severity,
        format!(
            "{} replays succeeded · {} re-failed.",
            row.replayed_success, row.replayed_and_reopened
        ),
        "replay.summary",
        Some(json!({
            "replayedSuccess": row.replayed_success,
            "replayedAndReopened": row.replayed_and_reopened,
        })),
    ))
}

fn sla_projection(resolved: i32, met: i32) -> Value {
    if resolved == 0 {
        let mut map = recovery_metric(
            Value::Null,
            "—",
            "neutral",
            "No recovery items resolved in this window yet.",
            "sla_attainment.empty",
            None,
        );
        map.insert("resolvedInWindow".to_owned(), json!(resolved));
        map.insert("metSla".to_owned(), json!(met));
        return Value::Object(map);
    }
    let rate = f64::from(met) / f64::from(resolved) * 100.0;
    let severity = if rate >= 90.0 {
        "healthy"
    } else if rate >= 75.0 {
        "warn"
    } else {
        "unhealthy"
    };
    let mut map = recovery_metric(
        json_number(rate),
        format!("{rate:.1}%"),
        severity,
        format!("{met} of {resolved} resolved within SLA."),
        "sla_attainment.summary",
        Some(json!({ "metSla": met, "resolvedInWindow": resolved })),
    );
    map.insert("resolvedInWindow".to_owned(), json!(resolved));
    map.insert("metSla".to_owned(), json!(met));
    Value::Object(map)
}

fn first_action_projection(row: &TimeToFirstActionRow) -> Map<String, Value> {
    if row.sample_size == 0 || row.avg_seconds < 0.0 || row.p95_seconds < 0.0 {
        return recovery_metric(
            Value::Null,
            "—",
            "neutral",
            "No first actions recorded in this window yet.",
            "time_to_first_action.empty",
            None,
        );
    }
    let severity = if row.avg_seconds <= 900.0 {
        "healthy"
    } else if row.avg_seconds <= 3600.0 {
        "warn"
    } else {
        "unhealthy"
    };
    recovery_metric(
        json_number(row.avg_seconds),
        format_duration_ms(row.avg_seconds * 1000.0),
        severity,
        format!("Average first action across {} incidents.", row.sample_size),
        "time_to_first_action.summary",
        Some(json!({
            "avg": json_number(row.avg_seconds),
            "p95": json_number(row.p95_seconds),
            "sampleSize": row.sample_size,
            "count": row.sample_size,
        })),
    )
}

fn recurrence_projection(resolved: i32, recurred: i32) -> Value {
    if resolved == 0 {
        return Value::Object(recovery_metric(
            Value::Null,
            "—",
            "neutral",
            "No terminal recoveries available for recurrence analysis yet.",
            "recurrence.empty",
            None,
        ));
    }
    let held = (resolved - recurred).max(0);
    let rate = f64::from(held) / f64::from(resolved) * 100.0;
    let severity = if rate >= 90.0 {
        "healthy"
    } else if rate >= 75.0 {
        "warn"
    } else {
        "unhealthy"
    };
    Value::Object(recovery_metric(
        json_number(rate),
        format!("{rate:.1}%"),
        severity,
        format!("{held} of {resolved} terminal recoveries have not re-failed within seven days."),
        "recurrence.summary",
        Some(json!({ "held": held, "resolved": resolved, "recurred": recurred })),
    ))
}

fn resolved_cluster_projection(rows: &[ResolvedRecoveryFailureRow]) -> (usize, Value) {
    let capped = rows.len() > 10_000;
    let slice = if capped { &rows[..10_000] } else { rows };
    let mut signatures: HashSet<String> = HashSet::new();
    for row in slice {
        #[derive(Default, Deserialize)]
        struct NodeMeta {
            #[serde(default, rename = "type")]
            r#type: String,
            #[serde(default)]
            config: NodeCfg,
        }
        #[derive(Default, Deserialize)]
        struct NodeCfg {
            #[serde(default)]
            tool: String,
        }
        let node: NodeMeta = row
            .node_json
            .as_ref()
            .and_then(|j| serde_json::from_str(j.0.get()).ok())
            .unwrap_or_default();
        let normalized = signature::normalize_json(
            row.error_json.as_ref().map(|j| j.0.get()),
            SignatureContext {
                node_id: &row.node_id,
                node_type: &node.r#type,
                tool_name: &node.config.tool,
            },
        );
        signatures.insert(normalized.signature);
    }
    let count = signatures.len();
    let mut display = if count == 1 {
        "1 cluster".to_owned()
    } else {
        format!("{count} clusters")
    };
    if capped {
        display = format!("≥ {display}");
    }
    let (severity, rationale, code) = if count == 0 {
        (
            "neutral",
            "No failure clusters resolved in this window.".to_owned(),
            "clusters_resolved.empty",
        )
    } else {
        (
            "healthy",
            format!("{count} distinct failure signatures resolved."),
            "clusters_resolved.summary",
        )
    };
    let mut map = recovery_metric(
        json!(count),
        display,
        severity,
        rationale,
        code,
        Some(json!({
            "distinctSignatures": count,
            "totalEntries": slice.len(),
            "capped": capped,
        })),
    );
    map.insert("totalEntries".to_owned(), json!(slice.len()));
    map.insert("capped".to_owned(), json!(capped));
    (count, Value::Object(map))
}

async fn load_org_number(pool: &PgPool, org_id: &str, key: &str) -> f64 {
    let Some(def) = get_definition(key) else {
        return 0.0;
    };
    let mut tenant_rows = HashMap::new();
    if let Ok(Some(raw)) = db_org::get_org_config_value(pool, org_id, key).await
        && let Ok(v) = serde_json::from_str::<Value>(raw.0.get())
    {
        tenant_rows.insert(key.to_owned(), v);
    }
    let lookup_env = |name: &str| std::env::var(name).ok();
    resolve_one(def, &tenant_rows, &lookup_env)
        .0
        .as_f64()
        .unwrap_or(0.0)
}

pub(crate) async fn recovery_metrics_value(
    pool: &PgPool,
    org_id: &str,
    window_days: i32,
) -> Result<Value, sqlx::Error> {
    let stats = db_rec::query_verified_recovery_stats(pool, org_id, window_days).await?;
    let since = Utc::now() - Duration::days(i64::from(window_days));
    let signals = db_rec::query_recovery_dashboard_signals(pool, org_id, since).await?;
    let cost_rows = db_rec::query_cost_by_provider(pool, org_id, since).await?;
    let trend_rows = db_rec::query_recovery_mttr_trend(pool, org_id, since).await?;
    let failure_rows = db_rec::list_resolved_recovery_failure_rows(pool, org_id, since).await?;
    let first_action = db_rec::query_time_to_first_action(pool, org_id, since).await?;
    let recurrence = db_rec::query_recovery_recurrence(pool, org_id, since).await?;

    let mut legacy_cost_by_provider: Vec<Value> = Vec::with_capacity(cost_rows.len());
    let mut cost_sortable: Vec<(f64, usize, Value)> = Vec::with_capacity(cost_rows.len());
    let mut cost_total = 0.0_f64;
    let mut input_tokens = 0.0_f64;
    let mut cached_tokens = 0.0_f64;
    let mut creation_tokens = 0.0_f64;

    for (idx, row) in cost_rows.iter().enumerate() {
        cost_total += row.usd;
        input_tokens += row.input_tokens;
        cached_tokens += row.cached_input_tokens;
        creation_tokens += row.cache_creation_input_tokens;

        legacy_cost_by_provider.push(json!({
            "provider": row.provider,
            "model": row.model,
            "usd": json_number(row.usd),
            "tokens": json_number(row.tokens),
            "inputTokens": json_number(row.input_tokens),
            "cachedInputTokens": json_number(row.cached_input_tokens),
            "cacheCreationInputTokens": json_number(row.cache_creation_input_tokens),
            "calls": json_number(row.calls),
            "aggregated": row.aggregated,
        }));

        let mut cost_map = Map::new();
        cost_map.insert(
            "provider".to_owned(),
            json!(display_provider(&row.provider)),
        );
        cost_map.insert("model".to_owned(), json!(row.model));
        cost_map.insert("usd".to_owned(), json_number(row.usd));
        cost_map.insert("tokens".to_owned(), json_number(row.tokens));
        cost_map.insert("inputTokens".to_owned(), json_number(row.input_tokens));
        cost_map.insert(
            "cachedInputTokens".to_owned(),
            json_number(row.cached_input_tokens),
        );
        cost_map.insert(
            "cacheCreationInputTokens".to_owned(),
            json_number(row.cache_creation_input_tokens),
        );
        cost_map.insert("calls".to_owned(), json_number(row.calls));
        cost_map.insert("aggregated".to_owned(), json!(row.aggregated));
        if !row.aggregated
            && let Some(tier) = effective_long_context(&row.model)
            && let Ok(val) = serde_json::to_value(tier)
        {
            cost_map.insert("longContext".to_owned(), val);
        }
        cost_sortable.push((row.usd, idx, Value::Object(cost_map)));
    }
    cost_sortable.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let cost_by_provider: Vec<Value> = cost_sortable.into_iter().map(|(_, _, v)| v).collect();

    let all_input = input_tokens + cached_tokens + creation_tokens;
    let cache_share: Value = if all_input > 0.0 {
        json_number(cached_tokens / all_input * 100.0)
    } else {
        Value::Null
    };

    let mut cost_metric = recovery_metric(
        json_number(cost_total),
        format!("${cost_total:.2}"),
        "neutral",
        format!(
            "Across {} providers over the last {window_days} days.",
            cost_by_provider.len()
        ),
        "cost.summary",
        Some(json!({
            "providerCount": cost_by_provider.len(),
            "windowDays": window_days,
        })),
    );
    cost_metric.insert("providers".to_owned(), Value::Array(cost_by_provider));
    cost_metric.insert(
        "cache".to_owned(),
        json!({
            "inputTokens": json_number(input_tokens),
            "readTokens": json_number(cached_tokens),
            "creationTokens": json_number(creation_tokens),
            "readSharePercent": cache_share,
        }),
    );

    let (cluster_count, clusters) = resolved_cluster_projection(&failure_rows);
    let verified = verified_recovery_projection(&stats);
    let mttr = mttr_projection(&stats);
    let success_rate = success_rate_projection(&signals);
    let p95_latency = latency_projection(signals.p95_latency_ms);
    let approvals = approvals_projection(signals.approvals_pending);
    let replay_rate = replay_projection(&signals);
    let sla = sla_projection(signals.sla_resolved, signals.sla_met);
    let mut first_action_metric = first_action_projection(&first_action);
    let recurrence_metric = recurrence_projection(recurrence.resolved, recurrence.recurred);

    let trend: Vec<Value> = trend_rows
        .iter()
        .rev()
        .map(|row| {
            json!({
                "day": row.day,
                "seconds": json_number(row.median_ms as f64 / 1000.0),
            })
        })
        .collect();

    let hourly_cost = load_org_number(pool, org_id, "value.hourlyCost").await;
    let minutes_saved = load_org_number(pool, org_id, "value.minutesSavedPerRecovery").await;
    let baseline = load_org_number(pool, org_id, "value.baselineMttrSeconds").await;
    let hours_saved = (cluster_count as f64) * minutes_saved / 60.0;
    let mttr_delta: Value = if baseline > 0.0 && stats.sample_size > 0 && stats.p50_ms >= 0.0 {
        json_number(baseline - (stats.p50_ms / 1000.0).round())
    } else {
        Value::Null
    };

    let legacy_mttr: Value = if stats.sample_size > 0 && stats.mttr_avg_ms >= 0.0 {
        json_number(stats.mttr_avg_ms)
    } else {
        Value::Null
    };
    let (first_action_avg, first_action_p95) = if first_action.sample_size > 0
        && first_action.avg_seconds >= 0.0
        && first_action.p95_seconds >= 0.0
    {
        (
            json_number(first_action.avg_seconds),
            json_number(first_action.p95_seconds),
        )
    } else {
        (Value::Null, Value::Null)
    };
    first_action_metric.insert("unit".to_owned(), json!("seconds"));
    first_action_metric.insert("sampleSize".to_owned(), json!(first_action.sample_size));
    first_action_metric.insert("avgSeconds".to_owned(), first_action_avg);
    first_action_metric.insert("p95Seconds".to_owned(), first_action_p95);

    let legacy_recurrence_rate: Value = if recurrence.resolved > 0 {
        json_number(
            f64::from(recurrence.resolved - recurrence.recurred) / f64::from(recurrence.resolved)
                * 100.0,
        )
    } else {
        Value::Null
    };

    Ok(json!({
        "successRate": success_rate,
        "verifiedRecovery": verified,
        "mttr": mttr,
        "p95Latency": p95_latency,
        "approvalsPending": approvals,
        "replayRate": replay_rate,
        "costThisWindow": Value::Object(cost_metric),
        "clustersResolved": clusters,
        "slaAttainment": sla,
        "timeToFirstAction": Value::Object(first_action_metric),
        "recurrenceRate": recurrence_metric,
        "valueEstimate": {
            "hoursSaved": json_number(hours_saved),
            "dollarSaved": json_number(hours_saved * hourly_cost),
            "mttrDeltaSeconds": mttr_delta,
            "assumptions": {
                "hourlyCost": json_number(hourly_cost),
                "minutesSavedPerRecovery": json_number(minutes_saved),
                "baselineMttrSeconds": json_number(baseline),
            },
        },
        "terminalRuns": signals.succeeded + signals.failed + signals.cancelled,
        "mttrTrend": trend,
        "downtimeEndedMs": json_number(stats.downtime_ended_ms.max(0.0)),
        "mttrMs": legacy_mttr,
        "recurrence": {
            "resolved": recurrence.resolved,
            "recurred": recurrence.recurred,
            "stayedFixedRate": legacy_recurrence_rate,
            "windowDays": 7,
        },
        "windowDays": window_days,
        "costByProvider": legacy_cost_by_provider,
    }))
}

async fn recovery_metrics_core(pool: &PgPool, ctx: &AuthContext, uri: &Uri) -> OpResult {
    let pairs = query_pairs(uri);
    let mut window_days = 30_i32;
    if let Some(raw) = query_first(&pairs, "windowDays")
        && let Ok(parsed) = raw.parse::<i32>()
    {
        window_days = parsed.clamp(1, 90);
    }
    match recovery_metrics_value(pool, &ctx.org_id, window_days).await {
        Ok(val) => OpResult::ok(&val),
        Err(_) => OpResult::internal_error(),
    }
}

pub async fn get_recovery_metrics_unversioned(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &request_id.0,
        DLQ_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    write_unversioned(recovery_metrics_core(pool, &ctx, &uri).await)
}

pub async fn get_recovery_metrics_v1(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &request_id.0,
        DLQ_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_versioned(&request_id.0, OpResult::internal_error());
    };
    write_versioned(&request_id.0, recovery_metrics_core(pool, &ctx, &uri).await)
}

/* ----------------------------- DLQ clusters ------------------------------ */

fn enrich_sample_from_run_input(sample: &mut FailureSample, input_json: Option<&str>) {
    #[derive(Deserialize)]
    struct InputWrap {
        #[serde(default)]
        workflow: WorkflowSnap,
    }
    #[derive(Default, Deserialize)]
    struct WorkflowSnap {
        #[serde(default)]
        id: String,
        #[serde(default)]
        name: String,
        #[serde(default)]
        nodes: Vec<NodeSnap>,
    }
    #[derive(Deserialize)]
    struct NodeSnap {
        #[serde(default)]
        id: String,
        #[serde(default, rename = "type")]
        r#type: String,
        #[serde(default)]
        config: Map<String, Value>,
    }

    let Some(raw) = input_json else {
        return;
    };
    let Ok(parsed) = serde_json::from_str::<InputWrap>(raw) else {
        return;
    };
    sample.workflow_id = parsed.workflow.id;
    sample.workflow_name = parsed.workflow.name;
    for node in parsed.workflow.nodes {
        if node.id == sample.node_id {
            sample.node_type = node.r#type;
            if let Some(tool) = node.config.get("tool").and_then(Value::as_str) {
                sample.tool_name = tool.to_owned();
            }
            return;
        }
    }
}

pub(crate) async fn failure_clusters_value(
    pool: &PgPool,
    org_id: &str,
    window_days: i32,
) -> Result<Value, sqlx::Error> {
    let since = Utc::now() - Duration::days(i64::from(window_days));
    let dead_letters = db_rec::list_dead_letter_failure_samples(pool, org_id, since).await?;
    let failed_nodes = db_rec::list_failed_run_node_samples(pool, org_id, since).await?;

    let zero_time = chrono::DateTime::from_timestamp(0, 0).unwrap();
    let mut samples: Vec<FailureSample> =
        Vec::with_capacity(dead_letters.len() + failed_nodes.len());
    for row in dead_letters {
        let mut sample = FailureSample {
            source: "dead_letter",
            id: row.id,
            workflow_id: String::new(),
            workflow_name: String::new(),
            run_id: row.run_id,
            node_id: row.node_id,
            node_type: String::new(),
            tool_name: String::new(),
            error_json: row.error_json.map(|j| j.0.get().to_owned()),
            created_at: row.created_at.unwrap_or(zero_time),
        };
        enrich_sample_from_run_input(&mut sample, row.input_json.as_ref().map(|j| j.0.get()));
        samples.push(sample);
    }
    for row in failed_nodes {
        let mut sample = FailureSample {
            source: "failed_run_node",
            id: format!("{}:{}", row.run_id, row.node_id),
            workflow_id: String::new(),
            workflow_name: String::new(),
            run_id: row.run_id,
            node_id: row.node_id,
            node_type: String::new(),
            tool_name: String::new(),
            error_json: row.error_json.map(|j| j.0.get().to_owned()),
            created_at: row.finished_at.unwrap_or(zero_time),
        };
        enrich_sample_from_run_input(&mut sample, row.input_json.as_ref().map(|j| j.0.get()));
        samples.push(sample);
    }

    let total_samples = samples.len();
    let recurred_rows = db_rec::query_recurred_cluster_signatures(pool, org_id, since).await?;
    let recurred: HashSet<String> = recurred_rows.into_iter().collect();

    let mut clusters = signature::cluster_failure_samples(samples);
    for cluster in &mut clusters {
        cluster.recurred_after_recovery = recurred.contains(&cluster.signature);
    }

    // Serialize clusters preserving struct field order inside an alphabetical map envelope.
    let clusters_raw =
        serde_json::value::to_raw_value(&clusters).unwrap_or_else(|_| raw_or_null(None));
    Ok(json!({
        "clusters": clusters_raw,
        "totalSamples": total_samples,
        "windowDays": window_days,
    }))
}

async fn clusters_core(pool: &PgPool, ctx: &AuthContext, uri: &Uri) -> OpResult {
    let pairs = query_pairs(uri);
    let mut window_days = 30_i32;
    if let Some(raw) = query_first(&pairs, "windowDays")
        && let Ok(parsed) = raw.parse::<i32>()
    {
        window_days = parsed.clamp(1, 90);
    }
    match failure_clusters_value(pool, &ctx.org_id, window_days).await {
        Ok(val) => OpResult::ok(&val),
        Err(_) => OpResult::internal_error(),
    }
}

pub async fn get_dlq_clusters_unversioned(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &request_id.0,
        DLQ_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    write_unversioned(clusters_core(pool, &ctx, &uri).await)
}

pub async fn get_dlq_clusters_v1(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &request_id.0,
        DLQ_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_versioned(&request_id.0, OpResult::internal_error());
    };
    write_versioned(&request_id.0, clusters_core(pool, &ctx, &uri).await)
}

/* -------------------------------- causal --------------------------------- */

pub async fn get_causal(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &request_id.0,
        RUNS_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    let pairs = query_pairs(&uri);
    let run_id = query_first(&pairs, "runId").unwrap_or("");
    let event_id = query_first(&pairs, "eventId").unwrap_or("");
    let node_id = query_first(&pairs, "nodeId").unwrap_or("");
    if run_id.is_empty() || event_id.is_empty() || node_id.is_empty() {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "runs_run_id_event_id_and_node_id_required",
            "runId, eventId, and nodeId are required",
            None,
        ));
    }

    match db_runs::get_run(pool, run_id, &ctx.org_id).await {
        Ok(Some(_)) => {}
        _ => {
            return write_unversioned(OpResult::error(
                StatusCode::FORBIDDEN,
                "runs_forbidden",
                "Forbidden",
                None,
            ));
        }
    }

    let event = match db_rec::get_decision_event(pool, event_id, run_id, node_id).await {
        Ok(Some(e)) => e,
        _ => {
            return write_unversioned(OpResult::error(
                StatusCode::NOT_FOUND,
                "runs_no_decision_event",
                "No decision event",
                None,
            ));
        }
    };

    #[derive(Default, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct DecisionPayload {
        #[serde(default)]
        chosen_node_id: String,
        #[serde(default)]
        ranking: Vec<RankingItem>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct RankingItem {
        #[serde(default)]
        node_id: String,
        #[serde(default)]
        breakdown: BreakdownIn,
    }
    #[derive(Default, Deserialize)]
    struct BreakdownIn {
        #[serde(default)]
        cost: f64,
        #[serde(default)]
        latency: f64,
        #[serde(default)]
        quality: f64,
    }

    let parsed: DecisionPayload = event
        .payload
        .as_ref()
        .and_then(|j| serde_json::from_str(j.0.get()).ok())
        .unwrap_or_default();
    let candidates: Vec<DecisionCandidate> = parsed
        .ranking
        .into_iter()
        .filter(|item| !item.node_id.is_empty())
        .map(|item| DecisionCandidate {
            node_id: item.node_id,
            avg_cost: item.breakdown.cost,
            avg_latency_ms: item.breakdown.latency,
            success_rate: item.breakdown.quality,
        })
        .collect();

    let result = replay_decision(&parsed.chosen_node_id, &candidates, "auto");
    write_unversioned(OpResult::ok(&result))
}
