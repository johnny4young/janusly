use axum::body::{Body, to_bytes};
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use chrono::{SecondsFormat, Utc};
use janusly_core::drills::{DrillOutcomeFacts, build_recovery_drill_outcome};
use janusly_core::hookwire::short_org_hash;
use janusly_core::orgconfig::scrub_secret_shapes;
use janusly_core::productsurface::{
    BUILTIN_SNIPPET_PREFIX, EXTERNAL_RUNTIME_BODY_MAX_BYTES, EXTERNAL_RUNTIME_CREDENTIAL_MAX,
    EXTERNAL_RUNTIME_NAME_MAX, LoopProgressSummary, ONBOARDING_STEPS, SolutionPack,
    builtin_snippet_exists, builtin_snippets, compose_onboarding_state,
    external_identity_sensitive, get_solution_pack, hidden_onboarding_state,
    is_valid_external_runtime_key, onboarding_step_order, parse_external_runtime_event,
    parse_recovery_drill_provenance, safe_external_evidence, safe_external_payload, solution_packs,
    verify_external_runtime_signature,
};
use janusly_core::rbac::Role;
use janusly_core::wire::{
    format_millis_utc, format_rfc3339_nano, format_rfc3339_nano_local, raw_or_null,
};
use janusly_core::workflow::{
    canonical_workflow_document, extract_workflow_schedules, parse_workflow,
};
use janusly_core::workflow_validate::{
    SnippetMutationBody, VERSION_SOURCE_EDITOR, validate_snippet_body,
};
use janusly_db::credentials::{NewAuditLog, insert_audit_log_row};
use janusly_db::org_admin as db_org;
use janusly_db::productsurface::{
    self as db_ps, ExternalEventRecordInput, ExternalRecordOutcome, ExternalRecoveryCaseRow,
    ExternalRunRow, ExternalRunStepRow, ExternalRuntimeConnectionRow, ExternalWorkflowRow,
    SnippetRow,
};
use janusly_db::recovery_extra as db_rec_extra;
use janusly_db::runs as db_runs;
use janusly_db::slack_interactions as db_slack;
use janusly_db::workflow_lifecycle::{self as db_wl, SaveWorkflowVersionParams, ScheduleSyncEntry};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::{AuthContext, RouteGate};
use crate::response::{OpResult, write_unversioned, write_versioned};
use crate::routes::authenticate_and_gate;
use crate::routes::credentials::{has_credential_secret_ref, resolve_credential_secret_ref};
use crate::{AppState, RequestId};

const MAX_BODY_BYTES: usize = 1 << 20;
const SNIPPET_BODY_MAX_BYTES: usize = 256 << 10;

const SNIPPETS_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("snippets.read"),
};
const SNIPPETS_WRITE_GATE: RouteGate = RouteGate {
    role: Some(Role::Admin),
    permission: Some("snippets.write"),
};
const SNIPPETS_INSERTED_GATE: RouteGate = RouteGate {
    role: Some(Role::Editor),
    permission: Some("snippets.read"),
};
const PACKS_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("packs.read"),
};
const PACKS_INSTALL_GATE: RouteGate = RouteGate {
    role: Some(Role::Editor),
    permission: Some("packs.install"),
};
const ONBOARDING_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("onboarding.read"),
};
const ONBOARDING_WRITE_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("onboarding.write"),
};
const DLQ_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("dlq.read"),
};
const EXT_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("external-runtimes.read"),
};
const EXT_WRITE_GATE: RouteGate = RouteGate {
    role: Some(Role::Admin),
    permission: Some("external-runtimes.write"),
};

/* ----------------------------- snippets ----------------------------- */

fn custom_snippet_view(row: &SnippetRow) -> Value {
    let tags: Value = serde_json::from_str(row.tags.0.get()).unwrap_or(Value::Null);
    let nodes: Value = serde_json::from_str(row.nodes_json.0.get()).unwrap_or(Value::Null);
    let edges: Value = serde_json::from_str(row.edges_json.0.get()).unwrap_or(Value::Null);
    json!({
        "builtin": false,
        "category": row.category,
        "createdAt": format_millis_utc(row.created_at),
        "description": row.description,
        "edges": edges,
        "entryNodeId": row.entry_node_id,
        "id": row.id,
        "name": row.name,
        "nodes": nodes,
        "tags": tags,
        "updatedAt": format_millis_utc(row.updated_at),
    })
}

pub async fn list_snippets(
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
        SNIPPETS_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    let Ok(custom) = db_ps::list_snippets(pool, &ctx.org_id).await else {
        return write_unversioned(OpResult::internal_error());
    };
    let mut views = Vec::with_capacity(builtin_snippets().len() + custom.len());
    views.extend(builtin_snippets().iter().cloned());
    for row in &custom {
        views.push(custom_snippet_view(row));
    }
    write_unversioned(OpResult::ok(&json!({ "snippets": views })))
}

