use std::collections::HashSet;

use axum::body::{Body, to_bytes};
use axum::extract::{Extension, Path, State};
use axum::http::header::{self, HeaderValue};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use chrono::{Duration, Utc};
use janusly_core::evidence::{
    DEFAULT_EVIDENCE_AUDIT_TRAIL_LIMIT, MAX_EVIDENCE_TRAIL_BYTES, earliest_evidence_rows,
    fit_evidence_trail, safe_failure_signature, scrub_evidence_metadata, scrub_evidence_text,
    scrub_evidence_value, scrub_failure_text, scrub_stored_signature, seal_recovery_evidence_value,
};
use janusly_core::rbac::{Mode, Role};
use janusly_core::reports::{
    ActionSurface, BriefRecoveryCaseInput, MAX_BRIEF_SOURCE_ROWS, OperationsBrief, RankedAction,
    RunExplainAudit, RunExplainEvent, RunExplainNode, RunExplainRun,
    build_recovery_validation_markdown, build_run_explain_report, cluster_action,
    dead_letter_action, dedupe_sorted_warnings, project_allowed_actions, rank_actions,
    recovery_case_actions, recovery_validation_filename, render_evidence_markdown,
    render_value_dashboard_markdown, report_attachment_name, run_approval_action,
};
use janusly_core::signature::{self, FailureCluster, FailureSample, SignatureContext};
use janusly_core::wire::{format_millis_utc, format_rfc3339_nano};
use janusly_db::credentials::{NewAuditLog, insert_audit_log_row};
use janusly_db::recovery as db_rec;
use janusly_db::reports as db_reports;
use janusly_db::runs as db_runs;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use url::Url;
use uuid::Uuid;

use crate::auth::{AuthContext, RouteGate};
use crate::exec_scope::ExecScope;
use crate::integration_tools::execute_integration_tool;
use crate::ratelimit::RateLimitOptions;
use crate::response::{OpResult, write_unversioned, write_versioned};
use crate::routes::recovery::{recovery_item_view, recovery_metrics_value};
use crate::routes::recovery_extra::query_recovery_validation;
use crate::routes::{authenticate_and_gate, query_first, query_pairs};
use crate::{AppState, RequestId};

const REPORTS_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("reports.read"),
};
const REPORTS_DELIVER_GATE: RouteGate = RouteGate {
    role: Some(Role::Editor),
    permission: Some("reports.deliver"),
};
const REPORTS_DELIVER_RATE_LIMIT_PER_MIN: i32 = 60;
const REPORT_SLACK_TEXT_MAX: usize = 3000;
const MAX_DELIVER_BODY_BYTES: usize = 1 << 20;
const EVIDENCE_GATE: RouteGate = RouteGate {
    role: Some(Role::Editor),
    permission: Some("recovery.read"),
};
const VIEWER_ONLY_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: None,
};

const EXPOSE_DISPOSITION: &str = "Content-Disposition, X-Request-Id";
const EXPOSE_EVIDENCE: &str = "Content-Disposition, X-Request-Id, X-Janusly-Evidence-Digest";

/* ----------------------------- run explain ----------------------------- */

#[derive(Deserialize)]
struct NodeStateType {
    #[serde(default, rename = "nodeType")]
    node_type: String,
}

#[derive(Deserialize)]
struct NodeConfigTool {
    #[serde(default, rename = "type")]
    node_type: String,
    #[serde(default)]
    config: NodeToolInner,
}

#[derive(Default, Deserialize)]
struct NodeToolInner {
    #[serde(default)]
    tool: String,
}

#[derive(Deserialize)]
struct ErrorMessageOnly {
    #[serde(default)]
    message: String,
}

pub(crate) async fn resolve_run_explain(
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
) -> Result<Option<(Value, String)>, sqlx::Error> {
    let Some(run) = db_runs::get_run(pool, run_id, org_id).await? else {
        return Ok(None);
    };
    let node_rows = db_reports::list_run_nodes_by_run_for_org(pool, run_id, org_id).await?;
    let mut nodes = Vec::with_capacity(node_rows.len());
    for row in node_rows {
        let node_type = row
            .state_json
            .as_ref()
            .and_then(|j| serde_json::from_str::<NodeStateType>(j.0.get()).ok())
            .map(|s| s.node_type)
            .unwrap_or_default();
        let error_json = row.error_json.as_ref().map(|j| j.0.get().to_owned());
        let (safe_error_json, safe_signature) = if row.status == "failed"
            && let Some(raw) = error_json.as_deref()
            && !raw.is_empty()
        {
            let scrubbed = scrub_failure_text(Some(raw));
            let sig = safe_failure_signature(
                Some(raw),
                SignatureContext {
                    node_id: &row.node_id,
                    node_type: &node_type,
                    tool_name: "",
                },
            );
            (scrubbed, sig)
        } else {
            (None, String::new())
        };
        nodes.push(RunExplainNode {
            node_id: row.node_id,
            status: row.status,
            attempts: row.attempts.unwrap_or(0),
            started_at: row.started_at,
            finished_at: row.finished_at,
            node_type,
            error_json,
            safe_error_json,
            safe_signature,
        });
    }

    let far_future = Utc::now() + Duration::hours(24);
    let event_rows =
        db_reports::list_run_events_for_org(pool, run_id, org_id, far_future, "\u{FFFD}", 200)
            .await?;
    let events: Vec<RunExplainEvent> = event_rows
        .into_iter()
        .map(|row| RunExplainEvent {
            node_id: row.node_id.unwrap_or_default(),
            event_type: row.event_type,
            created_at: row.created_at,
        })
        .collect();

    let audit_row = db_reports::find_latest_patch_audit_for_run(pool, org_id, run_id).await?;
    let audit_snapshot = audit_row.map(|row| RunExplainAudit {
        created_at: row.created_at,
        metadata: row.metadata.map(|j| j.0.get().to_owned()),
    });

    let explain_run = RunExplainRun {
        id: run.id,
        status: run.status,
        workflow_version_id: run.workflow_version_id,
        parent_run_id: run.parent_run_id.unwrap_or_default(),
        replay_mode: run.replay_mode.unwrap_or_default(),
        validation_evidence_level: run.validation_evidence_level.unwrap_or_default(),
        created_at: run.created_at,
    };

    let (report, markdown) = build_run_explain_report(
        &explain_run,
        &nodes,
        &events,
        audit_snapshot.as_ref(),
        Utc::now(),
    );
    Ok(Some((report, markdown)))
}

