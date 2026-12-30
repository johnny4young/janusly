use std::collections::BTreeMap;

use axum::body::{Body, to_bytes};
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use chrono::{DateTime, Duration, Utc};
use janusly_core::drills::{
    DrillOutcome, DrillOutcomeFacts, RecoveryValidationReport, RecoveryValidationSample,
    build_recovery_drill_outcome, build_recovery_validation_report, replay_item_failure_code,
    validation_resolution_mode,
};
use janusly_core::evidence::{
    EvidenceJsonError, RECOVERY_EVIDENCE_VERIFY_MAX_BYTES, parse_strict_evidence_json,
    verify_recovery_evidence,
};
use janusly_core::rbac::Role;
use janusly_core::signature::{self, SignatureContext};
use janusly_core::wire::{
    format_millis_utc, format_rfc3339_nano, format_rfc3339_nano_local, raw_or_null,
};
use janusly_db::credentials::{NewAuditLog, insert_audit_log_row};
use janusly_db::recovery::{self as db_rec, RecoveryQueueFilter};
use janusly_db::recovery_extra::{
    self as db_extra, ActivatePlaybookError, RecoveryPlaybookRow, RecoveryValidationDbRow,
    ReplayCampaignItemRow, ReplayCampaignRow,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::{AuthContext, RouteGate};
use crate::response::{OpResult, write_unversioned, write_versioned};
use crate::routes::recovery::{failure_clusters_value, queue_row_view, recovery_metrics_value};
use crate::routes::{authenticate_and_gate, query_first, query_pairs};
use crate::{AppState, RequestId};

const RECOVERY_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("recovery.read"),
};
const RECOVERY_WRITE_GATE: RouteGate = RouteGate {
    role: Some(Role::Editor),
    permission: Some("recovery.write"),
};
const REPORTS_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("reports.read"),
};
const DLQ_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("dlq.read"),
};
const DLQ_REPLAY_GATE: RouteGate = RouteGate {
    role: Some(Role::Editor),
    permission: Some("dlq.replay"),
};
const EVIDENCE_GATE: RouteGate = RouteGate {
    role: Some(Role::Editor),
    permission: Some("recovery.read"),
};

const REPLAY_CAMPAIGN_LIST_DEFAULT: i32 = 20;
const REPLAY_CAMPAIGN_LIST_MAX_LIMIT: i32 = 100;

/* ------------------------- drills & validation ------------------------- */

fn parse_window_days_sscan(uri: &Uri) -> i32 {
    let pairs = query_pairs(uri);
    let mut window_days = 30_i32;
    if let Some(raw) = query_first(&pairs, "windowDays")
        && !raw.is_empty()
    {
        // Match Go's fmt.Sscan(raw, &parsed): skip leading whitespace, read optional sign + digits.
        let trimmed = raw.trim_start();
        let mut end = 0;
        let bytes = trimmed.as_bytes();
        if end < bytes.len() && (bytes[end] == b'+' || bytes[end] == b'-') {
            end += 1;
        }
        let digit_start = end;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
        if end > digit_start
            && let Ok(parsed) = trimmed[..end].parse::<i32>()
        {
            window_days = parsed;
        }
    }
    window_days.clamp(1, 90)
}

fn validation_accepted_actor(row: &RecoveryValidationDbRow) -> Option<&str> {
    match (row.accepted_item_at, row.accepted_audit_at) {
        (None, _) => row.accepted_audit_by.as_deref(),
        (_, None) => row.accepted_item_by.as_deref(),
        (Some(item_at), Some(audit_at)) => {
            if item_at <= audit_at {
                row.accepted_item_by.as_deref()
            } else {
                row.accepted_audit_by.as_deref()
            }
        }
    }
}