pub async fn create_snippet(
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
        SNIPPETS_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    let Ok(bytes) = to_bytes(body, SNIPPET_BODY_MAX_BYTES).await else {
        return write_unversioned(OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "snippet_invalid",
            "invalid snippet body",
            None,
        ));
    };
    let Ok(mut parsed) = serde_json::from_slice::<SnippetMutationBody>(&bytes) else {
        return write_unversioned(OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "snippet_invalid",
            "invalid snippet body",
            None,
        ));
    };
    if let Err(msg) = validate_snippet_body(&mut parsed) {
        return write_unversioned(OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "snippet_invalid",
            msg,
            None,
        ));
    }
    if let Ok(Some(_)) = db_ps::find_snippet_by_name(pool, &ctx.org_id, &parsed.name).await {
        return write_unversioned(OpResult::error(
            StatusCode::CONFLICT,
            "snippet_name_exists",
            "A snippet with that name already exists",
            None,
        ));
    }
    let Ok(tags_json) = serde_json::to_string(&parsed.tags) else {
        return write_unversioned(OpResult::internal_error());
    };
    let Ok(nodes_json) = serde_json::to_string(&parsed.nodes) else {
        return write_unversioned(OpResult::internal_error());
    };
    let Ok(edges_json) = serde_json::to_string(&parsed.edges) else {
        return write_unversioned(OpResult::internal_error());
    };
    let entry_node_id = (!parsed.entry_node_id.is_empty()).then_some(parsed.entry_node_id.as_str());
    let actor = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let snippet_id = Uuid::new_v4().to_string();
    let Ok(row) = db_ps::insert_snippet(
        pool,
        &snippet_id,
        &ctx.org_id,
        &parsed.name,
        &parsed.description,
        &parsed.category,
        &tags_json,
        &nodes_json,
        &edges_json,
        entry_node_id,
        actor,
    )
    .await
    else {
        return write_unversioned(OpResult::internal_error());
    };

    let audit_id = Uuid::new_v4().to_string();
    let meta = json!({
        "name": row.name,
        "category": row.category,
        "nodeCount": parsed.nodes.len(),
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor,
            action: "snippet.created",
            target_type: Some("snippet"),
            target_id: Some(&row.id),
            metadata: &meta,
        },
    )
    .await;

    write_unversioned(OpResult::ok_status(
        StatusCode::CREATED,
        &json!({ "snippet": custom_snippet_view(&row) }),
    ))
}

pub async fn update_snippet(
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
        SNIPPETS_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    if id.starts_with(BUILTIN_SNIPPET_PREFIX) {
        return write_unversioned(OpResult::error(
            StatusCode::CONFLICT,
            "snippet_builtin_immutable",
            "Built-in snippets are read-only",
            None,
        ));
    }

    let Ok(bytes) = to_bytes(body, SNIPPET_BODY_MAX_BYTES).await else {
        return write_unversioned(OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "snippet_invalid",
            "invalid snippet body",
            None,
        ));
    };
    let Ok(mut parsed) = serde_json::from_slice::<SnippetMutationBody>(&bytes) else {
        return write_unversioned(OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "snippet_invalid",
            "invalid snippet body",
            None,
        ));
    };
    if let Err(msg) = validate_snippet_body(&mut parsed) {
        return write_unversioned(OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "snippet_invalid",
            msg,
            None,
        ));
    }
    if let Ok(Some(clash)) = db_ps::find_snippet_by_name(pool, &ctx.org_id, &parsed.name).await
        && clash.id != id
    {
        return write_unversioned(OpResult::error(
            StatusCode::CONFLICT,
            "snippet_name_exists",
            "A snippet with that name already exists",
            None,
        ));
    }
    let Ok(tags_json) = serde_json::to_string(&parsed.tags) else {
        return write_unversioned(OpResult::internal_error());
    };
    let Ok(nodes_json) = serde_json::to_string(&parsed.nodes) else {
        return write_unversioned(OpResult::internal_error());
    };
    let Ok(edges_json) = serde_json::to_string(&parsed.edges) else {
        return write_unversioned(OpResult::internal_error());
    };
    let entry_node_id = (!parsed.entry_node_id.is_empty()).then_some(parsed.entry_node_id.as_str());
    let Ok(Some(row)) = db_ps::update_snippet(
        pool,
        &ctx.org_id,
        &id,
        &parsed.name,
        &parsed.description,
        &parsed.category,
        &tags_json,
        &nodes_json,
        &edges_json,
        entry_node_id,
    )
    .await
    else {
        return write_unversioned(OpResult::error(
            StatusCode::NOT_FOUND,
            "snippet_not_found",
            "Snippet not found",
            None,
        ));
    };

    let audit_id = Uuid::new_v4().to_string();
    let actor = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let meta = json!({ "name": row.name, "category": row.category });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor,
            action: "snippet.updated",
            target_type: Some("snippet"),
            target_id: Some(&id),
            metadata: &meta,
        },
    )
    .await;

    write_unversioned(OpResult::ok(
        &json!({ "snippet": custom_snippet_view(&row) }),
    ))
}

pub async fn delete_snippet(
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
        SNIPPETS_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    if id.starts_with(BUILTIN_SNIPPET_PREFIX) {
        return write_unversioned(OpResult::error(
            StatusCode::CONFLICT,
            "snippet_builtin_immutable",
            "Built-in snippets are read-only",
            None,
        ));
    }

    let Ok(Some(row)) = db_ps::delete_snippet(pool, &ctx.org_id, &id).await else {
        return write_unversioned(OpResult::error(
            StatusCode::NOT_FOUND,
            "snippet_not_found",
            "Snippet not found",
            None,
        ));
    };

    let audit_id = Uuid::new_v4().to_string();
    let actor = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let meta = json!({ "category": row.category, "name": row.name });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor,
            action: "snippet.deleted",
            target_type: Some("snippet"),
            target_id: Some(&id),
            metadata: &meta,
        },
    )
    .await;

    write_unversioned(OpResult::ok(&json!({ "ok": true })))
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SnippetInsertedBody {
    #[serde(default)]
    workflow_id: String,
    #[serde(default)]
    inserted_node_count: f64,
}