fn attachment_response(
    content_type: &'static str,
    disposition: String,
    expose_headers: &'static str,
    extra_digest: Option<String>,
    body: Vec<u8>,
) -> Response<Body> {
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, HeaderValue::from_static(content_type))
        .header(header::CONTENT_DISPOSITION, disposition)
        .header(
            header::ACCESS_CONTROL_EXPOSE_HEADERS,
            HeaderValue::from_static(expose_headers),
        );
    if let Some(digest) = extra_digest {
        builder = builder.header("x-janusly-evidence-digest", digest);
    }
    builder
        .body(Body::from(body))
        .expect("attachment response must build")
}

pub async fn get_run_explain(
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

    let pairs = query_pairs(&uri);
    let run_id = query_first(&pairs, "runId").unwrap_or("");
    let format_raw = query_first(&pairs, "format").unwrap_or("");
    let format = if format_raw.is_empty() {
        "markdown".to_owned()
    } else {
        format_raw.to_ascii_lowercase()
    };

    if run_id.is_empty() {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "reports_run_id_required",
            "runId is required",
            None,
        ));
    }
    if format != "markdown" && format != "json" {
        let mut details = Map::new();
        details.insert("format".to_owned(), json!(format));
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "reports_unknown_format",
            "Unknown format. Use \"markdown\" or \"json\".",
            Some(details),
        ));
    }

    let Ok(Some((report, markdown))) = resolve_run_explain(pool, &ctx.org_id, run_id).await else {
        return write_unversioned(OpResult::error(
            StatusCode::NOT_FOUND,
            "reports_run_not_found",
            "Run not found",
            None,
        ));
    };

    let audit_id = Uuid::new_v4().to_string();
    let actor = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let meta = json!({ "format": format });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor,
            action: "report.run_explain.exported",
            target_type: Some("run"),
            target_id: Some(run_id),
            metadata: &meta,
        },
    )
    .await;

    let status = report["summary"]["status"].as_str().unwrap_or("");
    let filename = report_attachment_name("run-explain", run_id, status, &format);
    let disposition = format!("attachment; filename=\"{filename}\"");
    if format == "json" {
        let mut bytes = serde_json::to_vec(&report).unwrap_or_default();
        bytes.push(b'\n');
        return attachment_response(
            "application/json",
            disposition,
            EXPOSE_DISPOSITION,
            None,
            bytes,
        );
    }
    attachment_response(
        "text/markdown; charset=utf-8",
        disposition,
        EXPOSE_DISPOSITION,
        None,
        markdown.into_bytes(),
    )
}

/* --------------------- recovery validation report --------------------- */

fn parse_window_days_sscan(uri: &Uri) -> i32 {
    let pairs = query_pairs(uri);
    let mut window_days = 30_i32;
    if let Some(raw) = query_first(&pairs, "windowDays")
        && !raw.is_empty()
    {
        let trimmed = raw.trim_start();
        let bytes = trimmed.as_bytes();
        let mut end = 0;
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

pub async fn get_recovery_validation_report(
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

    let pairs = query_pairs(&uri);
    let format_raw = query_first(&pairs, "format").unwrap_or("");
    let format = if format_raw.is_empty() {
        "markdown".to_owned()
    } else {
        format_raw.to_ascii_lowercase()
    };
    if format != "markdown" && format != "json" {
        let mut details = Map::new();
        details.insert("format".to_owned(), json!(format));
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "reports_unknown_format",
            "Unknown format. Use \"markdown\" or \"json\".",
            Some(details),
        ));
    }

    let window_days = parse_window_days_sscan(&uri);
    let Ok(report) = query_recovery_validation(pool, &ctx.org_id, window_days, Utc::now()).await
    else {
        return write_unversioned(OpResult::internal_error());
    };

    let audit_id = Uuid::new_v4().to_string();
    let actor = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let meta = json!({
        "drills": report.totals.drills,
        "format": format,
        "sampleCapped": report.sample_capped,
        "windowDays": report.window_days,
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor,
            action: "report.recovery_validation.exported",
            target_type: Some("org"),
            target_id: Some(&ctx.org_id),
            metadata: &meta,
        },
    )
    .await;

    let filename = recovery_validation_filename(&ctx.org_id, &report, &format);
    let disposition = format!("attachment; filename=\"{filename}\"; filename*=UTF-8''{filename}");
    if format == "json" {
        let payload = json!({
            "report": report,
            "scope": {
                "evidence": "controlled_recovery_drills",
                "limitations": ["external_partner_count", "setup_time", "willingness_to_pay"],
                "orgId": ctx.org_id,
            },
        });
        let mut bytes = serde_json::to_vec(&payload).unwrap_or_default();
        bytes.push(b'\n');
        return attachment_response(
            "application/json",
            disposition,
            EXPOSE_DISPOSITION,
            None,
            bytes,
        );
    }

    let md = build_recovery_validation_markdown(&ctx.org_id, &report);
    attachment_response(
        "text/markdown; charset=utf-8",
        disposition,
        EXPOSE_DISPOSITION,
        None,
        md.into_bytes(),
    )
}

