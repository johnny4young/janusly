use std::collections::{HashMap, HashSet, VecDeque};
use std::time::Duration;

use chrono::{Duration as ChronoDuration, Utc};
use janusly_core::ai::safe_persist_payload;
use janusly_core::config::is_production;
use janusly_core::orgconfig::{
    get_definition, resolve_one, APPROVALS_REQUIRE_SECOND_PERSON_KEY,
};
use janusly_core::rbac::Mode;
use janusly_core::runstart::{
    apply_input_defaults, idempotency_matches, new_uuid_v7, run_event_actor_id, start_actor,
    start_request_hash, validate_input_value, workflow_documents_equal, workflow_rollout_bucket,
    CODE_ADHOC_DISABLED, CODE_CIRCUIT_PAUSED, CODE_IDEMPOTENCY_MISMATCH,
    CODE_NOT_PRODUCTION_READY, CODE_UPSTREAM_DEGRADED, CODE_VALIDATION_FAILED,
    CODE_VERSION_MISMATCH, CODE_WORKFLOW_PAUSED, DRAFT_TEST_EVIDENCE, ENGINE_ACTOR_ID,
    WORKFLOW_STATUS_PAUSED_CIRCUIT_BREAKER, WORKFLOW_STATUS_PAUSED_MANUAL,
    WORKFLOW_STATUS_PAUSED_UPSTREAM,
};
use janusly_core::workflow::{parse_workflow, DomainIssue, Workflow};
use janusly_core::workflow_validate::validate_workflow_stored;
use janusly_db::authoring as db_auth;
use janusly_db::credentials::{insert_audit_log_row_tx, NewAuditLog};
use janusly_db::org_admin as db_org;
use janusly_db::run_lifecycle::{
    self as db_rl, NewRunEventRow, NewRunNodeRow, NewRunRow, ToolApprovalRow, WorkflowRolloutRow,
};
use janusly_db::workflow_meta as db_meta;
use serde_json::{json, Map, Value};
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::AuthContext;
use crate::routes::workflow_health::evaluate_workflow_readiness;
use crate::AppState;

const STATE_JSON_MAX_BYTES: usize = 256 * 1024;
const EVENT_PAYLOAD_MAX_BYTES: usize = 64 * 1024;
const SUBWORKFLOW_CANCEL_CASCADE_MAX_NODES: usize = 1000;
const SUBWORKFLOW_CANCEL_CASCADE_TIMEOUT: Duration = Duration::from_secs(15);
const BACKFILL_PAGE_LIMIT: i64 = 50;

pub const TOOL_APPROVAL_APPROVED: &str = "approved";
pub const TOOL_APPROVAL_DENIED: &str = "denied";

/* --------------------------- Shared Org Config ---------------------------- */

