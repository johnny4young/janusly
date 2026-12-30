use std::collections::{HashMap, HashSet};

use axum::body::{Body, to_bytes};
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use janusly_core::orgconfig::scrub_secret_shapes;
use janusly_core::rbac::Role;
use janusly_core::recovery_ops::{
    RerunEffect, TECHNICAL_FAILURE_STALLED, TECHNICAL_FAILURE_TERMINAL,
    TechnicalRecoveryAutonomyAssessment, TechnicalRecoveryAutonomyInput,
    classify_technical_recovery_repair, closure_effects, compute_suggestion_safety,
    evaluate_technical_recovery_autonomy, js_utf16_len, parse_technical_recovery_workflow,
    truncate_chars, workflow_change_count, workflows_equal,
};
use janusly_core::signature::{SignatureContext, normalize_json};
use janusly_core::wire::format_millis_utc;
use janusly_core::workflow::{Node, Workflow, node_may_have_effect, parse_workflow};
use janusly_core::workflow_validate::is_executable_node_type;
use janusly_db::credentials::{NewAuditLog, insert_audit_log_row};
use janusly_db::recovery_extra as db_extra;
use janusly_db::recovery_ops::{
    self as db_rops, AutoHealingRunRow, DeadLetterFullRow, NewReplayCampaignItem,
    PlaybookDraftParams,
};
use janusly_db::runs as db_runs;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::{AuthContext, RouteGate};
use crate::response::{OpResult, write_unversioned, write_versioned};
use crate::routes::recovery_extra::{load_campaign_detail, playbook_view};
use crate::routes::{authenticate_and_gate, query_first, query_pairs};
use crate::{AppState, RequestId};

const MAX_BODY_BYTES: usize = 1 << 20;
const REPLAY_CAMPAIGN_MAX_ITEMS: usize = 100;
const REPLAY_CAMPAIGN_NAME_MAX: usize = 120;
const REPLAY_CAMPAIGN_MIN_PACING_MS: f64 = 1_000.0;
const REPLAY_CAMPAIGN_MAX_PACING_MS: f64 = 60_000.0;
const REPLAY_CAMPAIGN_MAX_SNAPSHOTS: i32 = 20;

const PLAYBOOK_TITLE_MAX_CODE_UNITS: usize = 120;
const PLAYBOOK_INSTRUCTIONS_MAX_CODE_UNITS: usize = 4_000;
const AUTO_HEALING_AUTONOMY_FACT_LIMIT: usize = 200;

const CAMPAIGN_WRITE_GATE: RouteGate = RouteGate {
    role: Some(Role::Editor),
    permission: Some("dlq.replay"),
};
const PLAYBOOK_WRITE_GATE: RouteGate = RouteGate {
    role: Some(Role::Editor),
    permission: Some("recovery.write"),
};
const AUTO_HEALING_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("autohealing.read"),
};