/* ----------------------- value dashboard report ----------------------- */

pub async fn get_value_dashboard_report(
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

    let pairs = query_pairs(&uri);
    let format_raw = query_first(&pairs, "format").unwrap_or("");
    let format = if format_raw.is_empty() {
        "markdown".to_owned()
    } else {
        format_raw.to_ascii_lowercase()
    };
    if format != "markdown" && format != "json" {
        let mut details = Map::new();
        details.insert("format".to_owned(), json!(format));
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_format",
            "Unknown format. Use \"markdown\" or \"json\".",
            Some(details),
        ));
    }

    let mut window_days = 30_i32;
    if let Some(raw) = query_first(&pairs, "windowDays")
        && let Ok(parsed) = raw.parse::<i32>()
    {
        window_days = parsed.clamp(1, 90);
    }

    let Ok(metrics) = recovery_metrics_value(pool, &ctx.org_id, window_days).await else {
        return write_unversioned(OpResult::internal_error());
    };

    let audit_id = Uuid::new_v4().to_string();
    let actor = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let meta = json!({
        "format": format,
        "windowDays": window_days,
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor,
            action: "report.value_dashboard.exported",
            target_type: Some("org"),
            target_id: Some(&ctx.org_id),
            metadata: &meta,
        },
    )
    .await;

    let filename = report_attachment_name(
        "value-dashboard",
        &ctx.org_id,
        &format!("{window_days}d"),
        &format,
    );
    let disposition = format!("attachment; filename=\"{filename}\"");
    if format == "json" {
        let payload = json!({
            "metrics": metrics,
            "windowDays": window_days,
        });
        let mut bytes = serde_json::to_vec(&payload).unwrap_or_default();
        bytes.push(b'\n');
        return attachment_response(
            "application/json",
            disposition,
            EXPOSE_DISPOSITION,
            None,
            bytes,
        );
    }

    let md = render_value_dashboard_markdown(window_days, &metrics);
    attachment_response(
        "text/markdown; charset=utf-8",
        disposition,
        EXPOSE_DISPOSITION,
        None,
        md.into_bytes(),
    )
}

/* --------------------- incident evidence export --------------------- */