pub async fn post_snippet_inserted(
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
        SNIPPETS_INSERTED_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    let builtin = id.starts_with(BUILTIN_SNIPPET_PREFIX);
    let exists = if builtin {
        builtin_snippet_exists(&id)
    } else {
        matches!(
            db_ps::get_snippet(pool, &ctx.org_id, &id).await,
            Ok(Some(_))
        )
    };
    if !exists {
        return write_unversioned(OpResult::error(
            StatusCode::NOT_FOUND,
            "snippet_not_found",
            "Snippet not found",
            None,
        ));
    }

    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        ));
    };
    let parsed: SnippetInsertedBody = if bytes.iter().all(|b| b.is_ascii_whitespace()) {
        SnippetInsertedBody::default()
    } else {
        match serde_json::from_slice(&bytes) {
            Ok(b) => b,
            Err(_) => {
                return write_unversioned(OpResult::error(
                    StatusCode::BAD_REQUEST,
                    "invalid_input",
                    "Invalid request body",
                    None,
                ));
            }
        }
    };

    let audit_id = Uuid::new_v4().to_string();
    let actor = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let meta = json!({
        "builtin": builtin,
        "insertedNodeCount": parsed.inserted_node_count,
        "snippetId": id,
        "workflowId": parsed.workflow_id,
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor,
            action: "snippet.inserted",
            target_type: Some("snippet"),
            target_id: Some(&id),
            metadata: &meta,
        },
    )
    .await;

    write_unversioned(OpResult::ok(&json!({ "ok": true })))
}

/* ----------------------------- solution packs ---------------------------- */

async fn pack_view(pool: &PgPool, org_id: &str, pack: &SolutionPack) -> Value {
    let mut credentials = Vec::with_capacity(pack.required_credentials.len());
    for req in &pack.required_credentials {
        let configured = matches!(
            db_slack::get_credential_by_name_and_kind(pool, org_id, &req.kind, &req.name).await,
            Ok(Some(_))
        );
        credentials.push(json!({
            "configured": configured,
            "kind": req.kind,
            "name": req.name,
            "purpose": req.purpose,
        }));
    }
    let samples: Vec<Value> = pack
        .sample_payloads
        .iter()
        .map(|s| json!({ "id": s.id, "label": s.label }))
        .collect();
    let sample_ids: Vec<&str> = pack.sample_payloads.iter().map(|s| s.id.as_str()).collect();
    let fixture_ids: Vec<&str> = pack
        .failure_fixtures
        .iter()
        .map(|f| f.id.as_str())
        .collect();
    let fixtures: Vec<Value> = pack
        .failure_fixtures
        .iter()
        .map(|f| {
            json!({
                "description": f.description,
                "failureMode": f.failure_mode,
                "id": f.id,
                "label": f.label,
                "recoveryPath": f.recovery_path,
            })
        })
        .collect();

    json!({
        "assurance": {
            "intentContract": pack.intent_contract,
            "qualificationFixtureCount": pack.qualification_fixture_count,
            "recoveryContractVersion": pack.recovery_contract_version,
        },
        "category": pack.category,
        "description": pack.description,
        "failureCount": pack.failure_fixtures.len(),
        "failureFixtureIds": fixture_ids,
        "failureFixtures": fixtures,
        "id": pack.id,
        "name": pack.name,
        "nodeCount": pack.node_count,
        "requiredCredentials": credentials,
        "requiredOrgConfigs": pack.required_org_configs,
        "sampleCount": pack.sample_payloads.len(),
        "samplePayloadIds": sample_ids,
        "samples": samples,
        "version": pack.version,
    })
}

pub async fn list_solution_packs(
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
        PACKS_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    let mut views = Vec::with_capacity(solution_packs().len());
    for pack in solution_packs() {
        views.push(pack_view(pool, &ctx.org_id, pack).await);
    }
    write_unversioned(OpResult::ok(&json!({ "packs": views })))
}

pub async fn get_solution_pack_handler(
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
        PACKS_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    let Some(pack) = get_solution_pack(&id) else {
        return write_unversioned(OpResult::error(
            StatusCode::NOT_FOUND,
            "solution_pack_not_found",
            "Solution pack not found",
            None,
        ));
    };
    let mut view = pack_view(pool, &ctx.org_id, pack).await;
    if let Some(obj) = view.as_object_mut() {
        obj.insert("workflow".to_owned(), pack.workflow_json.clone());
    }
    write_unversioned(OpResult::ok(&json!({ "pack": view })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImportPackBody {
    #[serde(default)]
    pack_id: String,
}

pub async fn post_workflows_import_pack(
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
        PACKS_INSTALL_GATE,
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
            "solution_pack_invalid_request",
            "packId is required",
            None,
        ));
    };
    let parsed = match serde_json::from_slice::<ImportPackBody>(&bytes) {
        Ok(b) if !b.pack_id.is_empty() => b,
        _ => {
            return write_unversioned(OpResult::error(
                StatusCode::BAD_REQUEST,
                "solution_pack_invalid_request",
                "packId is required",
                None,
            ));
        }
    };
    let Some(pack) = get_solution_pack(&parsed.pack_id) else {
        return write_unversioned(OpResult::error(
            StatusCode::NOT_FOUND,
            "solution_pack_not_found",
            "Solution pack not found",
            None,
        ));
    };
    let Ok(pack_bytes) = serde_json::to_vec(&pack.workflow_json) else {
        return write_unversioned(OpResult::internal_error());
    };
    let Ok(mut wf) = parse_workflow(&pack_bytes) else {
        return write_unversioned(OpResult::internal_error());
    };
    let workflow_id = format!("{}-{}", wf.id, short_org_hash(&ctx.org_id, 8));
    wf.id = workflow_id.clone();
    if wf.name.is_empty() {
        wf.name = workflow_id.clone();
    }
    let Ok(canonical_bytes) = canonical_workflow_document(&wf) else {
        return write_unversioned(OpResult::internal_error());
    };
    let Ok(canonical_str) = String::from_utf8(canonical_bytes) else {
        return write_unversioned(OpResult::internal_error());
    };
    let Ok(extracted_schedules) = extract_workflow_schedules(&wf, Utc::now()) else {
        return write_unversioned(OpResult::internal_error());
    };
    let schedules: Vec<ScheduleSyncEntry> = extracted_schedules
        .into_iter()
        .map(|s| ScheduleSyncEntry {
            id: Uuid::new_v4().to_string(),
            node_id: s.node_id,
            cron_expression: s.cron_expression,
            next_fire_at: s.next_fire_at,
        })
        .collect();

    let saved = match db_wl::save_workflow_version(
        pool,
        &SaveWorkflowVersionParams {
            org_id: &ctx.org_id,
            user_id: &ctx.user_id,
            workflow_id: &workflow_id,
            workflow_name: &wf.name,
            canonical_dag_json: &canonical_str,
            upstream_health_sources: None,
            upstream_health_sources_provided: false,
            expected_base_version_id: None,
            source: VERSION_SOURCE_EDITOR,
            schedules: &schedules,
        },
        || Uuid::new_v4().to_string(),
    )
    .await
    {
        Ok(res) => res,
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };

    let audit_id = Uuid::new_v4().to_string();
    let actor = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let audit_meta = json!({
        "packId": pack.id,
        "packVersion": pack.version,
        "versionId": saved.version_id,
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor,
            action: "workflow.pack_imported",
            target_type: Some("workflow"),
            target_id: Some(&workflow_id),
            metadata: &audit_meta,
        },
    )
    .await;

    write_unversioned(OpResult::ok_status(
        StatusCode::CREATED,
        &json!({
            "ok": true,
            "workflowId": workflow_id,
            "versionId": saved.version_id,
            "packId": pack.id,
        }),
    ))
}