pub(crate) async fn query_recovery_validation(
    pool: &PgPool,
    org_id: &str,
    requested_window_days: i32,
    now: DateTime<Utc>,
) -> Result<RecoveryValidationReport, sqlx::Error> {
    let window_days = requested_window_days.clamp(1, 90);
    let since = now - Duration::days(i64::from(window_days));
    let rows = db_extra::query_recovery_validation_rows(pool, org_id, since).await?;

    let mut sample_capped = false;
    let mut samples = Vec::with_capacity(rows.len());
    for row in &rows {
        sample_capped = sample_capped || row.sample_capped;
        let outcome: Option<DrillOutcome> = match (
            row.root_dead_letter_id.as_deref(),
            row.root_status.as_deref(),
            row.latest_dead_letter_id.as_deref(),
            row.latest_status.as_deref(),
        ) {
            (Some(_), Some(root_status), Some(latest_id), Some(latest_status)) => {
                let facts = DrillOutcomeFacts {
                    root_created_at: row.root_created_at,
                    root_status: root_status.to_owned(),
                    latest_dead_letter_id: latest_id.to_owned(),
                    latest_status: latest_status.to_owned(),
                    attempt_count: row.attempt_count.unwrap_or(0),
                    chain_capped: row.chain_capped.unwrap_or(false),
                    replay_started_at: row.replay_started_at,
                    recovered_at: row.recovered_at,
                    accepted_item_at: row.accepted_item_at,
                    accepted_audit_at: row.accepted_audit_at,
                    recurred_at: row.recurred_at,
                };
                Some(build_recovery_drill_outcome(&facts, now))
            }
            _ => None,
        };

        let actor = outcome.as_ref().and_then(|o| match o.status {
            "recovered" => row.recovered_by.as_deref(),
            "accepted_loss" => validation_accepted_actor(row),
            _ => None,
        });

        samples.push(RecoveryValidationSample {
            run_id: row.run_id.clone(),
            run_created_at: format_millis_utc(row.run_created_at),
            pack_id: row.pack_id.clone(),
            fixture_id: row.fixture_id.clone(),
            failure_mode: row.failure_mode.clone(),
            recovery_path: row.recovery_path.clone(),
            resolution_mode: validation_resolution_mode(actor),
            outcome,
        });
    }

    Ok(build_recovery_validation_report(
        samples,
        window_days,
        now,
        sample_capped,
    ))
}

pub async fn get_drill_outcome(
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

    let pairs = query_pairs(&uri);
    let dead_letter_id = query_first(&pairs, "deadLetterId").unwrap_or("");
    if dead_letter_id.is_empty() {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "recovery_drill_invalid_body",
            "deadLetterId is required",
            None,
        ));
    }

    let Ok(Some(row)) =
        db_extra::query_drill_outcome_facts(pool, &ctx.org_id, dead_letter_id).await
    else {
        return write_unversioned(OpResult::error(
            StatusCode::NOT_FOUND,
            "dlq_not_found",
            "DLQ entry not found",
            None,
        ));
    };

    let facts = DrillOutcomeFacts {
        root_created_at: row.root_created_at,
        root_status: row.root_status,
        latest_dead_letter_id: row.latest_dead_letter_id.unwrap_or_default(),
        latest_status: row.latest_status.unwrap_or_default(),
        attempt_count: row.attempt_count,
        chain_capped: row.chain_capped,
        replay_started_at: row.replay_started_at,
        recovered_at: row.recovered_at,
        accepted_item_at: row.accepted_item_at,
        accepted_audit_at: row.accepted_audit_at,
        recurred_at: row.recurred_at,
    };
    let outcome = build_recovery_drill_outcome(&facts, Utc::now());
    write_unversioned(OpResult::ok(&json!({ "outcome": outcome })))
}

pub async fn get_recovery_validation(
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
        REPORTS_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    let window_days = parse_window_days_sscan(&uri);
    match query_recovery_validation(pool, &ctx.org_id, window_days, Utc::now()).await {
        Ok(report) => write_unversioned(OpResult::ok(&report)),
        Err(_) => write_unversioned(OpResult::internal_error()),
    }
}

/* ----------------------------- recovery home ----------------------------- */