pub async fn post_recovery_evidence(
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
        EVIDENCE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(auth) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    let pool = auth.pool();
    let signing_keys = auth.signing_keys();

    let pairs = query_pairs(&uri);
    let format_raw = query_first(&pairs, "format").unwrap_or("");
    let format = if format_raw.is_empty() {
        "json".to_owned()
    } else {
        format_raw.to_ascii_lowercase()
    };
    if format != "markdown" && format != "json" {
        let mut details = Map::new();
        details.insert("format".to_owned(), json!(format));
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "recovery_evidence_unknown_format",
            "Unknown format. Use \"markdown\" or \"json\".",
            Some(details),
        ));
    }

    let item = match db_rec::get_recovery_item_by_id(pool, &ctx.org_id, &id).await {
        Ok(Some(row)) => row,
        Ok(None) => {
            return write_unversioned(OpResult::error(
                StatusCode::NOT_FOUND,
                "recovery_item_not_found",
                "not found",
                None,
            ));
        }
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };

    let mut incident = recovery_item_view(&item);
    if let Some(obj) = incident.as_object_mut() {
        let comments_raw = Some(item.comments.0.get());
        obj.insert("comments".to_owned(), scrub_evidence_metadata(comments_raw));
        if let Some(rr) = obj.get("resolutionReason").cloned() {
            obj.insert("resolutionReason".to_owned(), scrub_evidence_value(&rr));
        }
        if let Some(sig) = item.error_signature.as_deref() {
            obj.insert(
                "errorSignature".to_owned(),
                Value::String(scrub_stored_signature(sig)),
            );
        }
    }

    let mut targets = vec![id.clone(), item.dead_letter_id.clone()];
    let mut run_id = String::new();
    let dead_letter_block: Value =
        match db_reports::get_dead_letter_for_evidence(pool, &ctx.org_id, &item.dead_letter_id)
            .await
        {
            Ok(Some(dl)) => {
                run_id = dl.run_id.clone();
                targets.push(dl.run_id.clone());
                let msg = dl
                    .error_json
                    .as_ref()
                    .and_then(|j| serde_json::from_str::<ErrorMessageOnly>(j.0.get()).ok())
                    .map(|e| e.message)
                    .unwrap_or_default();
                let node_meta = dl
                    .node_json
                    .as_ref()
                    .and_then(|j| serde_json::from_str::<NodeConfigTool>(j.0.get()).ok());
                let (node_type, tool_name) = match node_meta {
                    Some(n) => (n.node_type, n.config.tool),
                    None => (String::new(), String::new()),
                };
                let sig = safe_failure_signature(
                    dl.error_json.as_ref().map(|j| j.0.get()),
                    SignatureContext {
                        node_id: &dl.node_id,
                        node_type: &node_type,
                        tool_name: &tool_name,
                    },
                );
                json!({
                    "attempt": dl.attempt,
                    "createdAt": dl.created_at.map(format_millis_utc),
                    "errorSummary": scrub_evidence_text(&msg),
                    "id": dl.id,
                    "nodeId": dl.node_id,
                    "runId": dl.run_id,
                    "signature": sig,
                    "status": dl.status,
                })
            }
            Ok(None) => Value::Null,
            Err(_) => return write_unversioned(OpResult::internal_error()),
        };

    let run_report: Value = if !run_id.is_empty() {
        match resolve_run_explain(pool, &ctx.org_id, &run_id).await {
            Ok(Some((rep, _))) => rep,
            Ok(None) => Value::Null,
            Err(_) => return write_unversioned(OpResult::internal_error()),
        }
    } else {
        Value::Null
    };

    let validation_block: Value = if !run_id.is_empty() {
        match db_reports::find_latest_validation_run_for_parent(pool, &ctx.org_id, &run_id).await {
            Ok(Some(val)) => json!({
                "createdAt": val.created_at.map(format_millis_utc),
                "evidenceLevel": val.validation_evidence_level.unwrap_or_default(),
                "runId": val.id,
                "status": val.status,
            }),
            Ok(None) => Value::Null,
            Err(_) => return write_unversioned(OpResult::internal_error()),
        }
    } else {
        Value::Null
    };

    let limit = DEFAULT_EVIDENCE_AUDIT_TRAIL_LIMIT;
    let Ok((audit_rows, audit_total)) = db_reports::load_evidence_audit_trail(
        pool,
        &ctx.org_id,
        &targets,
        earliest_evidence_rows(limit),
        limit / 2,
    )
    .await
    else {
        return write_unversioned(OpResult::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "recovery_evidence_audit_unavailable",
            "Failed to load incident audit trail",
            None,
        ));
    };

    let raw_trail: Vec<Value> = audit_rows
        .iter()
        .map(|row| {
            json!({
                "action": row.action,
                "actor": row.user_id,
                "at": row.created_at.map(format_millis_utc),
                "metadata": scrub_evidence_metadata(row.metadata.as_ref().map(|j| j.0.get())),
                "targetId": row.target_id,
                "targetType": row.target_type,
            })
        })
        .collect();
    let total_count = (audit_total.max(0) as usize).max(raw_trail.len());
    let trail = fit_evidence_trail(raw_trail, MAX_EVIDENCE_TRAIL_BYTES);
    let truncated = trail.len() < total_count;
    let gap_after: Value = if truncated {
        json!(earliest_evidence_rows(trail.len() as i32))
    } else {
        Value::Null
    };

    let mut report = json!({
        "auditTrail": trail,
        "auditTrailGapAfter": gap_after,
        "auditTrailTotal": total_count,
        "auditTrailTruncated": truncated,
        "deadLetter": dead_letter_block,
        "generatedAt": format_millis_utc(Utc::now()),
        "incident": incident,
        "originalRun": run_report,
        "validationRun": validation_block,
    });

    let Ok(seal) = seal_recovery_evidence_value(signing_keys, &ctx.org_id, &report) else {
        return write_unversioned(OpResult::internal_error());
    };
    if let Some(obj) = report.as_object_mut() {
        obj.insert(
            "integrity".to_owned(),
            json!({
                "algorithm": seal.algorithm,
                "hmacSha256": seal.hmac_sha256,
                "sha256": seal.sha256,
            }),
        );
    }

    let audit_id = Uuid::new_v4().to_string();
    let actor = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let meta = json!({
        "auditRowCount": report["auditTrail"].as_array().map(Vec::len).unwrap_or(0),
        "auditTrailTotal": total_count,
        "auditTrailTruncated": truncated,
        "deadLetterId": item.dead_letter_id,
        "digest": seal.sha256,
        "format": format,
        "runId": run_id,
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor,
            action: "report.evidence.exported",
            target_type: Some("recovery-item"),
            target_id: Some(&id),
            metadata: &meta,
        },
    )
    .await;

    let filename = report_attachment_name(
        "evidence",
        &id,
        &format!("evidence-{}", item.status),
        &format,
    );
    let disposition = format!("attachment; filename=\"{filename}\"");
    let digest_hdr = format!("sha256={}", seal.sha256);
    if format == "json" {
        let mut bytes = serde_json::to_vec(&report).unwrap_or_default();
        bytes.push(b'\n');
        return attachment_response(
            "application/json",
            disposition,
            EXPOSE_EVIDENCE,
            Some(digest_hdr),
            bytes,
        );
    }

    let md = render_evidence_markdown(&report);
    attachment_response(
        "text/markdown; charset=utf-8",
        disposition,
        EXPOSE_EVIDENCE,
        Some(digest_hdr),
        md.into_bytes(),
    )
}