async fn load_org_bool(pool: &PgPool, org_id: &str, key: &str) -> bool {
    let rows = db_meta::list_org_config_rows(pool, org_id)
        .await
        .unwrap_or_default();
    let mut tenant_rows = HashMap::with_capacity(rows.len());
    for row in rows {
        tenant_rows.insert(row.key, row.value_json.0);
    }
    let lookup_env = |k: &str| std::env::var(k).ok();
    get_definition(key)
        .map(|def| resolve_one(def, &tenant_rows, &lookup_env).0)
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

async fn load_approvals_require_second_person_tx(
    conn: &mut sqlx::PgConnection,
    org_id: &str,
) -> Result<bool, sqlx::Error> {
    let raw = sqlx::query_scalar::<_, Option<sqlx::types::Json<Box<serde_json::value::RawValue>>>>(
        "SELECT value_json FROM org_configs WHERE org_id = $1 AND key = $2",
    )
    .bind(org_id)
    .bind(APPROVALS_REQUIRE_SECOND_PERSON_KEY)
    .fetch_optional(conn)
    .await?
    .flatten();
    let mut tenant_rows = HashMap::new();
    if let Some(j) = raw
        && let Ok(v) = serde_json::from_str::<Value>(j.0.get())
    {
        tenant_rows.insert(APPROVALS_REQUIRE_SECOND_PERSON_KEY.to_owned(), v);
    }
    let lookup_env = |k: &str| std::env::var(k).ok();
    Ok(get_definition(APPROVALS_REQUIRE_SECOND_PERSON_KEY)
        .map(|def| resolve_one(def, &tenant_rows, &lookup_env).0)
        .and_then(|v| v.as_bool())
        .unwrap_or(false))
}

/* --------------------- Rollout & Version Binding -------------------------- */

#[derive(Debug, Clone)]
pub struct WorkflowVersionBinding {
    pub version_id: String,
    pub bound: bool,
}

#[derive(Debug, Clone)]
pub struct RolloutAssignment {
    pub rollout: WorkflowRolloutRow,
    pub variant: String,
    pub version_id: String,
    pub workflow: Box<Workflow>,
}

pub enum BindingError {
    Mismatch,
    Internal,
}

pub async fn resolve_workflow_version_binding(
    pool: &PgPool,
    org_id: &str,
    workflow: &Workflow,
    requested_version_id: &str,
) -> Result<WorkflowVersionBinding, BindingError> {
    if workflow.id.is_empty() {
        return if !requested_version_id.is_empty() {
            Err(BindingError::Mismatch)
        } else {
            Ok(WorkflowVersionBinding {
                version_id: String::new(),
                bound: false,
            })
        };
    }

    match db_auth::get_workflow_id_name(pool, org_id, &workflow.id).await {
        Ok(Some(_)) => {}
        Ok(None) => {
            return if !requested_version_id.is_empty() {
                Err(BindingError::Mismatch)
            } else {
                Ok(WorkflowVersionBinding {
                    version_id: String::new(),
                    bound: false,
                })
            };
        }
        Err(_) => return Err(BindingError::Internal),
    }

    let (version_id, dag_bytes) = if !requested_version_id.is_empty() {
        match db_rl::get_workflow_version_by_id(pool, org_id, &workflow.id, requested_version_id)
            .await
        {
            Ok(Some(row)) => (row.id, row.dag_json.0.get().as_bytes().to_vec()),
            Ok(None) => return Err(BindingError::Mismatch),
            Err(_) => return Err(BindingError::Internal),
        }
    } else {
        match db_rl::get_latest_workflow_version_dag(pool, org_id, &workflow.id).await {
            Ok(Some(row)) => (row.id, row.dag_json.0.get().as_bytes().to_vec()),
            Ok(None) => {
                return Ok(WorkflowVersionBinding {
                    version_id: String::new(),
                    bound: false,
                });
            }
            Err(_) => return Err(BindingError::Internal),
        }
    };

    let matches = workflow_documents_equal(workflow, &dag_bytes)
        .map_err(|_| BindingError::Internal)?;
    if !matches {
        return if !requested_version_id.is_empty() {
            Err(BindingError::Mismatch)
        } else {
            Ok(WorkflowVersionBinding {
                version_id: String::new(),
                bound: false,
            })
        };
    }

    Ok(WorkflowVersionBinding {
        version_id,
        bound: true,
    })
}

pub async fn resolve_workflow_rollout_assignment(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
    assignment_key: &str,
) -> Result<Option<RolloutAssignment>, &'static str> {
    let Some(rollout) = db_rl::get_latest_workflow_rollout(pool, org_id, workflow_id)
        .await
        .map_err(|_| "failed to load workflow rollout")?
    else {
        return Ok(None);
    };
    let Some(latest_id) = db_rl::get_latest_workflow_version_id(pool, org_id, workflow_id)
        .await
        .map_err(|_| "failed to load latest workflow version")?
    else {
        return Ok(None);
    };
    if latest_id != rollout.canary_version_id {
        return Ok(None);
    }

    let variant = match rollout.status.as_str() {
        "active" => {
            if workflow_rollout_bucket(&rollout.id, assignment_key) < rollout.traffic_percent {
                "canary"
            } else {
                "baseline"
            }
        }
        "promoted" => "canary",
        _ => "baseline",
    };
    let version_id = if variant == "canary" {
        rollout.canary_version_id.clone()
    } else {
        rollout.baseline_version_id.clone()
    };
    let Some(ver_row) =
        db_rl::get_workflow_version_by_id(pool, org_id, workflow_id, &version_id)
            .await
            .map_err(|_| "failed to load rollout workflow version")?
    else {
        return Err("rollout workflow version not found");
    };
    let wf = parse_workflow(ver_row.dag_json.0.get().as_bytes())
        .map_err(|_| "failed to parse rollout workflow dag")?;
    Ok(Some(RolloutAssignment {
        rollout,
        variant: variant.to_owned(),
        version_id,
        workflow: Box::new(wf),
    }))
}

/* --------------------- Run Start Admission & Commit ----------------------- */

#[derive(Debug, Clone, Default)]
pub struct DraftTestSpec {
    pub pins: HashMap<String, Value>,
    pub step_node_id: String,
}

#[derive(Debug, Clone)]
pub struct StartAdmissionRequest {
    pub org_id: String,
    pub created_by: String,
    pub service_principal: String,
    pub workflow: Box<Workflow>,
    pub requested_version_id: String,
    pub by_workflow_id: bool,
    pub pin_version: bool,
    pub version_requested: bool,
    pub input: Option<Value>,
    pub idempotency_key: String,
    pub draft_test: Option<DraftTestSpec>,
    pub source_trigger_event_id: String,
}

#[derive(Debug, Clone)]
pub struct StartAdmissionResult {
    pub run_id: String,
    pub workflow_id: String,
    pub binding: WorkflowVersionBinding,
    pub replayed: bool,
}

#[derive(Debug)]
pub enum StartFailure {
    Rejection {
        code: &'static str,
        message: String,
        issues: Vec<DomainIssue>,
        workflow_status: String,
    },
    InputInvalid(Vec<String>),
    SourceGone,
    TriggerEventConflict,
    Internal,
}

pub struct RawStartInput<'a> {
    pub org_id: &'a str,
    pub workflow: &'a Workflow,
    pub workflow_version_id: &'a str,
    pub input: Option<Value>,
    pub created_by: &'a str,
    pub started_by: &'a str,
    pub service_principal: &'a str,
    pub replay_mode: &'a str,
    pub trigger_event_id: &'a str,
    pub idempotency_key: &'a str,
    pub idempotency_request_hash: &'a str,
    pub idempotency_actor: &'a str,
    pub workflow_rollout_id: &'a str,
    pub workflow_rollout_variant: &'a str,
    pub source_trigger_event_id: &'a str,
    pub draft_test: Option<&'a DraftTestSpec>,
}

pub enum RawStartError {
    InputInvalid(Vec<String>),
    IdempotencyReplay {
        run_id: String,
        request_hash: Option<String>,
        actor: Option<String>,
    },
    TriggerEventConflict,
    SourceGone,
    Internal,
}