/* --------------------- Replay Campaigns Preview & Create ------------------ */

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct CohortEntry {
    dead_letter_id: String,
    run_id: String,
    node_id: String,
    side_effect: bool,
    effects: Vec<RerunEffect>,
    effects_known: bool,
    superseded_by_rerun: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct CohortRejection {
    dead_letter_id: String,
    reason: String,
}

struct CohortPreview {
    can_create: bool,
    cluster_signature: Option<String>,
    eligible: Vec<CohortEntry>,
    rejected: Vec<CohortRejection>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CampaignBody {
    #[serde(default)]
    dead_letter_ids: Vec<String>,
    #[serde(default)]
    name: String,
    #[serde(default)]
    pacing_ms: Option<f64>,
}

fn valid_cohort_ids(ids: &[String]) -> bool {
    if ids.is_empty() || ids.len() > REPLAY_CAMPAIGN_MAX_ITEMS {
        return false;
    }
    ids.iter().all(|id| {
        let t = id.trim();
        !t.is_empty() && t.len() <= 256
    })
}

async fn preview_cohort(
    pool: &PgPool,
    org_id: &str,
    requested_ids: &[String],
) -> Result<CohortPreview, sqlx::Error> {
    let mut seen = HashSet::with_capacity(requested_ids.len());
    let mut ids = Vec::with_capacity(requested_ids.len());
    for id in requested_ids {
        if seen.insert(id.as_str()) {
            ids.push(id.clone());
        }
    }

    let rows = db_rops::list_replay_campaign_dead_letters(pool, org_id, &ids).await?;
    let by_id: HashMap<&str, &db_rops::ReplayCampaignDeadLetterRow> =
        rows.iter().map(|r| (r.id.as_str(), r)).collect();

    let mut candidates: Vec<(CohortEntry, String)> = Vec::new();
    let mut rejected: Vec<CohortRejection> = Vec::new();
    for id in &ids {
        let Some(item) = by_id.get(id.as_str()) else {
            rejected.push(CohortRejection {
                dead_letter_id: id.clone(),
                reason: "not_found".to_owned(),
            });
            continue;
        };
        if item.status != "open" {
            rejected.push(CohortRejection {
                dead_letter_id: id.clone(),
                reason: format!("already_{}", item.status),
            });
            continue;
        }
        let parsed_node: Option<Node> = item
            .node_json
            .as_ref()
            .and_then(|j| serde_json::from_str::<Node>(j.0.get()).ok())
            .filter(|n| !n.node_type.is_empty());
        let Some(node) = parsed_node else {
            rejected.push(CohortRejection {
                dead_letter_id: id.clone(),
                reason: "invalid_node_snapshot".to_owned(),
            });
            continue;
        };
        let tool_name = node
            .config
            .get("tool")
            .and_then(Value::as_str)
            .unwrap_or("");
        let sig = normalize_json(
            item.error_json.as_ref().map(|j| j.0.get()),
            SignatureContext {
                node_type: &node.node_type,
                node_id: &item.node_id,
                tool_name,
            },
        )
        .signature;
        let mut effects = Vec::new();
        if node_may_have_effect(&node) {
            effects.push(RerunEffect {
                node_id: item.node_id.clone(),
                node_type: node.node_type.clone(),
            });
        }
        candidates.push((
            CohortEntry {
                dead_letter_id: id.clone(),
                run_id: item.run_id.clone(),
                node_id: item.node_id.clone(),
                side_effect: true,
                effects,
                effects_known: false,
                superseded_by_rerun: false,
            },
            sig,
        ));
    }

    let mut eligible = Vec::new();
    let mut cluster_signature = None;
    if let Some((_, first_sig)) = candidates.first() {
        let cluster_sig = first_sig.clone();
        for (entry, sig) in candidates {
            if sig == cluster_sig {
                eligible.push(entry);
            } else {
                rejected.push(CohortRejection {
                    dead_letter_id: entry.dead_letter_id,
                    reason: "different_cluster".to_owned(),
                });
            }
        }
        cluster_signature = Some(cluster_sig);
    }

    let can_create = eligible.len() >= 2 && rejected.is_empty() && eligible.len() == ids.len();
    Ok(CohortPreview {
        can_create,
        cluster_signature,
        eligible,
        rejected,
    })
}

fn parse_executable_workflow_snapshot(raw: &[u8]) -> Option<Workflow> {
    let wf = parse_workflow(raw).ok()?;
    if wf
        .nodes
        .iter()
        .any(|n| !is_executable_node_type(&n.node_type))
    {
        return None;
    }
    Some(wf)
}

async fn describe_cohort_effects(
    pool: &PgPool,
    org_id: &str,
    entries: &mut [CohortEntry],
) -> Result<(), sqlx::Error> {
    let run_ids: Vec<String> = entries.iter().map(|e| e.run_id.clone()).collect();
    let snap_rows = db_rops::list_replay_campaign_workflow_snapshots(
        pool,
        org_id,
        &run_ids,
        REPLAY_CAMPAIGN_MAX_SNAPSHOTS,
    )
    .await?;

    let mut workflows: HashMap<String, Workflow> = HashMap::with_capacity(run_ids.len());
    for row in snap_rows {
        let Some(wf) = parse_executable_workflow_snapshot(row.workflow.0.get().as_bytes()) else {
            continue;
        };
        for rid in row.run_ids {
            workflows.insert(rid, wf.clone());
        }
    }

    for entry in entries.iter_mut() {
        entry.superseded_by_rerun =
            db_rops::run_node_superseded_by_rerun(pool, org_id, &entry.run_id, &entry.node_id)
                .await?;
        let Some(wf) = workflows.get(&entry.run_id) else {
            continue;
        };
        if !wf.nodes.iter().any(|n| n.id == entry.node_id) {
            continue;
        }
        entry.effects = closure_effects(wf, &entry.node_id);
        entry.side_effect = !entry.effects.is_empty();
        entry.effects_known = true;
    }
    Ok(())
}

pub async fn preview_campaign(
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
        CAMPAIGN_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "replay_campaign_invalid_body",
            "Invalid replay campaign cohort",
            None,
        ));
    };
    let Ok(parsed) = serde_json::from_slice::<CampaignBody>(&bytes) else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "replay_campaign_invalid_body",
            "Invalid replay campaign cohort",
            None,
        ));
    };
    if !valid_cohort_ids(&parsed.dead_letter_ids) {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "replay_campaign_invalid_body",
            "Invalid replay campaign cohort",
            None,
        ));
    }

    let Ok(mut preview) = preview_cohort(pool, &ctx.org_id, &parsed.dead_letter_ids).await else {
        return write_unversioned(OpResult::internal_error());
    };
    if describe_cohort_effects(pool, &ctx.org_id, &mut preview.eligible)
        .await
        .is_err()
    {
        return write_unversioned(OpResult::internal_error());
    }

    write_unversioned(OpResult::ok(&json!({
        "canCreate": preview.can_create,
        "clusterSignature": preview.cluster_signature,
        "eligible": preview.eligible,
        "rejected": preview.rejected,
    })))
}