/* ------------------------- operations brief ------------------------- */

#[derive(Deserialize)]
struct SampleInputEnvelope {
    #[serde(default)]
    workflow: SampleInputWorkflow,
}

#[derive(Default, Deserialize)]
struct SampleInputWorkflow {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    nodes: Vec<SampleInputNode>,
}

#[derive(Deserialize)]
struct SampleInputNode {
    #[serde(default)]
    id: String,
    #[serde(default, rename = "type")]
    node_type: String,
    #[serde(default)]
    config: NodeToolInner,
}

fn enrich_sample_from_input(sample: &mut FailureSample, input_json: Option<&str>) {
    let Some(raw) = input_json else {
        return;
    };
    let Ok(env) = serde_json::from_str::<SampleInputEnvelope>(raw) else {
        return;
    };
    sample.workflow_id = env.workflow.id;
    sample.workflow_name = env.workflow.name;
    for node in env.workflow.nodes {
        if node.id == sample.node_id {
            sample.node_type = node.node_type;
            sample.tool_name = node.config.tool;
            return;
        }
    }
}

async fn load_brief_failure_clusters(
    pool: &PgPool,
    org_id: &str,
    now: chrono::DateTime<Utc>,
    include_dlq: bool,
    include_nodes: bool,
    include_recurrence: bool,
) -> (Vec<FailureCluster>, Vec<String>) {
    if !include_dlq && !include_nodes {
        return (Vec::new(), Vec::new());
    }
    let since = now - Duration::days(30);
    let dead_letters = if include_dlq {
        match db_rec::list_dead_letter_failure_samples(pool, org_id, since).await {
            Ok(rows) => rows,
            Err(_) => return (Vec::new(), vec!["failure_clusters_unavailable".to_owned()]),
        }
    } else {
        Vec::new()
    };
    let failed_nodes = if include_nodes {
        match db_rec::list_failed_run_node_samples(pool, org_id, since).await {
            Ok(rows) => rows,
            Err(_) => return (Vec::new(), vec!["failure_clusters_unavailable".to_owned()]),
        }
    } else {
        Vec::new()
    };
    let mut recurred = HashSet::new();
    if include_recurrence {
        match db_rec::query_recurred_cluster_signatures(pool, org_id, since).await {
            Ok(sigs) => {
                for s in sigs {
                    recurred.insert(s);
                }
            }
            Err(_) => {
                return (
                    Vec::new(),
                    vec!["failure_recurrence_unavailable".to_owned()],
                );
            }
        }
    }

    let mut samples = Vec::with_capacity(dead_letters.len() + failed_nodes.len());
    for row in dead_letters {
        let mut sample = FailureSample {
            source: "dead_letter",
            id: row.id,
            run_id: row.run_id,
            node_id: row.node_id,
            node_type: String::new(),
            tool_name: String::new(),
            workflow_id: String::new(),
            workflow_name: String::new(),
            error_json: row.error_json.map(|j| j.0.get().to_owned()),
            created_at: row
                .created_at
                .unwrap_or(chrono::DateTime::<Utc>::UNIX_EPOCH),
        };
        enrich_sample_from_input(&mut sample, row.input_json.as_ref().map(|j| j.0.get()));
        samples.push(sample);
    }
    for row in failed_nodes {
        let mut sample = FailureSample {
            source: "failed_run_node",
            id: format!("{}:{}", row.run_id, row.node_id),
            run_id: row.run_id,
            node_id: row.node_id,
            node_type: String::new(),
            tool_name: String::new(),
            workflow_id: String::new(),
            workflow_name: String::new(),
            error_json: row.error_json.map(|j| j.0.get().to_owned()),
            created_at: row
                .finished_at
                .unwrap_or(chrono::DateTime::<Utc>::UNIX_EPOCH),
        };
        enrich_sample_from_input(&mut sample, row.input_json.as_ref().map(|j| j.0.get()));
        samples.push(sample);
    }

    let mut clusters = signature::cluster_failure_samples(samples);
    for cluster in &mut clusters {
        cluster.recurred_after_recovery = recurred.contains(&cluster.signature);
    }
    (clusters, Vec::new())
}

async fn resolve_effective_permissions(
    state: &AppState,
    ctx: &AuthContext,
) -> Result<HashSet<String>, OpResult> {
    let Some(auth) = state.auth.as_ref() else {
        return Err(OpResult::internal_error());
    };
    let resolved = auth
        .resolve_role_from_membership(&ctx.org_id, &ctx.membership_role, ctx.mode)
        .await
        .map_err(|_| OpResult::internal_error())?;
    auth.effective_permissions(&ctx.org_id, resolved.as_ref())
        .await
        .map_err(|_| OpResult::internal_error())
}

pub async fn get_operations_brief(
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
        VIEWER_ONLY_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_versioned(&request_id.0, OpResult::internal_error());
    };

    let permissions = match resolve_effective_permissions(&state, &ctx).await {
        Ok(p) => p,
        Err(err) => return write_versioned(&request_id.0, err),
    };

    let brief = build_operations_brief(
        pool,
        &ctx.org_id,
        &permissions,
        ctx.mode != Mode::ServiceToken,
        ActionSurface::Api,
    )
    .await;
    write_versioned(&request_id.0, OpResult::ok(&brief))
}