fn settled_ok(value: Value) -> Value {
    json!({ "status": "ok", "value": value })
}

fn settled_unavailable() -> Value {
    json!({ "status": "unavailable" })
}

async fn dead_letter_counts_value(pool: &PgPool, org_id: &str) -> Result<Value, sqlx::Error> {
    let rows = db_extra::count_dead_letters_by_status(pool, org_id).await?;
    let mut open = 0_i64;
    let mut replayed = 0_i64;
    let mut resolved = 0_i64;
    let mut total = 0_i64;
    for row in rows {
        total += row.count;
        match row.status.as_str() {
            "open" => open = row.count,
            "replayed" => replayed = row.count,
            "resolved" => resolved = row.count,
            _ => {}
        }
    }
    Ok(json!({
        "open": open,
        "replayed": replayed,
        "resolved": resolved,
        "total": total,
    }))
}

async fn queue_overview_value(pool: &PgPool, org_id: &str) -> Result<Value, sqlx::Error> {
    let counts = dead_letter_counts_value(pool, org_id).await?;
    let oldest = db_rec::list_recovery_queue(
        pool,
        org_id,
        &RecoveryQueueFilter {
            status: Some("open"),
            severity: None,
            owner: None,
            search_like_pattern: None,
            day_range: None,
            sort: "oldest",
            limit: 1,
            cursor: None,
        },
    )
    .await?;
    let oldest_open = oldest
        .first()
        .map(|row| queue_row_view(org_id, row))
        .unwrap_or(Value::Null);
    Ok(json!({
        "counts": counts,
        "oldestOpen": oldest_open,
    }))
}

async fn recovery_home_core(pool: &PgPool, ctx: &AuthContext, uri: &Uri) -> OpResult {
    let pairs = query_pairs(uri);
    let scope = if query_first(&pairs, "scope") == Some("impact") {
        "impact"
    } else {
        "full"
    };

    let mut sections: BTreeMap<&'static str, Value> = BTreeMap::new();

    // ledger: no rollup row yet is a zero ledger, not an outage.
    let ledger = match db_rec::get_recovery_impact_rollup(pool, &ctx.org_id).await {
        Ok(Some(rollup)) => json!({
            "downtimeEndedMs": rollup.downtime_ended_ms,
            "sinceIso": rollup.first_recovered_at.map(format_rfc3339_nano),
            "totalRecovered": rollup.total_recovered,
        }),
        _ => json!({
            "downtimeEndedMs": 0,
            "sinceIso": Value::Null,
            "totalRecovered": 0,
        }),
    };
    sections.insert("ledger", settled_ok(ledger));

    // wins
    let since_30d = Utc::now() - Duration::days(30);
    let user_opt = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    match db_extra::query_operator_recovery_count(pool, &ctx.org_id, user_opt, since_30d).await {
        Ok(recovered) => {
            sections.insert(
                "wins",
                settled_ok(json!({ "recovered": recovered, "windowDays": 30 })),
            );
        }
        Err(_) => {
            sections.insert("wins", settled_unavailable());
        }
    }

    // queue
    match queue_overview_value(pool, &ctx.org_id).await {
        Ok(val) => {
            sections.insert("queue", settled_ok(val));
        }
        Err(_) => {
            sections.insert("queue", settled_unavailable());
        }
    }

    if scope == "full" {
        // metrics
        match recovery_metrics_value(pool, &ctx.org_id, 30).await {
            Ok(val) => {
                sections.insert("metrics", settled_ok(val));
            }
            Err(_) => {
                sections.insert("metrics", settled_unavailable());
            }
        }

        // clusters
        match failure_clusters_value(pool, &ctx.org_id, 30).await {
            Ok(val) => {
                sections.insert("clusters", settled_ok(val));
            }
            Err(_) => {
                sections.insert("clusters", settled_unavailable());
            }
        }

        // heatmap
        let since_90d = Utc::now() - Duration::days(90);
        match db_extra::query_recovery_heatmap(pool, &ctx.org_id, since_90d).await {
            Ok(rows) => {
                let days: Vec<Value> = rows
                    .iter()
                    .map(|row| {
                        json!({
                            "day": row.day,
                            "failures": row.failures,
                            "mttrSeconds": (row.mttr_seconds + 0.5) as i64,
                            "recovered": row.recovered,
                        })
                    })
                    .collect();
                sections.insert(
                    "heatmap",
                    settled_ok(json!({ "days": days, "windowDays": 90 })),
                );
            }
            Err(_) => {
                sections.insert("heatmap", settled_unavailable());
            }
        }

        // cases (home emits the compact 10-field case projection)
        match db_rec::list_recovery_cases(pool, &ctx.org_id, None, true, 50).await {
            Ok(rows) => {
                let cases: Vec<Value> = rows
                    .iter()
                    .map(|row| {
                        json!({
                            "action": row.action,
                            "createdAt": format_rfc3339_nano_local(row.created_at),
                            "detectorId": row.detector_id,
                            "detectorKind": row.detector_kind,
                            "id": row.id,
                            "message": row.message,
                            "runId": row.run_id,
                            "source": row.source,
                            "state": row.state,
                            "workflowId": row.workflow_id,
                        })
                    })
                    .collect();
                sections.insert("cases", settled_ok(json!({ "cases": cases })));
            }
            Err(_) => {
                sections.insert("cases", settled_unavailable());
            }
        }

        // validation
        match query_recovery_validation(pool, &ctx.org_id, 30, Utc::now()).await {
            Ok(report) => match serde_json::to_value(&report) {
                Ok(val) => {
                    sections.insert("validation", settled_ok(val));
                }
                Err(_) => {
                    sections.insert("validation", settled_unavailable());
                }
            },
            Err(_) => {
                sections.insert("validation", settled_unavailable());
            }
        }
    }

    let mut sections_map = Map::new();
    for (k, v) in sections {
        sections_map.insert(k.to_owned(), v);
    }

    OpResult::ok(&json!({
        "generatedAt": format_millis_utc(Utc::now()),
        "scope": scope,
        "sections": Value::Object(sections_map),
    }))
}