/* ----------------------------- onboarding ----------------------------- */

async fn load_onboarding_state(pool: &PgPool, ctx: &AuthContext) -> OpResult {
    if let Ok(Some(raw)) =
        db_org::get_org_config_value(pool, &ctx.org_id, "onboarding.enabled").await
        && matches!(serde_json::from_str::<bool>(raw.0.get()), Ok(false))
    {
        return OpResult::ok(&hidden_onboarding_state());
    }

    let row_id = Uuid::new_v4().to_string();
    let _ = db_ps::ensure_onboarding_row(pool, &row_id, &ctx.org_id, &ctx.user_id).await;
    let mut row = match db_ps::get_onboarding_progress(pool, &ctx.org_id, &ctx.user_id).await {
        Ok(Some(r)) => r,
        Ok(None) => return OpResult::ok(&hidden_onboarding_state()),
        Err(_) => return OpResult::internal_error(),
    };
    if row.status == "completed" {
        return OpResult::ok(&compose_onboarding_state(
            &row.status,
            row.skipped_at,
            row.completed_at,
            |_| true,
            true,
        ));
    }

    let Ok(signals) = db_ps::resolve_onboarding_signals(pool, &ctx.org_id, row.restarted_at).await
    else {
        return OpResult::internal_error();
    };
    let recovery_applied = signals.recovery_applied.unwrap_or(false);
    let step_done = |step: &str| -> bool {
        match step {
            "org_created" => true,
            "credential_configured" => signals.credential_configured,
            "pack_installed" => signals.pack_installed,
            "first_run_succeeded" => signals.first_run_succeeded,
            "failure_injected" => signals.failure_injected,
            "recovery_applied" => recovery_applied,
            _ => false,
        }
    };

    let mut furthest = "org_created";
    let mut all_six = true;
    for &(step, _) in &ONBOARDING_STEPS[..6] {
        if step_done(step) {
            furthest = step;
        } else {
            all_six = false;
        }
    }

    if onboarding_step_order(furthest) > onboarding_step_order(&row.step) {
        let _ = db_ps::set_onboarding_step(pool, &ctx.org_id, &ctx.user_id, furthest).await;
    }

    if all_six {
        if matches!(
            db_ps::complete_onboarding_cas(pool, &ctx.org_id, &ctx.user_id).await,
            Ok(n) if n > 0
        ) {
            let audit_id = Uuid::new_v4().to_string();
            let actor = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
            let meta = json!({});
            let _ = insert_audit_log_row(
                pool,
                NewAuditLog {
                    id: &audit_id,
                    org_id: &ctx.org_id,
                    user_id: actor,
                    action: "onboarding.completed",
                    target_type: Some("onboarding"),
                    target_id: None,
                    metadata: &meta,
                },
            )
            .await;
        }
        if let Ok(Some(refreshed)) =
            db_ps::get_onboarding_progress(pool, &ctx.org_id, &ctx.user_id).await
        {
            row = refreshed;
        }
    }

    OpResult::ok(&compose_onboarding_state(
        &row.status,
        row.skipped_at,
        row.completed_at,
        |step| {
            if step == "completed" {
                all_six
            } else {
                step_done(step)
            }
        },
        all_six,
    ))
}

pub async fn get_onboarding(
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
        ONBOARDING_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    write_unversioned(load_onboarding_state(pool, &ctx).await)
}

#[derive(Deserialize)]
struct OnboardingActionBody {
    #[serde(default)]
    action: String,
}