pub(crate) async fn build_operations_brief(
    pool: &PgPool,
    org_id: &str,
    permissions: &HashSet<String>,
    human_approval: bool,
    surface: ActionSurface,
) -> OperationsBrief {
    let now = Utc::now();
    let mut warnings: Vec<String> = Vec::new();
    let mut candidates: Vec<RankedAction> = Vec::new();

    if permissions.contains("recovery.read") {
        let since = now - Duration::days(30);
        match db_reports::list_operator_brief_recovery_cases(
            pool,
            org_id,
            since,
            MAX_BRIEF_SOURCE_ROWS,
        )
        .await
        {
            Ok(rows) => {
                let inputs: Vec<BriefRecoveryCaseInput> = rows
                    .into_iter()
                    .map(|r| BriefRecoveryCaseInput {
                        id: r.id,
                        run_id: r.run_id,
                        workflow_id: r.workflow_id,
                        detector_id: r.detector_id,
                        detector_kind: r.detector_kind,
                        action: r.action,
                        state: r.state,
                        created_at: r.created_at,
                        updated_at: r.updated_at,
                    })
                    .collect();
                candidates.extend(recovery_case_actions(
                    &inputs,
                    permissions,
                    now,
                    human_approval,
                ));
            }
            Err(_) => warnings.push("recovery_cases_unavailable".to_owned()),
        }
    }

    if permissions.contains("runs.read") {
        match db_reports::list_pending_brief_approvals(pool, org_id).await {
            Ok(rows) => {
                for row in rows {
                    candidates.push(run_approval_action(
                        &row.run_id,
                        &row.node_id,
                        &row.workflow_id,
                        row.created_at,
                        permissions,
                    ));
                }
            }
            Err(_) => warnings.push("run_approvals_unavailable".to_owned()),
        }
    }

    let (clusters, cluster_warnings) = load_brief_failure_clusters(
        pool,
        org_id,
        now,
        permissions.contains("dlq.read"),
        permissions.contains("runs.read"),
        permissions.contains("recovery.read"),
    )
    .await;
    warnings.extend(cluster_warnings);

    let mut cluster_dlq_ids: HashSet<String> = HashSet::new();
    for cluster in &clusters {
        if cluster.frequency < 2 {
            continue;
        }
        candidates.push(cluster_action(cluster, permissions));
        for sample in &cluster.samples {
            if sample.source == "dead_letter" {
                cluster_dlq_ids.insert(sample.id.clone());
            }
        }
    }

    if permissions.contains("dlq.read") {
        match db_reports::list_open_dead_letter_summaries(pool, org_id, MAX_BRIEF_SOURCE_ROWS).await
        {
            Ok(rows) => {
                for row in rows {
                    if cluster_dlq_ids.contains(&row.id) {
                        continue;
                    }
                    candidates.push(dead_letter_action(
                        &row.id,
                        &row.run_id,
                        &row.status,
                        row.created_at,
                        permissions,
                    ));
                }
            }
            Err(_) => warnings.push("dead_letters_unavailable".to_owned()),
        }
    }

    let mut actions = rank_actions(candidates);
    for action in &mut actions {
        let taken = std::mem::take(&mut action.allowed_actions);
        action.allowed_actions = project_allowed_actions(surface, taken);
    }

    OperationsBrief {
        version: "1".to_owned(),
        generated_at: format_rfc3339_nano(now),
        actions,
        warnings: dedupe_sorted_warnings(warnings),
    }
}

/* --------------------- Run Explain Delivery ------------------------------- */

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReportDeliveryDestination {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    credential_name: String,
    #[serde(default)]
    owner: String,
    #[serde(default)]
    repo: String,
    #[serde(default)]
    labels: Vec<String>,
    #[serde(default)]
    url: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReportDeliveryRequest {
    #[serde(default)]
    run_id: String,
    #[serde(default)]
    destination: ReportDeliveryDestination,
}

fn validate_report_delivery_request(body: &ReportDeliveryRequest) -> Option<&'static str> {
    if body.run_id.trim().is_empty() {
        return Some("runId is required");
    }
    let dest = &body.destination;
    if !matches!(dest.kind.as_str(), "slack" | "github" | "webhook") {
        return Some("destination.kind must be slack, github, or webhook");
    }
    if dest.credential_name.trim().is_empty() {
        return Some("destination.credentialName is required");
    }
    if dest.kind == "github" {
        if dest.owner.trim().is_empty() {
            return Some("destination.owner is required for github destination");
        }
        if dest.repo.trim().is_empty() {
            return Some("destination.repo is required for github destination");
        }
        if dest.labels.len() > 10 {
            return Some("destination.labels must contain at most 10 labels");
        }
        if dest.labels.iter().any(|l| l.trim().is_empty()) {
            return Some("destination.labels must not contain empty labels");
        }
    }
    if dest.kind == "webhook" {
        let Ok(parsed) = Url::parse(&dest.url) else {
            return Some("destination.url must be an absolute http(s) URL");
        };
        if parsed.host_str().is_none_or(str::is_empty)
            || !matches!(parsed.scheme(), "http" | "https")
        {
            return Some("destination.url must be an absolute http(s) URL");
        }
    }
    None
}