pub async fn create_campaign(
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
        CAMPAIGN_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    let parsed = match to_bytes(body, MAX_BODY_BYTES)
        .await
        .ok()
        .and_then(|b| serde_json::from_slice::<CampaignBody>(&b).ok())
    {
        Some(p) => p,
        None => {
            return write_unversioned(OpResult::error(
                StatusCode::BAD_REQUEST,
                "replay_campaign_invalid_body",
                "Invalid replay campaign",
                None,
            ));
        }
    };
    let name = parsed.name.trim();
    let pacing_ok = parsed.pacing_ms.is_some_and(|p| {
        p.is_finite()
            && p.trunc() == p
            && (REPLAY_CAMPAIGN_MIN_PACING_MS..=REPLAY_CAMPAIGN_MAX_PACING_MS).contains(&p)
    });
    if !valid_cohort_ids(&parsed.dead_letter_ids)
        || name.is_empty()
        || name.len() > REPLAY_CAMPAIGN_NAME_MAX
        || !pacing_ok
    {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "replay_campaign_invalid_body",
            "Invalid replay campaign",
            None,
        ));
    }

    let Ok(preview) = preview_cohort(pool, &ctx.org_id, &parsed.dead_letter_ids).await else {
        return write_unversioned(OpResult::internal_error());
    };
    let Some(cluster_sig) = preview.cluster_signature.as_deref() else {
        let mut params = Map::new();
        params.insert("rejectedCount".to_owned(), json!(preview.rejected.len()));
        params.insert("eligibleCount".to_owned(), json!(preview.eligible.len()));
        return write_unversioned(OpResult::error(
            StatusCode::CONFLICT,
            "replay_campaign_invalid_cohort",
            "Replay campaign entries must be open members of one failure cluster",
            Some(params),
        ));
    };
    if !preview.can_create {
        let mut params = Map::new();
        params.insert("rejectedCount".to_owned(), json!(preview.rejected.len()));
        params.insert("eligibleCount".to_owned(), json!(preview.eligible.len()));
        return write_unversioned(OpResult::error(
            StatusCode::CONFLICT,
            "replay_campaign_invalid_cohort",
            "Replay campaign entries must be open members of one failure cluster",
            Some(params),
        ));
    }

    let campaign_id = Uuid::new_v4().to_string();
    let pacing_ms = parsed.pacing_ms.unwrap_or(0.0) as i32;
    let filter_json = json!({
        "kind": "failure_cluster",
        "clusterSignature": cluster_sig,
    })
    .to_string();
    let items: Vec<NewReplayCampaignItem<'_>> = preview
        .eligible
        .iter()
        .enumerate()
        .map(|(pos, entry)| NewReplayCampaignItem {
            id: Uuid::new_v4().to_string(),
            dead_letter_id: &entry.dead_letter_id,
            position: pos as i32,
        })
        .collect();

    if db_rops::create_replay_campaign_tx(
        pool,
        &campaign_id,
        &ctx.org_id,
        name,
        cluster_sig,
        &filter_json,
        pacing_ms,
        &ctx.user_id,
        &items,
    )
    .await
    .is_err()
    {
        return write_unversioned(OpResult::internal_error());
    }

    let mut detail = match load_campaign_detail(pool, &ctx.org_id, &campaign_id).await {
        Ok((_, d)) => d,
        Err(err) => return write_unversioned(err),
    };
    if let Some(obj) = detail.as_object_mut() {
        obj.insert("publicationDeferred".to_owned(), Value::Bool(false));
    }

    let audit_id = Uuid::new_v4().to_string();
    let actor = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let meta = json!({
        "total": preview.eligible.len(),
        "pacingMs": pacing_ms,
        "clusterSignature": cluster_sig,
        "publicationDeferred": false,
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor,
            action: "recovery.campaign.created",
            target_type: Some("replay_campaign"),
            target_id: Some(&campaign_id),
            metadata: &meta,
        },
    )
    .await;

    write_unversioned(OpResult::ok_status(StatusCode::ACCEPTED, &detail))
}

/* --------------------- Recovery Playbooks Create, Use, Outcome ------------ */

#[derive(Deserialize)]
struct WorkflowIdOnly {
    #[serde(default)]
    id: String,
}

#[derive(Deserialize)]
struct DeadLetterNodePart {
    #[serde(default, rename = "type")]
    node_type: String,
    #[serde(default)]
    config: DeadLetterNodeToolPart,
}