pub async fn post_onboarding(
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
        ONBOARDING_WRITE_GATE,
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
            "onboarding_invalid_action",
            "Unknown onboarding action",
            None,
        ));
    };
    let parsed: OnboardingActionBody = match serde_json::from_slice(&bytes) {
        Ok(b) => b,
        Err(_) => {
            return write_unversioned(OpResult::error(
                StatusCode::BAD_REQUEST,
                "onboarding_invalid_action",
                "Unknown onboarding action",
                None,
            ));
        }
    };
    if !matches!(parsed.action.as_str(), "skip" | "resume" | "restart") {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "onboarding_invalid_action",
            "Unknown onboarding action",
            None,
        ));
    }

    let row_id = Uuid::new_v4().to_string();
    let _ = db_ps::ensure_onboarding_row(pool, &row_id, &ctx.org_id, &ctx.user_id).await;
    let actor = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let meta = json!({});

    match parsed.action.as_str() {
        "restart" => {
            if matches!(
                db_ps::restart_onboarding(pool, &ctx.org_id, &ctx.user_id).await,
                Ok(n) if n > 0
            ) {
                let audit_id = Uuid::new_v4().to_string();
                let _ = insert_audit_log_row(
                    pool,
                    NewAuditLog {
                        id: &audit_id,
                        org_id: &ctx.org_id,
                        user_id: actor,
                        action: "onboarding.restarted",
                        target_type: Some("onboarding"),
                        target_id: None,
                        metadata: &meta,
                    },
                )
                .await;
            }
        }
        other => {
            let (status, action_name) = if other == "skip" {
                ("skipped", "onboarding.skipped")
            } else {
                ("active", "onboarding.resumed")
            };
            if matches!(
                db_ps::set_onboarding_status(pool, &ctx.org_id, &ctx.user_id, status).await,
                Ok(n) if n > 0
            ) {
                let audit_id = Uuid::new_v4().to_string();
                let _ = insert_audit_log_row(
                    pool,
                    NewAuditLog {
                        id: &audit_id,
                        org_id: &ctx.org_id,
                        user_id: actor,
                        action: action_name,
                        target_type: Some("onboarding"),
                        target_id: None,
                        metadata: &meta,
                    },
                )
                .await;
            }
        }
    }

    write_unversioned(load_onboarding_state(pool, &ctx).await)
}

/* ------------------------- DLQ entry detail ------------------------- */

#[derive(Deserialize)]
struct LoopNodeTool {
    #[serde(default)]
    config: LoopNodeConfig,
}

#[derive(Default, Deserialize)]
struct LoopNodeConfig {
    #[serde(default)]
    tool: String,
}

pub(crate) async fn dlq_entry_detail_core(pool: &PgPool, org_id: &str, id: &str) -> OpResult {
    let row = match db_ps::get_dead_letter_detail(pool, org_id, id).await {
        Ok(Some(r)) => r,
        Ok(None) => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "dlq_not_found",
                "Dead letter not found",
                None,
            );
        }
        Err(_) => return OpResult::internal_error(),
    };

    let loop_progress =
        match db_ps::get_run_loop_item_summary(pool, org_id, &row.run_id, &row.node_id).await {
            Ok(Some(s)) if s.has_loop_state => {
                let fallback_tool = row
                    .node_json
                    .as_ref()
                    .and_then(|j| serde_json::from_str::<LoopNodeTool>(j.0.get()).ok())
                    .map(|n| n.config.tool)
                    .unwrap_or_default();
                let tool = if s.tool.is_empty() {
                    fallback_tool
                } else {
                    s.tool
                };
                let not_attempted = (s.total_count
                    - s.succeeded_count
                    - s.failed_count
                    - s.unknown_count
                    - s.in_flight_count)
                    .max(0);
                Some(LoopProgressSummary {
                    total_count: s.total_count,
                    succeeded_count: s.succeeded_count,
                    failed_count: s.failed_count,
                    unknown_count: s.unknown_count,
                    not_attempted_count: not_attempted,
                    tool,
                })
            }
            _ => None,
        };

    let mut drill = None;
    let mut drill_outcome = None;
    if let Ok(Some(run)) = db_runs::get_run(pool, &row.run_id, org_id).await {
        drill = parse_recovery_drill_provenance(run.input_json.as_ref().map(|j| j.0.get()));
        if drill.is_some()
            && let Ok(Some(facts_row)) =
                db_rec_extra::query_drill_outcome_facts(pool, org_id, &row.id).await
        {
            let facts = DrillOutcomeFacts {
                root_created_at: facts_row.root_created_at,
                root_status: facts_row.root_status,
                latest_dead_letter_id: facts_row.latest_dead_letter_id.unwrap_or_default(),
                latest_status: facts_row.latest_status.unwrap_or_default(),
                attempt_count: facts_row.attempt_count,
                chain_capped: facts_row.chain_capped,
                replay_started_at: facts_row.replay_started_at,
                recovered_at: facts_row.recovered_at,
                accepted_item_at: facts_row.accepted_item_at,
                accepted_audit_at: facts_row.accepted_audit_at,
                recurred_at: facts_row.recurred_at,
            };
            drill_outcome = Some(build_recovery_drill_outcome(&facts, Utc::now()));
        }
    }

    OpResult::ok(&json!({
        "attempt": row.attempt,
        "createdAt": row.created_at.map(format_rfc3339_nano),
        "drill": drill,
        "drillOutcome": drill_outcome,
        "errorJson": raw_or_null(row.error_json.map(|j| j.0)),
        "id": row.id,
        "loopProgress": loop_progress,
        "nodeId": row.node_id,
        "nodeJson": raw_or_null(row.node_json.map(|j| j.0)),
        "orgId": row.org_id,
        "replayClaimedAt": row.replay_claimed_at.map(format_rfc3339_nano),
        "replayedAt": row.replayed_at.map(format_rfc3339_nano),
        "runId": row.run_id,
        "status": row.status,
        "suspectVersion": Value::Null,
        "workflowJson": raw_or_null(row.workflow_json.map(|j| j.0)),
    }))
}

pub async fn get_dlq_entry_unversioned(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path(dead_letter_id): Path<String>,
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
    write_unversioned(dlq_entry_detail_core(pool, &ctx.org_id, &dead_letter_id).await)
}