fn build_run_explain_slack_text(report: &Value, workflow_name: &str, run_id: &str) -> String {
    let status = report
        .get("summary")
        .and_then(|s| s.get("status"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let wf_name = if workflow_name.is_empty() {
        "(ad-hoc workflow)"
    } else {
        workflow_name
    };
    let short_id = if run_id.len() > 8 {
        &run_id[..8]
    } else {
        run_id
    };
    let mut lines = vec![format!(
        "*Janusly run explain: {wf_name} – {status} – {short_id}*"
    )];
    if let Some(root) = report.get("rootCause").and_then(Value::as_object) {
        let sig = root.get("signature").and_then(Value::as_str).unwrap_or("");
        let cat = root.get("category").and_then(Value::as_str).unwrap_or("");
        lines.push(format!("Root cause: {sig} ({cat})"));
    }
    if let Some(failed) = report.get("failedNode").and_then(Value::as_object) {
        let nid = failed.get("nodeId").and_then(Value::as_str).unwrap_or("");
        let sum = failed
            .get("errorSummary")
            .and_then(Value::as_str)
            .unwrap_or("");
        lines.push(format!("Failed node: {nid} — {sum}"));
    }
    if let Some(next) = report
        .get("nextAction")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        lines.push(format!("Next action: {next}"));
    }
    if let Ok(public_base) = std::env::var("JANUSLY_PUBLIC_APP_URL") {
        let trimmed = public_base.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            let esc: String = url::form_urlencoded::byte_serialize(run_id.as_bytes()).collect();
            lines.push(format!(
                "Full report: {trimmed}/reports/run-explain?runId={esc}"
            ));
        }
    }
    let text = lines.join("\n");
    if text.len() > REPORT_SLACK_TEXT_MAX {
        let mut cut = REPORT_SLACK_TEXT_MAX - 3;
        while cut > 0 && !text.is_char_boundary(cut) {
            cut -= 1;
        }
        format!("{}…", &text[..cut])
    } else {
        text
    }
}

fn build_run_explain_github_title(workflow_name: &str, run_status: &str, run_id: &str) -> String {
    let wf_name = if workflow_name.is_empty() {
        "(ad-hoc workflow)"
    } else {
        workflow_name
    };
    let short_id = if run_id.len() > 8 {
        &run_id[..8]
    } else {
        run_id
    };
    format!("Janusly run explain: {wf_name} – {run_status} ({short_id})")
}