pub async fn get_recovery_home_unversioned(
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
    write_unversioned(recovery_home_core(pool, &ctx, &uri).await)
}

pub async fn get_recovery_home_v1(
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
    write_versioned(&request_id.0, recovery_home_core(pool, &ctx, &uri).await)
}

/* ----------------------------- replay campaigns ----------------------------- */

fn campaign_view(row: &ReplayCampaignRow) -> Value {
    json!({
        "cancelledAt": row.cancelled_at.map(format_millis_utc),
        "cancelledBy": row.cancelled_by,
        "cancelledCount": row.cancelled_count,
        "clusterSignature": row.cluster_signature,
        "completedAt": row.completed_at.map(format_millis_utc),
        "createdAt": format_millis_utc(row.created_at),
        "createdBy": row.created_by,
        "failedCount": row.failed_count,
        "filterJson": raw_or_null(Some(row.filter_json.0.clone())),
        "id": row.id,
        "name": row.name,
        "nextDispatchAt": format_millis_utc(row.next_dispatch_at),
        "orgId": row.org_id,
        "pacingMs": row.pacing_ms,
        "replayedCount": row.replayed_count,
        "startedAt": format_millis_utc(row.started_at),
        "status": row.status,
        "totalCount": row.total_count,
        "updatedAt": format_millis_utc(row.updated_at),
    })
}

fn campaign_item_view(item: &ReplayCampaignItemRow) -> Value {
    let error_code = item.error.as_deref().map(replay_item_failure_code);
    json!({
        "attemptCount": item.attempt_count,
        "campaignId": item.campaign_id,
        "completedAt": item.completed_at.map(format_millis_utc),
        "createdAt": format_millis_utc(item.created_at),
        "deadLetterId": item.dead_letter_id,
        "errorCode": error_code,
        "id": item.id,
        "nodeId": item.node_id,
        "orgId": item.org_id,
        "position": item.position,
        "runId": item.run_id,
        "status": item.status,
    })
}