pub async fn get_dlq_entry_v1(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path(dead_letter_id): Path<String>,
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
    write_versioned(
        &request_id.0,
        dlq_entry_detail_core(pool, &ctx.org_id, &dead_letter_id).await,
    )
}

/* --------------------------- external runtimes --------------------------- */

fn ext_conn_view(row: &ExternalRuntimeConnectionRow) -> Value {
    json!({
        "callbackUrl": format!("/webhooks/external-runtimes/{}", row.id),
        "createdAt": format_rfc3339_nano_local(row.created_at),
        "enabled": row.enabled,
        "id": row.id,
        "name": row.name,
        "runtimeKey": row.runtime_key,
        "signingCredentialName": row.signing_credential_name,
        "updatedAt": format_rfc3339_nano_local(row.updated_at),
    })
}

fn ext_wf_view(row: &ExternalWorkflowRow) -> Value {
    json!({
        "connectionId": row.connection_id,
        "createdAt": format_rfc3339_nano_local(row.created_at),
        "evidenceJson": raw_or_null(row.evidence_json.as_ref().map(|j| j.0.clone())),
        "externalWorkflowId": row.external_workflow_id,
        "id": row.id,
        "lastEventId": row.last_event_id,
        "lastObservedAt": row.last_observed_at.map(format_millis_utc),
        "lastSequence": row.last_sequence,
        "name": row.name,
        "orgId": row.org_id,
        "snapshotJson": raw_or_null(row.snapshot_json.as_ref().map(|j| j.0.clone())),
        "updatedAt": format_rfc3339_nano_local(row.updated_at),
        "version": row.version,
    })
}

fn ext_run_view(row: &ExternalRunRow) -> Value {
    json!({
        "completedAt": row.completed_at.map(format_millis_utc),
        "connectionId": row.connection_id,
        "createdAt": format_rfc3339_nano_local(row.created_at),
        "evidenceJson": raw_or_null(row.evidence_json.as_ref().map(|j| j.0.clone())),
        "externalRunId": row.external_run_id,
        "externalWorkflowId": row.external_workflow_id,
        "id": row.id,
        "lastEventId": row.last_event_id,
        "lastObservedAt": row.last_observed_at.map(format_millis_utc),
        "lastSequence": row.last_sequence,
        "orgId": row.org_id,
        "snapshotJson": raw_or_null(row.snapshot_json.as_ref().map(|j| j.0.clone())),
        "startedAt": row.started_at.map(format_millis_utc),
        "status": row.status,
        "updatedAt": format_rfc3339_nano_local(row.updated_at),
    })
}

fn ext_step_view(row: &ExternalRunStepRow) -> Value {
    json!({
        "attempt": row.attempt,
        "completedAt": row.completed_at.map(format_millis_utc),
        "connectionId": row.connection_id,
        "createdAt": format_rfc3339_nano_local(row.created_at),
        "evidenceJson": raw_or_null(row.evidence_json.as_ref().map(|j| j.0.clone())),
        "externalRunId": row.external_run_id,
        "externalStepId": row.external_step_id,
        "externalWorkflowId": row.external_workflow_id,
        "id": row.id,
        "lastEventId": row.last_event_id,
        "lastObservedAt": row.last_observed_at.map(format_millis_utc),
        "lastSequence": row.last_sequence,
        "name": row.name,
        "orgId": row.org_id,
        "snapshotJson": raw_or_null(row.snapshot_json.as_ref().map(|j| j.0.clone())),
        "startedAt": row.started_at.map(format_millis_utc),
        "status": row.status,
        "updatedAt": format_rfc3339_nano_local(row.updated_at),
    })
}