#[derive(Default, Deserialize)]
struct DeadLetterNodeToolPart {
    #[serde(default)]
    tool: String,
}

fn dead_letter_workflow_id(wf_json: Option<&RawValue>) -> String {
    wf_json
        .and_then(|r| serde_json::from_str::<WorkflowIdOnly>(r.get()).ok())
        .map(|w| w.id)
        .unwrap_or_default()
}

fn dead_letter_signature(item: &DeadLetterFullRow) -> String {
    let node = item
        .node_json
        .as_ref()
        .and_then(|j| serde_json::from_str::<DeadLetterNodePart>(j.0.get()).ok());
    let (node_type, tool_name) = match node {
        Some(n) => (n.node_type, n.config.tool),
        None => (String::new(), String::new()),
    };
    normalize_json(
        item.error_json.as_ref().map(|j| j.0.get()),
        SignatureContext {
            node_id: &item.node_id,
            node_type: &node_type,
            tool_name: &tool_name,
        },
    )
    .signature
}

#[derive(Deserialize)]
struct ValidationRunInputEnvelope {
    workflow: Option<Box<RawValue>>,
    #[serde(default, rename = "recoveryPlaybookId")]
    recovery_playbook_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreatePlaybookBody {
    #[serde(default)]
    dead_letter_id: String,
    #[serde(default)]
    validation_run_id: String,
    #[serde(default)]
    source_workflow_version_id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    instructions_markdown: String,
}

pub async fn create_playbook(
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
        PLAYBOOK_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    let invalid = || {
        OpResult::error(
            StatusCode::BAD_REQUEST,
            "recovery_playbook_invalid_body",
            "Invalid Recovery Playbook body",
            None,
        )
    };
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return write_unversioned(invalid());
    };
    let Ok(mut parsed) = serde_json::from_slice::<CreatePlaybookBody>(&bytes) else {
        return write_unversioned(invalid());
    };
    parsed.title = parsed.title.trim().to_owned();
    parsed.instructions_markdown = parsed.instructions_markdown.trim().to_owned();
    if parsed.dead_letter_id.is_empty()
        || js_utf16_len(&parsed.dead_letter_id) > 256
        || parsed.validation_run_id.is_empty()
        || js_utf16_len(&parsed.validation_run_id) > 256
        || parsed.source_workflow_version_id.is_empty()
        || js_utf16_len(&parsed.source_workflow_version_id) > 256
        || parsed.title.is_empty()
        || js_utf16_len(&parsed.title) > PLAYBOOK_TITLE_MAX_CODE_UNITS
        || parsed.instructions_markdown.is_empty()
        || js_utf16_len(&parsed.instructions_markdown) > PLAYBOOK_INSTRUCTIONS_MAX_CODE_UNITS
    {
        return write_unversioned(invalid());
    }

    let Ok(Some(item)) =
        db_rops::get_dead_letter_full(pool, &ctx.org_id, &parsed.dead_letter_id).await
    else {
        return write_unversioned(OpResult::error(
            StatusCode::NOT_FOUND,
            "dlq_not_found",
            "DLQ entry not found",
            None,
        ));
    };