pub async fn start_run(pool: &PgPool, input: RawStartInput<'_>) -> Result<String, RawStartError> {
    let mut payload = input.input.unwrap_or_else(|| Value::Object(Map::new()));
    if let Some(ref schema) = input.workflow.inputs {
        payload = apply_input_defaults(schema, payload);
        let errs = validate_input_value(schema, &payload, "$");
        if !errs.is_empty() {
            return Err(RawStartError::InputInvalid(errs));
        }
    }

    let run_id = Uuid::new_v4().to_string();
    let version_id = if input.workflow_version_id.is_empty() {
        run_id.as_str()
    } else {
        input.workflow_version_id
    };

    let mut wf_snapshot = serde_json::to_value(input.workflow)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let org_for_snapshot = if input.org_id.is_empty() {
        "default"
    } else {
        input.org_id
    };
    wf_snapshot.insert("orgId".to_owned(), json!(org_for_snapshot));
    wf_snapshot.insert(
        "createdBy".to_owned(),
        if input.created_by.is_empty() {
            Value::Null
        } else {
            json!(input.created_by)
        },
    );
    wf_snapshot.insert("input".to_owned(), payload.clone());
    if !wf_snapshot.contains_key("metadata") {
        wf_snapshot.insert("metadata".to_owned(), json!({ "tags": [] }));
    }

    let mut envelope = Map::new();
    envelope.insert("workflow".to_owned(), Value::Object(wf_snapshot));
    envelope.insert("input".to_owned(), payload.clone());
    if let Some(dt) = input.draft_test {
        let mut dt_obj = Map::new();
        dt_obj.insert("pins".to_owned(), json!(dt.pins));
        if !dt.step_node_id.is_empty() {
            dt_obj.insert("stepNodeId".to_owned(), json!(dt.step_node_id));
        }
        envelope.insert("draftTest".to_owned(), Value::Object(dt_obj));
    }
    let input_json = Value::Object(envelope);

    let mut roots: HashSet<&str> = input
        .workflow
        .nodes
        .iter()
        .map(|n| n.id.as_str())
        .collect();
    for edge in &input.workflow.edges {
        roots.remove(edge.to.as_str());
    }

    let mut tx = pool.begin().await.map_err(|_| RawStartError::Internal)?;

    if !input.source_trigger_event_id.is_empty() {
        match db_rl::lock_source_trigger_event_tx(
            &mut tx,
            input.org_id,
            input.source_trigger_event_id,
        )
        .await
        {
            Ok(Some(_)) => {}
            Ok(None) => return Err(RawStartError::SourceGone),
            Err(_) => return Err(RawStartError::Internal),
        }
    }

    let (evidence_level, trigger_kind) = if input.draft_test.is_some() {
        (Some(DRAFT_TEST_EVIDENCE), None)
    } else {
        let tk = payload
            .as_object()
            .and_then(|m| m.get("triggeredBy"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let ev = (input.replay_mode == "validation").then_some("static");
        (ev, tk)
    };
    let trace_id = Uuid::new_v4().to_string();
    let run_workflow_id = if !input.workflow.id.is_empty() {
        Some(input.workflow.id.as_str())
    } else if !version_id.is_empty() {
        Some(version_id)
    } else {
        None
    };

    db_rl::insert_run_tx(
        &mut tx,
        NewRunRow {
            id: &run_id,
            org_id: input.org_id,
            workflow_version_id: version_id,
            status: "running",
            input_json: &input_json,
            created_by: (!input.created_by.is_empty()).then_some(input.created_by),
            replay_mode: (!input.replay_mode.is_empty()).then_some(input.replay_mode),
            validation_evidence_level: evidence_level,
            parent_run_id: None,
            parent_node_id: None,
            parent_link_kind: None,
            workflow_rollout_id: (!input.workflow_rollout_id.is_empty())
                .then_some(input.workflow_rollout_id),
            workflow_rollout_variant: (!input.workflow_rollout_variant.is_empty())
                .then_some(input.workflow_rollout_variant),
            trace_id: &trace_id,
            workflow_id: run_workflow_id,
            trigger_kind,
        },
    )
    .await
    .map_err(|_| RawStartError::Internal)?;

    db_rl::record_run_actor_tx(&mut tx, &run_id, "", "service", input.service_principal)
        .await
        .map_err(|_| RawStartError::Internal)?;

    if !input.idempotency_key.is_empty() {
        let claimed = db_rl::claim_start_idempotency_key_tx(
            &mut tx,
            input.org_id,
            input.idempotency_key,
            &run_id,
            (!input.idempotency_request_hash.is_empty())
                .then_some(input.idempotency_request_hash),
            (!input.idempotency_actor.is_empty()).then_some(input.idempotency_actor),
        )
        .await
        .map_err(|_| RawStartError::Internal)?;
        if claimed == 0 {
            let orig = db_rl::get_start_idempotency_run(pool, input.org_id, input.idempotency_key)
                .await
                .map_err(|_| RawStartError::Internal)?
                .ok_or(RawStartError::Internal)?;
            return Err(RawStartError::IdempotencyReplay {
                run_id: orig.run_id,
                request_hash: orig.request_hash,
                actor: orig.actor,
            });
        }
    }

    if !input.trigger_event_id.is_empty() {
        let claimed = db_rl::claim_trigger_event_start_tx(
            &mut tx,
            input.org_id,
            input.trigger_event_id,
            &run_id,
        )
        .await
        .map_err(|_| RawStartError::Internal)?;
        if claimed == 0 {
            return Err(RawStartError::TriggerEventConflict);
        }
    }

    let published_at = Utc::now();
    let mut node_rows = Vec::with_capacity(input.workflow.nodes.len());
    for node in &input.workflow.nodes {
        let is_root = roots.contains(node.id.as_str());
        node_rows.push(NewRunNodeRow {
            id: Uuid::new_v4().to_string(),
            run_id: run_id.clone(),
            org_id: input.org_id.to_owned(),
            node_id: node.id.clone(),
            status: if is_root {
                "queued".to_owned()
            } else {
                "pending".to_owned()
            },
            attempts: if is_root { 1 } else { 0 },
            state_json: json!({}),
            queue_publication_repair_after: is_root.then_some(published_at),
            queue_publication_generation: if is_root { 1 } else { 0 },
        });
    }
    db_rl::insert_run_nodes_tx(&mut tx, &node_rows)
        .await
        .map_err(|_| RawStartError::Internal)?;

    let mut started_fields = Map::new();
    started_fields.insert("workflowVersionId".to_owned(), json!(version_id));
    if !input.workflow_rollout_id.is_empty() {
        started_fields.insert(
            "workflowRolloutId".to_owned(),
            json!(input.workflow_rollout_id),
        );
        started_fields.insert(
            "workflowRolloutVariant".to_owned(),
            json!(input.workflow_rollout_variant),
        );
    }
    if input.draft_test.is_some() {
        started_fields.insert("draftTest".to_owned(), json!("true"));
    }

    let started_actor = if !input.started_by.is_empty() {
        input.started_by
    } else if !input.service_principal.is_empty() {
        input.service_principal
    } else {
        input.created_by
    };
    let started_at = Utc::now();
    let mut event_rows = vec![NewRunEventRow {
        id: new_uuid_v7(),
        run_id: run_id.clone(),
        org_id: input.org_id.to_owned(),
        node_id: None,
        event_type: "run.started".to_owned(),
        payload: Value::Object(started_fields),
        created_at: started_at,
        actor: run_event_actor_id(started_actor).to_owned(),
    }];

    let mut root_index = 0i64;
    for node in &input.workflow.nodes {
        if !roots.contains(node.id.as_str()) {
            continue;
        }
        root_index += 1;
        event_rows.push(NewRunEventRow {
            id: new_uuid_v7(),
            run_id: run_id.clone(),
            org_id: input.org_id.to_owned(),
            node_id: Some(node.id.clone()),
            event_type: "node.queued".to_owned(),
            payload: json!({}),
            created_at: started_at + ChronoDuration::milliseconds(root_index),
            actor: ENGINE_ACTOR_ID.to_owned(),
        });
    }
    db_rl::insert_run_events_tx(&mut tx, &event_rows)
        .await
        .map_err(|_| RawStartError::Internal)?;

    let ready = roots.len().max(1) as i32;
    db_rl::notify_wake_tx(&mut tx, &run_id, ready)
        .await
        .map_err(|_| RawStartError::Internal)?;
    db_rl::notify_run_events_tx(&mut tx, &run_id)
        .await
        .map_err(|_| RawStartError::Internal)?;
    tx.commit().await.map_err(|_| RawStartError::Internal)?;
    Ok(run_id)
}

pub async fn admit_and_start_run(
    state: &AppState,
    pool: &PgPool,
    req: StartAdmissionRequest,
) -> Result<StartAdmissionResult, StartFailure> {
    let mut req_hash = String::new();
    let mut actor = String::new();
    if !req.idempotency_key.is_empty() {
        actor = start_actor(&req.created_by, &req.service_principal);
        let mode = if req.draft_test.is_some() {
            "draft_test"
        } else {
            "start"
        };
        let step_node = req
            .draft_test
            .as_ref()
            .map(|d| d.step_node_id.as_str())
            .unwrap_or("");
        req_hash = start_request_hash(
            &actor,
            mode,
            req.by_workflow_id,
            req.pin_version,
            req.version_requested,
            &req.workflow,
            &req.requested_version_id,
            "",
            step_node,
            req.input.as_ref(),
        )
        .map_err(|_| StartFailure::Internal)?;

        if let Some(orig) =
            db_rl::get_start_idempotency_run(pool, &req.org_id, &req.idempotency_key)
                .await
                .map_err(|_| StartFailure::Internal)?
        {
            if !idempotency_matches(
                orig.request_hash.as_deref(),
                orig.actor.as_deref(),
                &req_hash,
                &actor,
            ) {
                return Err(StartFailure::Rejection {
                    code: CODE_IDEMPOTENCY_MISMATCH,
                    message: "idempotency key was already used with a different request".to_owned(),
                    issues: Vec::new(),
                    workflow_status: String::new(),
                });
            }
            return Ok(StartAdmissionResult {
                run_id: orig.run_id,
                workflow_id: req.workflow.id.clone(),
                binding: WorkflowVersionBinding {
                    version_id: String::new(),
                    bound: false,
                },
                replayed: true,
            });
        }
    }

    let mut wf = req.workflow;
    let mut rollout_assignment: Option<RolloutAssignment> = None;
    let pinned = req.pin_version && !req.requested_version_id.is_empty();
    if !wf.id.is_empty() && !pinned && req.draft_test.is_none() {
        let assign_key = Uuid::new_v4().to_string();
        if let Some(assigned) =
            resolve_workflow_rollout_assignment(pool, &req.org_id, &wf.id, &assign_key)
                .await
                .map_err(|_| StartFailure::Internal)?
        {
            wf = assigned.workflow.clone();
            rollout_assignment = Some(assigned);
        }
    }

    let validation = validate_workflow_stored(&wf);
    if !validation.valid {
        return Err(StartFailure::Rejection {
            code: CODE_VALIDATION_FAILED,
            message: "Validation failed".to_owned(),
            issues: validation.issues,
            workflow_status: String::new(),
        });
    }

    let prod = is_production(&|k| std::env::var(k).unwrap_or_default());
    if prod {
        let readiness = evaluate_workflow_readiness(
            pool,
            state.master_keys.as_ref(),
            &req.org_id,
            &wf,
        )
        .await
        .map_err(|_| StartFailure::Internal)?;
        if readiness.status == "fail" {
            return Err(StartFailure::Rejection {
                code: CODE_NOT_PRODUCTION_READY,
                message: "Workflow not production-ready".to_owned(),
                issues: Vec::new(),
                workflow_status: String::new(),
            });
        }
    }

    if !wf.id.is_empty()
        && let Some(status) = db_rl::get_workflow_breaker_status(pool, &req.org_id, &wf.id)
            .await
            .map_err(|_| StartFailure::Internal)?
        && status != "active"
    {
        let code = match status.as_str() {
            WORKFLOW_STATUS_PAUSED_CIRCUIT_BREAKER => CODE_CIRCUIT_PAUSED,
            WORKFLOW_STATUS_PAUSED_MANUAL => CODE_WORKFLOW_PAUSED,
            _ => CODE_UPSTREAM_DEGRADED,
        };
        return Err(StartFailure::Rejection {
            code,
            message: "Workflow is paused — resume it before starting new runs".to_owned(),
            issues: Vec::new(),
            workflow_status: status,
        });
    }

    let binding = if let Some(ref assigned) = rollout_assignment {
        WorkflowVersionBinding {
            version_id: assigned.version_id.clone(),
            bound: true,
        }
    } else {
        match resolve_workflow_version_binding(
            pool,
            &req.org_id,
            &wf,
            &req.requested_version_id,
        )
        .await
        {
            Ok(b) => b,
            Err(BindingError::Mismatch) => {
                return Err(StartFailure::Rejection {
                    code: CODE_VERSION_MISMATCH,
                    message: "The requested workflow version does not match the submitted workflow"
                        .to_owned(),
                    issues: Vec::new(),
                    workflow_status: String::new(),
                });
            }
            Err(BindingError::Internal) => return Err(StartFailure::Internal),
        }
    };

    if !binding.bound && load_org_bool(pool, &req.org_id, "runs.requireSavedWorkflow").await {
        return Err(StartFailure::Rejection {
            code: CODE_ADHOC_DISABLED,
            message: "Ad-hoc workflows are disabled. Save the workflow first.".to_owned(),
            issues: Vec::new(),
            workflow_status: String::new(),
        });
    }

    let (wf_ver_id, replay_mode) = if req.draft_test.is_some() {
        ("", "validation")
    } else {
        (binding.version_id.as_str(), "")
    };
    let (rollout_id, rollout_variant) = match rollout_assignment.as_ref() {
        Some(a) => (a.rollout.id.as_str(), a.variant.as_str()),
        None => ("", ""),
    };

    match start_run(
        pool,
        RawStartInput {
            org_id: &req.org_id,
            workflow: &wf,
            workflow_version_id: wf_ver_id,
            input: req.input,
            created_by: &req.created_by,
            started_by: "",
            service_principal: &req.service_principal,
            replay_mode,
            trigger_event_id: "",
            idempotency_key: &req.idempotency_key,
            idempotency_request_hash: &req_hash,
            idempotency_actor: &actor,
            workflow_rollout_id: rollout_id,
            workflow_rollout_variant: rollout_variant,
            source_trigger_event_id: &req.source_trigger_event_id,
            draft_test: req.draft_test.as_ref(),
        },
    )
    .await
    {
        Ok(run_id) => Ok(StartAdmissionResult {
            run_id,
            workflow_id: wf.id,
            binding,
            replayed: false,
        }),
        Err(RawStartError::IdempotencyReplay {
            run_id,
            request_hash: stored_h,
            actor: stored_a,
        }) => {
            if !idempotency_matches(stored_h.as_deref(), stored_a.as_deref(), &req_hash, &actor) {
                return Err(StartFailure::Rejection {
                    code: CODE_IDEMPOTENCY_MISMATCH,
                    message: "idempotency key was already used with a different request".to_owned(),
                    issues: Vec::new(),
                    workflow_status: String::new(),
                });
            }
            Ok(StartAdmissionResult {
                run_id,
                workflow_id: wf.id,
                binding,
                replayed: true,
            })
        }
        Err(RawStartError::InputInvalid(errs)) => Err(StartFailure::InputInvalid(errs)),
        Err(RawStartError::SourceGone) => Err(StartFailure::SourceGone),
        Err(RawStartError::TriggerEventConflict) => Err(StartFailure::TriggerEventConflict),
        Err(RawStartError::Internal) => Err(StartFailure::Internal),
    }
}

/* --------------------- Run Cancellation & Cascade ------------------------- */

pub enum CancelRunError {
    AlreadyTerminal,
    Internal,
}

fn is_terminal_run_status(status: &str) -> bool {
    matches!(status, "succeeded" | "failed" | "cancelled" | "timed_out")
}

fn safe_persist_value(value: &Value, max_bytes: usize) -> Value {
    let raw = safe_persist_payload(value, &[], Some(max_bytes));
    serde_json::from_str(&raw).unwrap_or_else(|_| json!({}))
}

async fn cancel_run_single(
    pool: &PgPool,
    run_id: &str,
    actor: &str,
    reason: Option<&Value>,
) -> Result<String, CancelRunError> {
    let reason_val = reason.cloned().unwrap_or_else(|| json!({}));
    let cancelled_at = Utc::now();
    let state_json = safe_persist_value(&json!({ "cancelled": reason_val }), STATE_JSON_MAX_BYTES);
    let event_json = safe_persist_value(&reason_val, EVENT_PAYLOAD_MAX_BYTES);

    let mut tx = pool.begin().await.map_err(|_| CancelRunError::Internal)?;
    db_rl::acquire_run_completion_lock_tx(&mut tx, run_id)
        .await
        .map_err(|_| CancelRunError::Internal)?;
    let Some(owner) = db_rl::get_run_owner_tx(&mut tx, run_id)
        .await
        .map_err(|_| CancelRunError::Internal)?
    else {
        return Err(CancelRunError::AlreadyTerminal);
    };
    let cancelled = db_rl::cancel_run_tx(&mut tx, run_id)
        .await
        .map_err(|_| CancelRunError::Internal)?;
    if cancelled == 0 {
        return Err(CancelRunError::AlreadyTerminal);
    }
    db_rl::cancel_run_nodes_tx(&mut tx, run_id, &state_json, cancelled_at)
        .await
        .map_err(|_| CancelRunError::Internal)?;

    let event = NewRunEventRow {
        id: new_uuid_v7(),
        run_id: run_id.to_owned(),
        org_id: owner.org_id.clone(),
        node_id: None,
        event_type: "run.cancelled".to_owned(),
        payload: event_json,
        created_at: cancelled_at,
        actor: run_event_actor_id(actor).to_owned(),
    };
    db_rl::insert_run_events_tx(&mut tx, &[event])
        .await
        .map_err(|_| CancelRunError::Internal)?;
    db_rl::notify_run_cancel_tx(&mut tx, run_id)
        .await
        .map_err(|_| CancelRunError::Internal)?;
    db_rl::notify_run_events_tx(&mut tx, run_id)
        .await
        .map_err(|_| CancelRunError::Internal)?;
    tx.commit().await.map_err(|_| CancelRunError::Internal)?;
    Ok(owner.org_id)
}

pub async fn cancel_run_with_result(
    pool: &PgPool,
    run_id: &str,
    actor: &str,
    reason: Option<&Value>,
) -> Result<usize, CancelRunError> {
    let org_id = cancel_run_single(pool, run_id, actor, reason).await?;

    let cancelled_children = tokio::time::timeout(SUBWORKFLOW_CANCEL_CASCADE_TIMEOUT, async {
        let mut queue = VecDeque::new();
        let mut visited = HashSet::new();
        queue.push_back(run_id.to_owned());
        visited.insert(run_id.to_owned());
        let mut count = 0usize;

        while let Some(parent_id) = queue.pop_front() {
            let Ok(children) = db_rl::list_subworkflow_children(pool, &org_id, &parent_id).await
            else {
                continue;
            };
            for child in children {
                if visited.contains(&child.id) || visited.len() >= SUBWORKFLOW_CANCEL_CASCADE_MAX_NODES
                {
                    continue;
                }
                visited.insert(child.id.clone());
                queue.push_back(child.id.clone());
                if is_terminal_run_status(&child.status) && child.status != "failed" {
                    continue;
                }
                let child_reason = json!({
                    "reason": "parent_run_cancelled",
                    "parentRunId": run_id,
                });
                if cancel_run_single(pool, &child.id, actor, Some(&child_reason))
                    .await
                    .is_ok()
                {
                    count += 1;
                }
            }
        }
        count
    })
    .await
    .unwrap_or(0);

    Ok(cancelled_children)
}

/* --------------------- Tool Approval Decision ----------------------------- */

pub enum ToolApprovalError {
    NotFound,
    SelfApproval,
    Stale,
    Conflict,
    Internal,
}

pub async fn decide_tool_approval(
    pool: &PgPool,
    org_id: &str,
    approval_id: &str,
    actor: &str,
    params_digest: &str,
    status: &str,
) -> Result<(ToolApprovalRow, bool), ToolApprovalError> {
    if actor.is_empty()
        || (status != TOOL_APPROVAL_APPROVED && status != TOOL_APPROVAL_DENIED)
    {
        return Err(ToolApprovalError::Conflict);
    }
    let Some(initial) = db_rl::get_tool_approval_for_org(pool, org_id, approval_id)
        .await
        .map_err(|_| ToolApprovalError::Internal)?
    else {
        return Err(ToolApprovalError::NotFound);
    };

    let mut tx = pool.begin().await.map_err(|_| ToolApprovalError::Internal)?;
    db_rl::acquire_run_completion_lock_tx(&mut tx, &initial.run_id)
        .await
        .map_err(|_| ToolApprovalError::Internal)?;
    let Some(row) = db_rl::get_tool_approval_for_org_tx(&mut tx, org_id, approval_id)
        .await
        .map_err(|_| ToolApprovalError::Internal)?
    else {
        return Err(ToolApprovalError::NotFound);
    };

    let require_second_person = load_approvals_require_second_person_tx(&mut tx, org_id)
        .await
        .map_err(|_| ToolApprovalError::Internal)?;
    if require_second_person && row.requester_ids.iter().any(|r| r == actor) {
        return Err(ToolApprovalError::SelfApproval);
    }
    if row.status == status && row.decided_by.as_deref() == Some(actor) {
        return Ok((row, true));
    }
    if row.params_digest != params_digest {
        return Err(ToolApprovalError::Stale);
    }

    let decided = db_rl::decide_tool_approval_tx(
        &mut tx,
        org_id,
        &row.id,
        status,
        actor,
        params_digest,
        require_second_person,
    )
    .await
    .map_err(|_| ToolApprovalError::Internal)?;
    if decided == 0 {
        return Err(ToolApprovalError::Conflict);
    }

    let Some(run_node_row_id) =
        db_rl::requeue_tool_approval_node_tx(&mut tx, &row.run_id, &row.node_id, &row.id)
            .await
            .map_err(|_| ToolApprovalError::Internal)?
    else {
        return Err(ToolApprovalError::Conflict);
    };
    db_rl::delete_wakeup_tx(&mut tx, &run_node_row_id)
        .await
        .map_err(|_| ToolApprovalError::Internal)?;

    let payload = safe_persist_value(
        &json!({ "approvalId": row.id, "tool": row.tool }),
        EVENT_PAYLOAD_MAX_BYTES,
    );
    let event = NewRunEventRow {
        id: new_uuid_v7(),
        run_id: row.run_id.clone(),
        org_id: row.org_id.clone(),
        node_id: Some(row.node_id.clone()),
        event_type: format!("tool_approval.{status}"),
        payload,
        created_at: Utc::now(),
        actor: run_event_actor_id(actor).to_owned(),
    };
    db_rl::insert_run_events_tx(&mut tx, &[event])
        .await
        .map_err(|_| ToolApprovalError::Internal)?;
    db_rl::notify_wake_tx(&mut tx, &row.run_id, 1)
        .await
        .map_err(|_| ToolApprovalError::Internal)?;
    db_rl::notify_run_events_tx(&mut tx, &row.run_id)
        .await
        .map_err(|_| ToolApprovalError::Internal)?;
    tx.commit().await.map_err(|_| ToolApprovalError::Internal)?;
    Ok((row, false))
}

/* --------------------- Workflow Resume & Backfill ------------------------- */

#[derive(Debug, Clone, Default)]
pub struct BackfillOutcome {
    pub backfilled: usize,
    pub failed: usize,
    pub discarded: usize,
    pub remaining: usize,
}

pub enum ResumeWorkflowError {
    NotFound,
    BreakerNeedsPerson,
    NotResumable(String),
    Internal,
}

fn is_person_mode(mode: Mode) -> bool {
    matches!(mode, Mode::DevHeaders | Mode::Supabase | Mode::JanuslySession)
}

pub async fn resume_workflow(
    pool: &PgPool,
    ctx: &AuthContext,
    workflow_id: &str,
) -> Result<(BackfillOutcome, String), ResumeWorkflowError> {
    let mut tx = pool.begin().await.map_err(|_| ResumeWorkflowError::Internal)?;
    let Some(status) = db_rl::lock_workflow_pause_state_tx(&mut tx, &ctx.org_id, workflow_id)
        .await
        .map_err(|_| ResumeWorkflowError::Internal)?
    else {
        return Err(ResumeWorkflowError::NotFound);
    };

    let actor = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let lifted = match status.as_str() {
        "active" => String::new(),
        WORKFLOW_STATUS_PAUSED_MANUAL | WORKFLOW_STATUS_PAUSED_CIRCUIT_BREAKER => {
            if status == WORKFLOW_STATUS_PAUSED_CIRCUIT_BREAKER && !is_person_mode(ctx.mode) {
                return Err(ResumeWorkflowError::BreakerNeedsPerson);
            }
            if status == WORKFLOW_STATUS_PAUSED_MANUAL
                && let Some(degraded) =
                    db_rl::get_degraded_upstream_for_workflow_tx(&mut tx, &ctx.org_id, workflow_id)
                        .await
                        .map_err(|_| ResumeWorkflowError::Internal)?
            {
                let reason = format!(
                    "Upstream \"{}\" degraded ({})",
                    degraded.name, degraded.last_status
                );
                db_rl::set_workflow_pause_state_tx(
                    &mut tx,
                    &ctx.org_id,
                    workflow_id,
                    WORKFLOW_STATUS_PAUSED_UPSTREAM,
                    Some(&reason),
                )
                .await
                .map_err(|_| ResumeWorkflowError::Internal)?;
                let audit_id = Uuid::new_v4().to_string();
                let meta = json!({
                    "via": "operator_resume",
                    "sourceName": degraded.name,
                    "status": degraded.last_status,
                });
                insert_audit_log_row_tx(
                    &mut tx,
                    NewAuditLog {
                        id: &audit_id,
                        org_id: &ctx.org_id,
                        user_id: actor,
                        action: "workflow.paused.upstream",
                        target_type: Some("workflow"),
                        target_id: Some(workflow_id),
                        metadata: &meta,
                    },
                )
                .await
                .map_err(|_| ResumeWorkflowError::Internal)?;
                tx.commit()
                    .await
                    .map_err(|_| ResumeWorkflowError::Internal)?;
                return Err(ResumeWorkflowError::NotResumable(
                    WORKFLOW_STATUS_PAUSED_UPSTREAM.to_owned(),
                ));
            }

            db_rl::set_workflow_pause_state_tx(&mut tx, &ctx.org_id, workflow_id, "active", None)
                .await
                .map_err(|_| ResumeWorkflowError::Internal)?;
            if status == WORKFLOW_STATUS_PAUSED_CIRCUIT_BREAKER {
                let audit_id = Uuid::new_v4().to_string();
                let meta = json!({ "via": "operator_resume" });
                insert_audit_log_row_tx(
                    &mut tx,
                    NewAuditLog {
                        id: &audit_id,
                        org_id: &ctx.org_id,
                        user_id: actor,
                        action: "workflow.circuit_breaker.resumed",
                        target_type: Some("workflow"),
                        target_id: Some(workflow_id),
                        metadata: &meta,
                    },
                )
                .await
                .map_err(|_| ResumeWorkflowError::Internal)?;
            }
            status
        }
        WORKFLOW_STATUS_PAUSED_UPSTREAM => {
            let resumed =
                db_rl::resume_upstream_paused_workflow_tx(&mut tx, &ctx.org_id, workflow_id)
                    .await
                    .map_err(|_| ResumeWorkflowError::Internal)?;
            if resumed.is_empty() {
                return Err(ResumeWorkflowError::NotResumable(status));
            }
            let audit_id = Uuid::new_v4().to_string();
            let meta = json!({ "via": "operator_resume_orphan" });
            insert_audit_log_row_tx(
                &mut tx,
                NewAuditLog {
                    id: &audit_id,
                    org_id: &ctx.org_id,
                    user_id: actor,
                    action: "workflow.resumed.upstream",
                    target_type: Some("workflow"),
                    target_id: Some(workflow_id),
                    metadata: &meta,
                },
            )
            .await
            .map_err(|_| ResumeWorkflowError::Internal)?;
            status
        }
        _ => return Err(ResumeWorkflowError::NotResumable(status)),
    };

    tx.commit()
        .await
        .map_err(|_| ResumeWorkflowError::Internal)?;

    let outcome = backfill_buffered_trigger_events(pool, &ctx.org_id, workflow_id, &ctx.user_id)
        .await
        .unwrap_or_default();
    Ok((outcome, lifted))
}

async fn backfill_buffered_trigger_events(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
    user_id: &str,
) -> Result<BackfillOutcome, sqlx::Error> {
    let mut outcome = BackfillOutcome::default();
    let claim_token = Uuid::new_v4().to_string();
    let claimed = db_rl::claim_buffered_trigger_events(
        pool,
        org_id,
        workflow_id,
        &claim_token,
        BACKFILL_PAGE_LIMIT,
    )
    .await?;

    if !claimed.is_empty() {
        let latest = db_rl::get_latest_workflow_version_dag(pool, org_id, workflow_id).await?;
        let parsed_latest = latest
            .as_ref()
            .and_then(|v| parse_workflow(v.dag_json.0.get().as_bytes()).ok());
        if let (Some(ver), Some(wf)) = (latest, parsed_latest) {
            for (idx, event) in claimed.iter().enumerate() {
                let status = db_rl::get_workflow_breaker_status(pool, org_id, workflow_id)
                    .await
                    .ok()
                    .flatten();
                if status.as_deref() != Some("active") {
                    let rest_ids: Vec<String> =
                        claimed[idx..].iter().map(|e| e.id.clone()).collect();
                    let _ = db_rl::release_buffered_trigger_event_claims(
                        pool,
                        org_id,
                        &claim_token,
                        &rest_ids,
                    )
                    .await;
                    break;
                }

                let event_payload: Value = serde_json::from_str::<Value>(event.payload_json.0.get())
                    .ok()
                    .and_then(|v| v.get("event").cloned())
                    .unwrap_or(Value::Null);
                let run_input = json!({
                    "triggeredBy": "webhook_received",
                    "triggerEventId": event.id,
                    "event": event_payload,
                    "backfilled": true,
                });

                let mut chosen_wf = wf.clone();
                let mut chosen_ver_id = ver.id.clone();
                let mut rollout_id = String::new();
                let mut rollout_variant = String::new();
                if let (Some(rid), Some(rvar), Some(cap_ver_id)) = (
                    event.workflow_rollout_id.as_deref(),
                    event.workflow_rollout_variant.as_deref(),
                    event.workflow_version_id.as_deref(),
                ) && let Ok(Some(cap)) =
                    db_rl::get_workflow_version_any_workflow(pool, org_id, cap_ver_id).await
                    && let Ok(cap_wf) = parse_workflow(cap.dag_json.0.get().as_bytes())
                {
                    chosen_wf = cap_wf;
                    chosen_ver_id = cap_ver_id.to_owned();
                    rollout_id = rid.to_owned();
                    rollout_variant = rvar.to_owned();
                }

                match start_run(
                    pool,
                    RawStartInput {
                        org_id,
                        workflow: &chosen_wf,
                        workflow_version_id: &chosen_ver_id,
                        input: Some(run_input),
                        created_by: user_id,
                        started_by: "",
                        service_principal: "",
                        replay_mode: "",
                        trigger_event_id: &event.id,
                        idempotency_key: "",
                        idempotency_request_hash: "",
                        idempotency_actor: "",
                        workflow_rollout_id: &rollout_id,
                        workflow_rollout_variant: &rollout_variant,
                        source_trigger_event_id: "",
                        draft_test: None,
                    },
                )
                .await
                {
                    Ok(_) => outcome.backfilled += 1,
                    Err(RawStartError::TriggerEventConflict) => {}
                    Err(RawStartError::InputInvalid(_)) => {
                        outcome.failed += 1;
                        if db_rl::fail_claimed_trigger_event(
                            pool,
                            org_id,
                            &event.id,
                            &claim_token,
                            "input_invalid",
                        )
                        .await
                        .is_ok()
                        {
                            outcome.discarded += 1;
                        } else {
                            let _ = db_rl::release_buffered_trigger_event_claims(
                                pool,
                                org_id,
                                &claim_token,
                                std::slice::from_ref(&event.id),
                            )
                            .await;
                        }
                    }
                    Err(_) => {
                        outcome.failed += 1;
                        let _ = db_rl::release_buffered_trigger_event_claims(
                            pool,
                            org_id,
                            &claim_token,
                            std::slice::from_ref(&event.id),
                        )
                        .await;
                    }
                }
            }
        } else {
            let all_ids: Vec<String> = claimed.iter().map(|e| e.id.clone()).collect();
            let _ = db_rl::release_buffered_trigger_event_claims(
                pool,
                org_id,
                &claim_token,
                &all_ids,
            )
            .await;
            outcome.failed = claimed.len();
        }
    }

    let remaining = db_rl::count_buffered_trigger_events(pool, org_id, workflow_id).await?;
    outcome.remaining = remaining.max(0) as usize;
    let _ = db_org::get_org_config_value;
    Ok(outcome)
}