pub(crate) async fn load_campaign_detail(
    pool: &PgPool,
    org_id: &str,
    id: &str,
) -> Result<(ReplayCampaignRow, Value), OpResult> {
    let campaign = match db_extra::get_replay_campaign(pool, org_id, id).await {
        Ok(Some(c)) => c,
        Ok(None) => {
            return Err(OpResult::error(
                StatusCode::NOT_FOUND,
                "replay_campaign_not_found",
                "Replay campaign not found",
                None,
            ));
        }
        Err(_) => return Err(OpResult::internal_error()),
    };
    let Ok(items) = db_extra::list_replay_campaign_items(pool, org_id, id).await else {
        return Err(OpResult::internal_error());
    };
    let item_views: Vec<Value> = items.iter().map(campaign_item_view).collect();
    let detail = json!({
        "campaign": campaign_view(&campaign),
        "items": item_views,
    });
    Ok((campaign, detail))
}

pub async fn list_campaigns(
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
    let mut limit = REPLAY_CAMPAIGN_LIST_DEFAULT;
    if let Some(raw) = query_first(&pairs, "limit")
        && let Ok(parsed) = raw.parse::<i32>()
        && parsed > 0
    {
        limit = parsed.min(REPLAY_CAMPAIGN_LIST_MAX_LIMIT);
    }

    let Ok(rows) = db_extra::list_replay_campaigns(pool, &ctx.org_id, limit).await else {
        return write_unversioned(OpResult::internal_error());
    };
    let views: Vec<Value> = rows.iter().map(campaign_view).collect();
    write_unversioned(OpResult::ok(&json!({ "campaigns": views })))
}

pub async fn get_campaign(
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

    match load_campaign_detail(pool, &ctx.org_id, &id).await {
        Ok((_, detail)) => write_unversioned(OpResult::ok(&detail)),
        Err(err) => write_unversioned(err),
    }
}

pub async fn cancel_campaign(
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
        DLQ_REPLAY_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    match db_extra::cancel_running_replay_campaign(pool, &ctx.org_id, &id, &ctx.user_id).await {
        Ok(Some(_)) => {}
        Ok(None) => {
            if matches!(
                db_extra::get_replay_campaign(pool, &ctx.org_id, &id).await,
                Ok(Some(_))
            ) {
                return write_unversioned(OpResult::error(
                    StatusCode::CONFLICT,
                    "replay_campaign_not_running",
                    "Replay campaign is no longer running",
                    None,
                ));
            }
            return write_unversioned(OpResult::error(
                StatusCode::NOT_FOUND,
                "replay_campaign_not_found",
                "Replay campaign not found",
                None,
            ));
        }
        Err(_) => return write_unversioned(OpResult::internal_error()),
    }

    let (campaign, detail) = match load_campaign_detail(pool, &ctx.org_id, &id).await {
        Ok(pair) => pair,
        Err(err) => return write_unversioned(err),
    };

    let audit_id = Uuid::new_v4().to_string();
    let actor = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let meta = json!({
        "cancelled": campaign.cancelled_count,
        "failed": campaign.failed_count,
        "replayed": campaign.replayed_count,
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor,
            action: "recovery.campaign.cancelled",
            target_type: Some("replay_campaign"),
            target_id: Some(&id),
            metadata: &meta,
        },
    )
    .await;

    write_unversioned(OpResult::ok(&detail))
}

/* ----------------------------- recovery playbooks ----------------------------- */