    let workflow_id = dead_letter_workflow_id(item.workflow_json.as_ref().map(|j| j.0.as_ref()));
    let source = if workflow_id.is_empty() {
        None
    } else {
        db_rops::get_workflow_version_by_id(
            pool,
            &parsed.source_workflow_version_id,
            &ctx.org_id,
            &workflow_id,
        )
        .await
        .ok()
        .flatten()
    };
    let Some(source) = source.filter(|s| s.workflow_id == workflow_id) else {
        return write_unversioned(OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "recovery_playbook_source_mismatch",
            "The saved workflow version does not match this recovery",
            None,
        ));
    };

    let validation = db_runs::get_run(pool, &parsed.validation_run_id, &ctx.org_id)
        .await
        .ok()
        .flatten();
    let Some(validation) = validation else {
        return write_unversioned(OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "recovery_playbook_validation_required",
            "A successful sandbox validation is required",
            None,
        ));
    };
    if validation.replay_mode.as_deref() != Some("validation")
        || validation
            .validation_evidence_level
            .as_deref()
            .is_none_or(|l| l == "writes_skipped")
        || validation.parent_run_id.as_deref() != Some(item.run_id.as_str())
        || validation.status != "succeeded"
    {
        return write_unversioned(OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "recovery_playbook_validation_required",
            "A successful sandbox validation is required",
            None,
        ));
    }
    let Some(val_created) = validation.created_at else {
        return write_unversioned(OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "recovery_playbook_validation_required",
            "A successful sandbox validation is required",
            None,
        ));
    };
    let Some(src_created) = source.created_at else {
        return write_unversioned(OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "recovery_playbook_source_mismatch",
            "The saved workflow version predates validation",
            None,
        ));
    };
    if src_created < val_created {
        return write_unversioned(OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "recovery_playbook_source_mismatch",
            "The saved workflow version predates validation",
            None,
        ));
    }
    let Some(replayed_at) = item.replayed_at else {
        return write_unversioned(OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "recovery_playbook_apply_required",
            "The recovery must be applied after validation",
            None,
        ));
    };
    if item.status != "replayed" || replayed_at < src_created {
        return write_unversioned(OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "recovery_playbook_apply_required",
            "The recovery must be applied after validation",
            None,
        ));
    }

    let validated_wf = validation
        .input_json
        .as_ref()
        .and_then(|j| serde_json::from_str::<ValidationRunInputEnvelope>(j.0.get()).ok())
        .and_then(|e| e.workflow)
        .and_then(|w| parse_workflow(w.get().as_bytes()).ok());
    let source_wf = parse_workflow(source.dag_json.0.get().as_bytes()).ok();
    let (Some(validated_wf), Some(source_wf)) = (validated_wf, source_wf) else {
        return write_unversioned(OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "recovery_playbook_source_mismatch",
            "The saved workflow version is not the validated snapshot",
            None,
        ));
    };
    if !workflows_equal(&validated_wf, &source_wf) {
        return write_unversioned(OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "recovery_playbook_source_mismatch",
            "The saved workflow version is not the validated snapshot",
            None,
        ));
    }

    let feedback =
        db_rops::find_latest_accepted_recovery_feedback(pool, &ctx.org_id, &parsed.dead_letter_id)
            .await
            .ok()
            .flatten();
    let Some(feedback) = feedback else {
        return write_unversioned(OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "recovery_playbook_acceptance_required",
            "Accepted recovery feedback is required",
            None,
        ));
    };
    if feedback.workflow_id != workflow_id || feedback.created_at.is_none_or(|t| t < replayed_at) {
        return write_unversioned(OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "recovery_playbook_acceptance_required",
            "Accepted recovery feedback is required",
            None,
        ));
    }

    let failed_wf = item
        .workflow_json
        .as_ref()
        .and_then(|j| parse_workflow(j.0.get().as_bytes()).ok());
    let patch_change_count = failed_wf
        .as_ref()
        .map(|f| workflow_change_count(f, &source_wf))
        .unwrap_or(0);
    if patch_change_count == 0 {
        return write_unversioned(OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "recovery_playbook_evidence_required",
            "Non-empty patch evidence is required",
            None,
        ));
    }

    let failure_sig = dead_letter_signature(&item);
    let evidence_req = json!({
        "requiredOnEveryUse": ["sandbox_validation", "explicit_production_apply"],
        "sourceEvidence": {
            "deadLetterId": item.id,
            "validationRunId": validation.id,
            "sourceWorkflowVersionId": source.id,
            "acceptedFeedbackId": feedback.id,
            "patchChangeCount": patch_change_count,
        },
    })
    .to_string();
    let title = truncate_chars(
        &scrub_secret_shapes(&parsed.title),
        PLAYBOOK_TITLE_MAX_CODE_UNITS,
    );
    let instructions = truncate_chars(
        &scrub_secret_shapes(&parsed.instructions_markdown),
        PLAYBOOK_INSTRUCTIONS_MAX_CODE_UNITS,
    );
    let actor = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());

    let Ok((playbook, created)) = db_rops::create_playbook_draft(
        pool,
        &PlaybookDraftParams {
            org_id: &ctx.org_id,
            workflow_id: &workflow_id,
            signature: &failure_sig,
            title: &title,
            instructions_markdown: &instructions,
            evidence_requirements_json: &evidence_req,
            source_workflow_version_id: &source.id,
            approach_label: &feedback.approach_label,
            validation_run_id: &validation.id,
            actor,
        },
        || Uuid::new_v4().to_string(),
    )
    .await
    else {
        return write_unversioned(OpResult::internal_error());
    };

    if created {
        let audit_id = Uuid::new_v4().to_string();
        let meta = json!({
            "deadLetterId": item.id,
            "workflowId": workflow_id,
            "signature": failure_sig,
            "version": playbook.version,
            "validationRunId": validation.id,
            "sourceWorkflowVersionId": source.id,
            "patchChangeCount": patch_change_count,
        });
        let _ = insert_audit_log_row(
            pool,
            NewAuditLog {
                id: &audit_id,
                org_id: &ctx.org_id,
                user_id: actor,
                action: "recovery.playbook.created",
                target_type: Some("recovery_playbook"),
                target_id: Some(&playbook.id),
                metadata: &meta,
            },
        )
        .await;
    }

    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    write_unversioned(OpResult::ok_status(
        status,
        &json!({ "playbook": playbook_view(&playbook), "created": created }),
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UsePlaybookBody {
    #[serde(default)]
    dead_letter_id: String,
}

async fn use_playbook_core(pool: &PgPool, ctx: &AuthContext, id: &str, body: Body) -> OpResult {
    let invalid = || {
        OpResult::error(
            StatusCode::BAD_REQUEST,
            "recovery_playbook_invalid_body",
            "Invalid Recovery Playbook body",
            None,
        )
    };
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return invalid();
    };
    let Ok(parsed) = serde_json::from_slice::<UsePlaybookBody>(&bytes) else {
        return invalid();
    };
    if parsed.dead_letter_id.is_empty() || js_utf16_len(&parsed.dead_letter_id) > 256 {
        return invalid();
    }

    let item = match db_rops::get_dead_letter_full(pool, &ctx.org_id, &parsed.dead_letter_id).await
    {
        Ok(Some(i)) => i,
        Ok(None) => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "dlq_not_found",
                "DLQ entry not found",
                None,
            );
        }
        Err(_) => return OpResult::internal_error(),
    };
    let workflow_id = dead_letter_workflow_id(item.workflow_json.as_ref().map(|j| j.0.as_ref()));
    let failure_sig = dead_letter_signature(&item);
    let matched = if workflow_id.is_empty() {
        None
    } else {
        match db_extra::find_matching_active_playbook(pool, &ctx.org_id, &workflow_id, &failure_sig)
            .await
        {
            Ok(pb) => pb,
            Err(_) => return OpResult::internal_error(),
        }
    };
    let Some(playbook) = matched.filter(|pb| pb.id == id) else {
        return OpResult::error(
            StatusCode::CONFLICT,
            "recovery_playbook_match_changed",
            "This playbook no longer matches the failure",
            None,
        );
    };

    let source = match db_rops::get_workflow_version_by_id(
        pool,
        &playbook.source_workflow_version_id,
        &ctx.org_id,
        &workflow_id,
    )
    .await
    {
        Ok(Some(s)) => s,
        _ => {
            return OpResult::error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "recovery_playbook_source_invalid",
                "Recovery Playbook source workflow is invalid",
                None,
            );
        }
    };
    let Ok(workflow) = parse_workflow(source.dag_json.0.get().as_bytes()) else {
        return OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "recovery_playbook_source_invalid",
            "Recovery Playbook source workflow is invalid",
            None,
        );
    };

    let audit_id = Uuid::new_v4().to_string();
    let actor = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let meta = json!({
        "deadLetterId": parsed.dead_letter_id,
        "workflowId": workflow_id,
        "signature": failure_sig,
        "version": playbook.version,
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor,
            action: "recovery.playbook.used",
            target_type: Some("recovery_playbook"),
            target_id: Some(&playbook.id),
            metadata: &meta,
        },
    )
    .await;

    let last_validated = playbook
        .last_validated_at
        .map(format_millis_utc)
        .unwrap_or_else(|| "unknown".to_owned());
    let safety = compute_suggestion_safety(&workflow, &item.node_id);
    let suggestion = json!({
        "mode": "playbook",
        "suggestedWorkflow": workflow,
        "rationale": playbook.instructions_markdown,
        "suggestions": [{
            "workflow": workflow,
            "rationale": playbook.instructions_markdown,
            "approachLabel": playbook.approach_label,
            "confidence": 100,
            "calibratedConfidence": 100,
            "safety": safety,
            "consideredAlternatives": [],
        }],
        "evidence": [{
            "kind": "recovery_playbook",
            "sourceRef": playbook.id,
            "label": playbook.title,
            "snippet": format!(
                "Version {}; {} successful uses; last validated {}.",
                playbook.version, playbook.successful_uses, last_validated
            ),
            "weight": 1,
        }],
        "recoveryPassport": {
            "failureSignature": failure_sig,
            "priorSameSignatureOutcome": Value::Null,
        },
        "playbook": playbook_view(&playbook),
    });

    OpResult::ok(&json!({ "suggestion": suggestion }))
}