fn ext_case_view(row: &ExternalRecoveryCaseRow) -> Value {
    json!({
        "connectionId": row.connection_id,
        "createdAt": format_rfc3339_nano_local(row.created_at),
        "evidenceJson": raw_or_null(row.evidence_json.as_ref().map(|j| j.0.clone())),
        "externalRunId": row.external_run_id,
        "externalStepId": row.external_step_id,
        "externalWorkflowId": row.external_workflow_id,
        "failureSnapshotJson": raw_or_null(row.failure_snapshot_json.as_ref().map(|j| j.0.clone())),
        "firstDetectedAt": format_rfc3339_nano_local(row.first_detected_at),
        "id": row.id,
        "lastEventId": row.last_event_id,
        "lastObservedAt": format_rfc3339_nano_local(row.last_observed_at),
        "lastSequence": row.last_sequence,
        "observedRecoveredAt": row.observed_recovered_at.map(format_millis_utc),
        "orgId": row.org_id,
        "state": row.state,
        "subjectKey": row.subject_key,
        "subjectKind": row.subject_kind,
        "updatedAt": format_rfc3339_nano_local(row.updated_at),
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExternalConnectionBody {
    #[serde(default)]
    name: String,
    #[serde(default)]
    runtime_key: String,
    #[serde(default)]
    signing_credential_name: String,
    enabled: Option<bool>,
}

struct ParsedExternalConnection {
    name: String,
    runtime_key: String,
    signing_credential_name: String,
    enabled: bool,
}

async fn parse_external_connection_body(
    state: &AppState,
    pool: &PgPool,
    org_id: &str,
    body: Body,
) -> Result<ParsedExternalConnection, OpResult> {
    let invalid = || {
        OpResult::error(
            StatusCode::BAD_REQUEST,
            "external_runtime_invalid_request",
            "invalid external runtime connection",
            None,
        )
    };
    let bytes = to_bytes(body, MAX_BODY_BYTES)
        .await
        .map_err(|_| invalid())?;
    let parsed: ExternalConnectionBody = serde_json::from_slice(&bytes).map_err(|_| invalid())?;

    let name = parsed.name.trim().to_owned();
    let runtime_key = parsed.runtime_key.trim().to_owned();
    let credential_name = parsed.signing_credential_name.trim().to_owned();
    if name.is_empty()
        || name.len() > EXTERNAL_RUNTIME_NAME_MAX
        || !is_valid_external_runtime_key(&runtime_key)
        || credential_name.is_empty()
        || credential_name.len() > EXTERNAL_RUNTIME_CREDENTIAL_MAX
    {
        return Err(invalid());
    }

    let cred = db_slack::get_credential_by_name_and_kind(
        pool,
        org_id,
        "external_runtime_signing_secret",
        &credential_name,
    )
    .await
    .ok()
    .flatten();
    let Some(cred) = cred else {
        return Err(OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "external_runtime_invalid_request",
            "external runtime signing credential not found",
            None,
        ));
    };
    if !has_credential_secret_ref(pool, state.master_keys.as_ref(), org_id, &cred.secret_ref).await
    {
        return Err(OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "external_runtime_invalid_request",
            "external runtime signing credential not found",
            None,
        ));
    }

    Ok(ParsedExternalConnection {
        name,
        runtime_key,
        signing_credential_name: credential_name,
        enabled: parsed.enabled.unwrap_or(true),
    })
}

fn is_unique_violation(err: &sqlx::Error) -> bool {
    matches!(err, sqlx::Error::Database(e) if e.code().as_deref() == Some("23505"))
}

pub async fn list_external_runtimes(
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
        EXT_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    let Ok(connections) = db_ps::list_external_runtime_connections(pool, &ctx.org_id).await else {
        return write_unversioned(OpResult::internal_error());
    };
    let workflows = db_ps::list_external_workflows(pool, &ctx.org_id)
        .await
        .unwrap_or_default();
    let runs = db_ps::list_external_runs(pool, &ctx.org_id)
        .await
        .unwrap_or_default();
    let steps = db_ps::list_external_run_steps(pool, &ctx.org_id)
        .await
        .unwrap_or_default();
    let cases = db_ps::list_external_recovery_cases(pool, &ctx.org_id)
        .await
        .unwrap_or_default();

    write_unversioned(OpResult::ok(&json!({
        "cases": cases.iter().map(ext_case_view).collect::<Vec<_>>(),
        "connections": connections.iter().map(ext_conn_view).collect::<Vec<_>>(),
        "observerOnly": true,
        "runs": runs.iter().map(ext_run_view).collect::<Vec<_>>(),
        "steps": steps.iter().map(ext_step_view).collect::<Vec<_>>(),
        "workflows": workflows.iter().map(ext_wf_view).collect::<Vec<_>>(),
    })))
}

pub async fn create_external_runtime(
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
        EXT_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    let params = match parse_external_connection_body(&state, pool, &ctx.org_id, body).await {
        Ok(p) => p,
        Err(err) => return write_unversioned(err),
    };
    let conn_id = Uuid::new_v4().to_string();
    let conn = match db_ps::insert_external_runtime_connection(
        pool,
        &conn_id,
        &ctx.org_id,
        &params.name,
        &params.runtime_key,
        &params.signing_credential_name,
        params.enabled,
        &ctx.user_id,
    )
    .await
    {
        Ok(c) => c,
        Err(err) if is_unique_violation(&err) => {
            return write_unversioned(OpResult::error(
                StatusCode::CONFLICT,
                "external_runtime_conflict",
                "connection name or runtime key already exists",
                None,
            ));
        }
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };

    let audit_id = Uuid::new_v4().to_string();
    let actor = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let meta = json!({ "enabled": conn.enabled, "runtimeKey": conn.runtime_key });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor,
            action: "external_runtime.connection.created",
            target_type: Some("external-runtime-connection"),
            target_id: Some(&conn.id),
            metadata: &meta,
        },
    )
    .await;

    let mut res = OpResult::ok(&json!({ "connection": ext_conn_view(&conn) }));
    res.status = StatusCode::CREATED;
    write_unversioned(res)
}

pub async fn update_external_runtime(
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
        EXT_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    let Ok(Some(existing)) = db_ps::get_external_runtime_connection(pool, &ctx.org_id, &id).await
    else {
        return write_unversioned(OpResult::error(
            StatusCode::NOT_FOUND,
            "external_runtime_not_found",
            "external runtime connection not found",
            None,
        ));
    };

    let params = match parse_external_connection_body(&state, pool, &ctx.org_id, body).await {
        Ok(p) => p,
        Err(err) => return write_unversioned(err),
    };

    let conn = match db_ps::update_external_runtime_connection(
        pool,
        &ctx.org_id,
        &existing.id,
        &params.name,
        &params.runtime_key,
        &params.signing_credential_name,
        params.enabled,
    )
    .await
    {
        Ok(Some(c)) => c,
        Ok(None) => {
            return write_unversioned(OpResult::error(
                StatusCode::NOT_FOUND,
                "external_runtime_not_found",
                "external runtime connection not found",
                None,
            ));
        }
        Err(err) if is_unique_violation(&err) => {
            return write_unversioned(OpResult::error(
                StatusCode::CONFLICT,
                "external_runtime_conflict",
                "connection name or runtime key already exists",
                None,
            ));
        }
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };

    let audit_id = Uuid::new_v4().to_string();
    let actor = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let meta = json!({
        "after": { "enabled": conn.enabled, "runtimeKey": conn.runtime_key },
        "before": { "enabled": existing.enabled, "runtimeKey": existing.runtime_key },
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor,
            action: "external_runtime.connection.updated",
            target_type: Some("external-runtime-connection"),
            target_id: Some(&conn.id),
            metadata: &meta,
        },
    )
    .await;

    write_unversioned(OpResult::ok(&json!({ "connection": ext_conn_view(&conn) })))
}