pub(crate) fn playbook_view(row: &RecoveryPlaybookRow) -> Value {
    json!({
        "activatedAt": row.activated_at.map(format_millis_utc),
        "approachLabel": row.approach_label,
        "createdAt": row.created_at.map(format_millis_utc),
        "id": row.id,
        "instructionsMarkdown": row.instructions_markdown,
        "lastValidatedAt": row.last_validated_at.map(format_millis_utc),
        "regressions": row.regressions,
        "retiredAt": row.retired_at.map(format_millis_utc),
        "signature": row.signature,
        "status": row.status,
        "successfulUses": row.successful_uses,
        "title": row.title,
        "updatedAt": row.updated_at.map(format_millis_utc),
        "version": row.version,
        "workflowId": row.workflow_id,
    })
}

#[derive(Deserialize)]
struct WorkflowIdSnapshot {
    #[serde(default)]
    id: String,
}

#[derive(Deserialize)]
struct DeadLetterNodeSnapshot {
    #[serde(default, rename = "type")]
    node_type: String,
    #[serde(default)]
    config: DeadLetterNodeConfig,
}

#[derive(Default, Deserialize)]
struct DeadLetterNodeConfig {
    #[serde(default)]
    tool: String,
}

pub async fn match_playbook(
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

    let pairs = query_pairs(&uri);
    let dead_letter_id = query_first(&pairs, "deadLetterId").unwrap_or("");
    if dead_letter_id.is_empty() {
        let mut details = Map::new();
        details.insert("field".to_owned(), json!("deadLetterId"));
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "dlq_field_required",
            "deadLetterId is required",
            Some(details),
        ));
    }

    let item = match db_extra::get_dead_letter_for_playbook(pool, &ctx.org_id, dead_letter_id).await
    {
        Ok(Some(row)) => row,
        Ok(None) => {
            return write_unversioned(OpResult::error(
                StatusCode::NOT_FOUND,
                "dlq_not_found",
                "DLQ entry not found",
                None,
            ));
        }
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };

    let workflow_id = item
        .workflow_json
        .as_ref()
        .and_then(|j| serde_json::from_str::<WorkflowIdSnapshot>(j.0.get()).ok())
        .map(|s| s.id)
        .unwrap_or_default();
    if workflow_id.is_empty() {
        return write_unversioned(OpResult::ok(&json!({ "playbook": Value::Null })));
    }

    let node = item
        .node_json
        .as_ref()
        .and_then(|j| serde_json::from_str::<DeadLetterNodeSnapshot>(j.0.get()).ok());
    let (node_type, tool_name) = match node {
        Some(n) => (n.node_type, n.config.tool),
        None => (String::new(), String::new()),
    };
    let error_raw = item.error_json.as_ref().map(|j| j.0.get());
    let failure_sig = signature::normalize_json(
        error_raw,
        SignatureContext {
            node_id: &item.node_id,
            node_type: &node_type,
            tool_name: &tool_name,
        },
    )
    .signature;

    match db_extra::find_matching_active_playbook(pool, &ctx.org_id, &workflow_id, &failure_sig)
        .await
    {
        Ok(Some(pb)) => write_unversioned(OpResult::ok(&json!({ "playbook": playbook_view(&pb) }))),
        Ok(None) => write_unversioned(OpResult::ok(&json!({ "playbook": Value::Null }))),
        Err(_) => write_unversioned(OpResult::internal_error()),
    }
}

pub async fn activate_playbook(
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

    let actor = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let playbook = match db_extra::activate_playbook(pool, &ctx.org_id, &id, actor).await {
        Ok(pb) => pb,
        Err(ActivatePlaybookError::NotFound) => {
            return write_unversioned(OpResult::error(
                StatusCode::NOT_FOUND,
                "recovery_playbook_not_found",
                "Recovery Playbook not found",
                None,
            ));
        }
        Err(ActivatePlaybookError::InvalidStatus | ActivatePlaybookError::Conflict) => {
            return write_unversioned(OpResult::error(
                StatusCode::CONFLICT,
                "recovery_playbook_invalid_status",
                "Recovery Playbook cannot transition from its current status",
                None,
            ));
        }
        Err(ActivatePlaybookError::Db(_)) => {
            return write_unversioned(OpResult::internal_error());
        }
    };

    let audit_id = Uuid::new_v4().to_string();
    let meta = json!({
        "signature": playbook.signature,
        "version": playbook.version,
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor,
            action: "recovery.playbook.activated",
            target_type: Some("recovery_playbook"),
            target_id: Some(&id),
            metadata: &meta,
        },
    )
    .await;

    write_unversioned(OpResult::ok(
        &json!({ "playbook": playbook_view(&playbook) }),
    ))
}