pub async fn use_playbook_unversioned(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path(id): Path<String>,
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
        PLAYBOOK_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    write_unversioned(use_playbook_core(pool, &ctx, &id, body).await)
}

pub async fn use_playbook_v1(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path(id): Path<String>,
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
        PLAYBOOK_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_versioned(&request_id.0, OpResult::internal_error());
    };
    write_versioned(
        &request_id.0,
        use_playbook_core(pool, &ctx, &id, body).await,
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PlaybookOutcomeBody {
    #[serde(default)]
    dead_letter_id: String,
    #[serde(default)]
    validation_run_id: String,
    #[serde(default)]
    phase: String,
}

pub async fn playbook_outcome(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path(id): Path<String>,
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
        PLAYBOOK_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    let invalid = || {
        OpResult::error(
            StatusCode::BAD_REQUEST,
            "recovery_playbook_invalid_body",
            "Invalid Recovery Playbook body",
            None,
        )
    };
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return write_unversioned(invalid());
    };
    let Ok(parsed) = serde_json::from_slice::<PlaybookOutcomeBody>(&bytes) else {
        return write_unversioned(invalid());
    };
    if parsed.dead_letter_id.is_empty()
        || js_utf16_len(&parsed.dead_letter_id) > 256
        || parsed.validation_run_id.is_empty()
        || js_utf16_len(&parsed.validation_run_id) > 256
        || (parsed.phase != "validation" && parsed.phase != "applied")
    {
        return write_unversioned(invalid());
    }

    if db_extra::get_recovery_playbook(pool, &ctx.org_id, &id)
        .await
        .ok()
        .flatten()
        .is_none()
    {
        return write_unversioned(OpResult::error(
            StatusCode::NOT_FOUND,
            "recovery_playbook_not_found",
            "Recovery Playbook not found",
            None,
        ));
    }

    let item = db_rops::get_dead_letter_full(pool, &ctx.org_id, &parsed.dead_letter_id)
        .await
        .ok()
        .flatten();
    let run = db_runs::get_run(pool, &parsed.validation_run_id, &ctx.org_id)
        .await
        .ok()
        .flatten();
    let (Some(item), Some(run)) = (item, run) else {
        return write_unversioned(OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "recovery_playbook_outcome_invalid",
            "Recovery Playbook outcome cannot be verified",
            None,
        ));
    };
    let terminal = matches!(run.status.as_str(), "succeeded" | "failed" | "cancelled");
    let run_playbook_id = run
        .input_json
        .as_ref()
        .and_then(|j| serde_json::from_str::<ValidationRunInputEnvelope>(j.0.get()).ok())
        .map(|e| e.recovery_playbook_id)
        .unwrap_or_default();
    if run.replay_mode.as_deref() != Some("validation")
        || run.parent_run_id.as_deref() != Some(item.run_id.as_str())
        || run_playbook_id != id
        || !terminal
    {
        return write_unversioned(OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "recovery_playbook_outcome_invalid",
            "Recovery Playbook outcome cannot be verified",
            None,
        ));
    }
    let succeeded = run.status == "succeeded";
    if succeeded
        && run
            .validation_evidence_level
            .as_deref()
            .is_none_or(|l| l == "writes_skipped")
    {
        return write_unversioned(OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "recovery_playbook_outcome_invalid",
            "Recovery Playbook outcome cannot be verified",
            None,
        ));
    }

    let actor = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let audit_id = Uuid::new_v4().to_string();
    let Ok((playbook, recorded)) = db_rops::record_playbook_validation_outcome(
        pool,
        &ctx.org_id,
        &id,
        &run.id,
        succeeded,
        actor,
        &audit_id,
    )
    .await
    else {
        return write_unversioned(OpResult::internal_error());
    };
    if parsed.phase == "validation" {
        return write_unversioned(OpResult::ok(&json!({
            "playbook": playbook_view(&playbook),
            "recorded": recorded,
        })));
    }

    let has_impact = db_rops::recovery_impact_exists(pool, &ctx.org_id, &parsed.dead_letter_id)
        .await
        .unwrap_or(false);
    if !succeeded || !has_impact {
        return write_unversioned(OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "recovery_playbook_apply_required",
            "A passed sandbox and terminally successful recovery are required",
            None,
        ));
    }
    let apply_audit_id = Uuid::new_v4().to_string();
    let Ok((playbook, recorded)) = db_rops::record_playbook_applied(
        pool,
        &ctx.org_id,
        &id,
        &run.id,
        &item.id,
        actor,
        &apply_audit_id,
    )
    .await
    else {
        return write_unversioned(OpResult::internal_error());
    };
    write_unversioned(OpResult::ok(&json!({
        "playbook": playbook_view(&playbook),
        "recorded": recorded,
    })))
}