pub async fn deliver_run_explain(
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
        REPORTS_DELIVER_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    let Ok(bytes) = to_bytes(body, MAX_DELIVER_BODY_BYTES).await else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "reports_invalid_request",
            "Invalid request: body",
            None,
        ));
    };
    let Ok(parsed) = serde_json::from_slice::<ReportDeliveryRequest>(&bytes) else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "reports_invalid_request",
            "Invalid request: body",
            None,
        ));
    };
    if let Some(msg) = validate_report_delivery_request(&parsed) {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "reports_invalid_request",
            format!("Invalid request: {msg}"),
            None,
        ));
    }

    let dest = &parsed.destination;
    let audit_format = if dest.kind == "webhook" {
        "json"
    } else {
        "markdown"
    };
    let write_delivery_audit = |mut meta: Map<String, Value>| {
        let pool = pool.clone();
        let org_id = ctx.org_id.clone();
        let user_id = ctx.user_id.clone();
        let run_id = parsed.run_id.clone();
        let kind = dest.kind.clone();
        let cred_name = dest.credential_name.clone();
        async move {
            meta.insert("destination".to_owned(), json!(kind));
            meta.insert("format".to_owned(), json!(audit_format));
            meta.insert("runId".to_owned(), json!(run_id));
            meta.insert("credentialName".to_owned(), json!(cred_name));
            let audit_id = Uuid::new_v4().to_string();
            let actor = (!user_id.is_empty()).then_some(user_id.as_str());
            let _ = insert_audit_log_row(
                &pool,
                NewAuditLog {
                    id: &audit_id,
                    org_id: &org_id,
                    user_id: actor,
                    action: "report.run_explain.delivered",
                    target_type: Some("run"),
                    target_id: Some(&run_id),
                    metadata: &Value::Object(meta),
                },
            )
            .await;
        }
    };

    if let Some(limiter) = state.limiter.as_ref()
        && let Err(err) = limiter
            .enforce(
                &ctx.org_id,
                RateLimitOptions {
                    name: "reports.deliver",
                    max: REPORTS_DELIVER_RATE_LIMIT_PER_MIN,
                    window: std::time::Duration::from_secs(60),
                },
            )
            .await
    {
        let mut meta = Map::new();
        meta.insert("ok".to_owned(), json!(false));
        meta.insert("error".to_owned(), json!("rate_limit_exceeded"));
        meta.insert("latencyMs".to_owned(), json!(0));
        meta.insert("workflowId".to_owned(), Value::Null);
        meta.insert("workflowName".to_owned(), Value::Null);
        meta.insert("runStatus".to_owned(), Value::Null);
        write_delivery_audit(meta).await;
        return write_unversioned(OpResult::error(
            StatusCode::TOO_MANY_REQUESTS,
            "reports_rate_limit_exceeded",
            err.to_string(),
            None,
        ));
    }

    let run = match db_runs::get_run(pool, &parsed.run_id, &ctx.org_id).await {
        Ok(Some(r)) => r,
        _ => {
            return write_unversioned(OpResult::error(
                StatusCode::NOT_FOUND,
                "reports_run_not_found",
                "Run not found",
                None,
            ));
        }
    };
    let (report, markdown) = match resolve_run_explain(pool, &ctx.org_id, &parsed.run_id).await {
        Ok(Some(pair)) => pair,
        _ => {
            return write_unversioned(OpResult::error(
                StatusCode::NOT_FOUND,
                "reports_run_not_found",
                "Run not found",
                None,
            ));
        }
    };

    let mut wf_id = String::new();
    let mut wf_name = String::new();
    if let Some(raw) = run.input_json.as_ref()
        && let Ok(val) = serde_json::from_str::<Value>(raw.0.get())
        && let Some(wf) = val.get("workflow").and_then(Value::as_object)
    {
        if let Some(id) = wf.get("id").and_then(Value::as_str) {
            wf_id = id.to_owned();
        }
        if let Some(name) = wf.get("name").and_then(Value::as_str) {
            wf_name = name.to_owned();
        }
    }

    let (tool_name, tool_input) = match dest.kind.as_str() {
        "github" => {
            let mut input = Map::new();
            input.insert("credential".to_owned(), json!(dest.credential_name));
            input.insert("owner".to_owned(), json!(dest.owner));
            input.insert("repo".to_owned(), json!(dest.repo));
            input.insert(
                "title".to_owned(),
                json!(build_run_explain_github_title(
                    &wf_name,
                    &run.status,
                    &parsed.run_id
                )),
            );
            input.insert("body".to_owned(), json!(markdown));
            if !dest.labels.is_empty() {
                input.insert("labels".to_owned(), json!(dest.labels));
            }
            ("github.create_issue", input)
        }
        "webhook" => {
            let mut input = Map::new();
            input.insert("credential".to_owned(), json!(dest.credential_name));
            input.insert("url".to_owned(), json!(dest.url));
            input.insert("payload".to_owned(), report.clone());
            ("webhook.send", input)
        }
        _ => {
            let mut input = Map::new();
            input.insert("credential".to_owned(), json!(dest.credential_name));
            input.insert(
                "text".to_owned(),
                json!(build_run_explain_slack_text(
                    &report,
                    &wf_name,
                    &parsed.run_id
                )),
            );
            ("slack.post", input)
        }
    };

    let scope = ExecScope::default();
    let outcome = execute_integration_tool(
        &state,
        pool,
        &ctx.org_id,
        &parsed.run_id,
        "",
        tool_name,
        &tool_input,
        false,
        &scope,
    )
    .await;
    let outcome = scope.redact_map(outcome);
    match outcome.get("code").and_then(Value::as_str) {
        Some("TOOL_APPROVAL_REQUIRED") => {
            let msg = outcome
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("Tool approval required");
            return write_unversioned(OpResult::error(
                StatusCode::CONFLICT,
                "tool_approval_required",
                msg,
                None,
            ));
        }
        Some("TOOL_APPROVAL_POLICY_UNAVAILABLE") => {
            let msg = outcome
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("Tool approval policy unavailable");
            return write_unversioned(OpResult::error(
                StatusCode::SERVICE_UNAVAILABLE,
                "tool_approval_policy_unavailable",
                msg,
                None,
            ));
        }
        _ => {}
    }

    let ok_flag = outcome.get("ok").and_then(Value::as_bool).unwrap_or(false);
    let latency_ms = outcome
        .get("latencyMs")
        .filter(|v| v.is_number())
        .cloned()
        .unwrap_or_else(|| json!(0));
    let mut result = Map::new();
    result.insert("ok".to_owned(), json!(ok_flag));
    result.insert("destination".to_owned(), json!(dest.kind));
    result.insert("latencyMs".to_owned(), latency_ms.clone());
    for key in ["statusCode", "error"] {
        if let Some(val) = outcome.get(key) {
            result.insert(key.to_owned(), val.clone());
        }
    }
    if let Some(issue_url) = outcome
        .get("url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        result.insert("deliveryId".to_owned(), json!(issue_url));
    }

    let mut audit_meta = Map::new();
    audit_meta.insert("ok".to_owned(), json!(ok_flag));
    audit_meta.insert("latencyMs".to_owned(), latency_ms);
    audit_meta.insert(
        "workflowId".to_owned(),
        if wf_id.is_empty() {
            Value::Null
        } else {
            json!(wf_id)
        },
    );
    audit_meta.insert(
        "workflowName".to_owned(),
        if wf_name.is_empty() {
            Value::Null
        } else {
            json!(wf_name)
        },
    );
    audit_meta.insert("runStatus".to_owned(), json!(run.status));
    for key in ["statusCode", "error"] {
        if let Some(val) = result.get(key) {
            audit_meta.insert(key.to_owned(), val.clone());
        }
    }
    write_delivery_audit(audit_meta).await;
    write_unversioned(OpResult::ok(&Value::Object(result)))
}