pub async fn delete_external_runtime(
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
        EXT_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    let Ok(Some(deleted)) = db_ps::delete_external_runtime_connection(pool, &ctx.org_id, &id).await
    else {
        return write_unversioned(OpResult::error(
            StatusCode::NOT_FOUND,
            "external_runtime_not_found",
            "external runtime connection not found",
            None,
        ));
    };

    let audit_id = Uuid::new_v4().to_string();
    let actor = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let meta = json!({ "runtimeKey": deleted.runtime_key });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor,
            action: "external_runtime.connection.deleted",
            target_type: Some("external-runtime-connection"),
            target_id: Some(&deleted.id),
            metadata: &meta,
        },
    )
    .await;

    write_unversioned(OpResult::ok(&json!({ "ok": true })))
}

pub async fn external_runtime_callback(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    let Ok(Some(conn)) = db_ps::get_external_runtime_connection_for_callback(pool, &id).await
    else {
        return write_unversioned(OpResult::error(
            StatusCode::NOT_FOUND,
            "external_runtime_not_found",
            "external runtime connection not found",
            None,
        ));
    };
    if !conn.enabled {
        return write_unversioned(OpResult::error(
            StatusCode::NOT_FOUND,
            "external_runtime_not_found",
            "external runtime connection not found",
            None,
        ));
    }

    let secret = if let Ok(Some(cred)) = db_slack::get_credential_by_name_and_kind(
        pool,
        &conn.org_id,
        "external_runtime_signing_secret",
        &conn.signing_credential_name,
    )
    .await
    {
        resolve_credential_secret_ref(
            pool,
            state.master_keys.as_ref(),
            &conn.org_id,
            &cred.secret_ref,
        )
        .await
        .unwrap_or_default()
    } else {
        String::new()
    };

    let Ok(raw_bytes) = to_bytes(body, EXTERNAL_RUNTIME_BODY_MAX_BYTES).await else {
        return write_unversioned(OpResult::error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "server_request_failed",
            format!("Request body too large. Limit is {EXTERNAL_RUNTIME_BODY_MAX_BYTES} bytes"),
            None,
        ));
    };
    let sig_header = headers
        .get("x-janusly-signature")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let raw_str = std::str::from_utf8(&raw_bytes).unwrap_or("");
    if !verify_external_runtime_signature(sig_header, raw_str, &secret, Utc::now().timestamp()) {
        return write_unversioned(OpResult::error(
            StatusCode::UNAUTHORIZED,
            "external_runtime_invalid_signature",
            "invalid external runtime signature",
            None,
        ));
    }

    let Some(event) = parse_external_runtime_event(&raw_bytes) else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "external_runtime_invalid_request",
            "invalid external runtime event",
            None,
        ));
    };
    if external_identity_sensitive(&event) {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "external_runtime_invalid_request",
            "external runtime identity contains sensitive material",
            None,
        ));
    }

    let raw_event_val: Value = serde_json::from_slice(&raw_bytes).unwrap_or(Value::Null);
    let now = Utc::now();
    let input = ExternalEventRecordInput {
        receipt_id: Uuid::new_v4().to_string(),
        placeholder_wf_id: Uuid::new_v4().to_string(),
        placeholder_run_id: Uuid::new_v4().to_string(),
        projection_id: Uuid::new_v4().to_string(),
        case_id: Uuid::new_v4().to_string(),
        org_id: conn.org_id.clone(),
        connection_id: conn.id.clone(),
        event_id: event.id.clone(),
        source: event.source.clone(),
        event_type: event.event_type.clone(),
        subject: (!event.subject.is_empty()).then(|| scrub_secret_shapes(&event.subject)),
        event_time: event.event_time,
        sequence: event.sequence,
        attempt: event.attempt,
        payload_json: safe_external_payload(&raw_event_val),
        snapshot_json: safe_external_payload(&event.snapshot),
        evidence_json: safe_external_evidence(&event.evidence),
        external_workflow_id: event.external_workflow_id.clone(),
        external_run_id: event.external_run_id.clone(),
        external_step_id: event.external_step_id.clone(),
        name: scrub_secret_shapes(&event.name),
        version: (!event.version.is_empty()).then(|| scrub_secret_shapes(&event.version)),
        status: event.status.clone(),
        started_at: event.started_at,
        completed_at: event.completed_at,
        received_at: now,
    };

    match db_ps::record_external_runtime_event(pool, &input).await {
        Ok(ExternalRecordOutcome::ConnectionNotFound) => write_unversioned(OpResult::error(
            StatusCode::NOT_FOUND,
            "external_runtime_not_found",
            "external runtime connection not found",
            None,
        )),
        Ok(ExternalRecordOutcome::Duplicate {
            event_id,
            received_at,
            prior_state,
        }) => {
            let mut res = OpResult::ok(&json!({
                "accepted": true,
                "duplicate": true,
                "eventId": event_id,
                "projectionState": prior_state,
                "receivedAt": received_at.to_rfc3339_opts(SecondsFormat::Secs, true),
            }));
            res.status = StatusCode::ACCEPTED;
            write_unversioned(res)
        }
        Ok(ExternalRecordOutcome::Recorded {
            event_id,
            received_at,
            projection_state,
        }) => {
            let mut res = OpResult::ok(&json!({
                "accepted": true,
                "duplicate": false,
                "eventId": event_id,
                "projectionState": projection_state,
                "receivedAt": received_at.to_rfc3339_opts(SecondsFormat::Secs, true),
            }));
            res.status = StatusCode::ACCEPTED;
            write_unversioned(res)
        }
        Err(_) => write_unversioned(OpResult::internal_error()),
    }
}