/* --------------------- Auto-Healing Reads --------------------------------- */

#[derive(Deserialize)]
struct ErrorCodeOnly {
    #[serde(default)]
    code: String,
}

async fn assess_auto_healing_rows(
    pool: &PgPool,
    org_id: &str,
    rows: &[AutoHealingRunRow],
) -> Result<Vec<TechnicalRecoveryAutonomyAssessment>, sqlx::Error> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let mut ids = Vec::with_capacity(rows.len().min(AUTO_HEALING_AUTONOMY_FACT_LIMIT));
    let mut seen = HashSet::with_capacity(ids.capacity());
    for row in rows {
        if row.id.is_empty() || ids.len() >= AUTO_HEALING_AUTONOMY_FACT_LIMIT {
            continue;
        }
        if seen.insert(row.id.as_str()) {
            ids.push(row.id.clone());
        }
    }
    let facts = db_rops::list_auto_healing_autonomy_facts(pool, org_id, &ids).await?;
    let by_id: HashMap<&str, &db_rops::AutoHealingAutonomyFactRow> = facts
        .iter()
        .map(|f| (f.auto_healing_id.as_str(), f))
        .collect();

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let fact = by_id.get(row.id.as_str());
        let original = fact
            .filter(|f| f.context_found)
            .and_then(|f| parse_technical_recovery_workflow(f.workflow_json.0.get().as_bytes()));
        let candidate = row
            .proposed_patch_json
            .as_ref()
            .and_then(|j| parse_technical_recovery_workflow(j.0.get().as_bytes()));
        let contract = original
            .as_ref()
            .and_then(|o| o.workflow.recovery.as_ref())
            .and_then(|r| r.contract.as_ref());
        let repair_class = match (&original, &candidate, fact) {
            (Some(o), Some(c), Some(f)) => classify_technical_recovery_repair(o, c, &f.node_id),
            _ => "",
        };
        let is_stalled = fact.is_some_and(|f| {
            f.context_found
                && serde_json::from_str::<ErrorCodeOnly>(f.error_json.0.get())
                    .ok()
                    .is_some_and(|e| e.code == "worker_stalled")
        });
        let failure = if is_stalled {
            TECHNICAL_FAILURE_STALLED
        } else {
            TECHNICAL_FAILURE_TERMINAL
        };
        let prior_verified = fact
            .map(|f| f.prior_verified_recoveries.max(0))
            .unwrap_or(0);
        let evidence = row.validation_evidence_level.as_deref().unwrap_or("");
        let rollback_ready = original.is_some() && candidate.is_some();

        out.push(evaluate_technical_recovery_autonomy(
            TechnicalRecoveryAutonomyInput {
                contract,
                failure,
                repair_class,
                validation_evidence_level: evidence,
                prior_verified_recoveries: prior_verified,
                affected_executions: 1,
                rollback_ready,
            },
        ));
    }
    Ok(out)
}