pub async fn retire_playbook(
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

    match db_extra::get_recovery_playbook(pool, &ctx.org_id, &id).await {
        Ok(Some(_)) => {}
        _ => {
            return write_unversioned(OpResult::error(
                StatusCode::NOT_FOUND,
                "recovery_playbook_not_found",
                "Recovery Playbook not found",
                None,
            ));
        }
    }

    let actor = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let Ok(retired) = db_extra::retire_recovery_playbook(pool, &ctx.org_id, &id, actor).await
    else {
        return write_unversioned(OpResult::internal_error());
    };

    let Ok(Some(playbook)) = db_extra::get_recovery_playbook(pool, &ctx.org_id, &id).await else {
        return write_unversioned(OpResult::error(
            StatusCode::NOT_FOUND,
            "recovery_playbook_not_found",
            "Recovery Playbook not found",
            None,
        ));
    };

    if retired > 0 {
        let audit_id = Uuid::new_v4().to_string();
        let meta = json!({
            "signature": playbook.signature,
            "version": playbook.version,
        });
        let _ = insert_audit_log_row(
            pool,
            NewAuditLog {
                id: &audit_id,
                org_id: &ctx.org_id,
                user_id: actor,
                action: "recovery.playbook.retired",
                target_type: Some("recovery_playbook"),
                target_id: Some(&id),
                metadata: &meta,
            },
        )
        .await;
    }

    write_unversioned(OpResult::ok(
        &json!({ "playbook": playbook_view(&playbook) }),
    ))
}

/* ----------------------------- evidence verify ----------------------------- */

async fn verify_evidence_core(state: &AppState, ctx: &AuthContext, body: Body) -> OpResult {
    let Some(signing_keys) = state.auth.as_ref().map(|a| a.signing_keys()) else {
        return OpResult::internal_error();
    };

    let bytes = match to_bytes(body, RECOVERY_EVIDENCE_VERIFY_MAX_BYTES).await {
        Ok(b) => b,
        Err(_) => {
            return OpResult::error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "server_request_failed",
                format!(
                    "Request body too large. Limit is {RECOVERY_EVIDENCE_VERIFY_MAX_BYTES} bytes"
                ),
                None,
            );
        }
    };

    let payload = match parse_strict_evidence_json(&bytes) {
        Ok(obj) => obj,
        Err(EvidenceJsonError::DuplicateKey) => {
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "recovery_evidence_invalid_body",
                "Evidence package JSON must not contain duplicate keys",
                None,
            );
        }
        Err(EvidenceJsonError::NotObject) => {
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "recovery_evidence_invalid_body",
                "Evidence package must be a JSON object",
                None,
            );
        }
        Err(_) => {
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "recovery_evidence_invalid_body",
                "Invalid evidence package JSON",
                None,
            );
        }
    };

    match verify_recovery_evidence(signing_keys, &ctx.org_id, &payload) {
        Ok(result) => OpResult::ok(&json!({
            "actualSha256": result.actual_sha256,
            "expectedSha256": result.expected_sha256,
            "hmacMatch": result.hmac_match,
            "sha256Match": result.sha256_match,
            "valid": result.valid,
        })),
        Err(_) => OpResult::internal_error(),
    }
}

pub async fn verify_evidence_unversioned(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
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
        EVIDENCE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    write_unversioned(verify_evidence_core(&state, &ctx, body).await)
}

pub async fn verify_evidence_v1(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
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
        EVIDENCE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    write_versioned(
        &request_id.0,
        verify_evidence_core(&state, &ctx, body).await,
    )
}