fn auto_healing_run_view(
    row: &AutoHealingRunRow,
    autonomy: &TechnicalRecoveryAutonomyAssessment,
) -> Value {
    let patch: Value = row
        .proposed_patch_json
        .as_ref()
        .and_then(|j| serde_json::from_str(j.0.get()).ok())
        .unwrap_or(Value::Null);
    let metadata: Value = row
        .metadata
        .as_ref()
        .and_then(|j| serde_json::from_str(j.0.get()).ok())
        .unwrap_or(Value::Null);
    json!({
        "id": row.id,
        "deadLetterId": row.dead_letter_id,
        "signature": row.signature,
        "status": row.status,
        "proposedPatch": patch,
        "approachLabel": row.approach_label,
        "confidence": row.confidence.unwrap_or(0),
        "validationRunId": row.validation_run_id,
        "validationEvidenceLevel": row.validation_evidence_level,
        "autonomyAssessment": autonomy,
        "loopAttemptCount": row.loop_attempt_count,
        "metadata": metadata,
        "createdAt": format_millis_utc(row.created_at),
        "updatedAt": format_millis_utc(row.updated_at),
    })
}

pub async fn list_pending_auto_healing(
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
        AUTO_HEALING_READ_GATE,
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
    let mut limit = 100_i32;
    if let Some(raw) = query_first(&pairs, "limit")
        && let Ok(n) = raw.parse::<i32>()
        && n > 0
    {
        limit = n.min(200);
    }

    let Ok(rows) = db_rops::list_pending_auto_healing_runs(pool, &ctx.org_id, limit).await else {
        return write_unversioned(OpResult::internal_error());
    };
    let Ok(assessments) = assess_auto_healing_rows(pool, &ctx.org_id, &rows).await else {
        return write_unversioned(OpResult::internal_error());
    };
    let views: Vec<Value> = rows
        .iter()
        .zip(assessments.iter())
        .map(|(r, a)| auto_healing_run_view(r, a))
        .collect();
    write_unversioned(OpResult::ok(&json!({ "rows": views })))
}

pub async fn get_auto_healing(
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
        AUTO_HEALING_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    let Ok(Some(row)) = db_rops::get_auto_healing_run(pool, &ctx.org_id, &id).await else {
        return write_unversioned(OpResult::error(
            StatusCode::NOT_FOUND,
            "autoheal_not_found",
            "Not found",
            None,
        ));
    };
    let Ok(assessments) =
        assess_auto_healing_rows(pool, &ctx.org_id, std::slice::from_ref(&row)).await
    else {
        return write_unversioned(OpResult::internal_error());
    };
    write_unversioned(OpResult::ok(&json!({
        "row": auto_healing_run_view(&row, &assessments[0]),
    })))
}
