use std::collections::{HashMap, HashSet};

use axum::body::{Body, to_bytes};
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use janusly_core::hookwire::{
    PublishCheck, PublishFixture, PublishFixtureRun, judge_publish_fixture_run,
};
use janusly_core::rbac::{Mode, Role};
use janusly_core::workflow::{
    Workflow, canonical_workflow_document, compute_shrinks, credential_names_from_value,
    extract_workflow_schedules, node_may_have_effect, outputs_reach_out, parse_workflow,
    reaches_out, step_target,
};
use janusly_db::credentials::{NewAuditLog, insert_audit_log_row};
use janusly_db::publish_requests::{
    self as db_pr, AgentClientNameRow, DraftQualificationRow, PublishRequestContextRow,
    PublishRequestRow, WorkflowDraftDocRow,
};
use janusly_db::workflow_lifecycle::{
    self as db_wl, SaveWorkflowVersionError, SaveWorkflowVersionParams, ScheduleSyncEntry,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::{AuthContext, AuthResolver, RouteGate};
use crate::response::{OpResult, write_unversioned, write_versioned};
use crate::routes::{
    authenticate_and_gate, load_agents_require_second_person, query_first, query_pairs,
};
use crate::{AppState, RequestId};

const MAX_BODY_BYTES: usize = 4 << 10;
const MAX_REASON_LENGTH: usize = 500;
const RECEIPT_LIFETIME_HOURS: i64 = 24;

const PUBLISH_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("workflows.read"),
};

const PUBLISH_DECIDE_GATE: RouteGate = RouteGate {
    role: Some(Role::Editor),
    permission: Some("workflows.write"),
};

pub async fn list_unversioned(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, PUBLISH_READ_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_unversioned(list_core(&state, &ctx, &uri).await)
}

pub async fn list_v1(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, PUBLISH_READ_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_versioned(&req_id, list_core(&state, &ctx, &uri).await)
}

pub async fn detail_unversioned(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, PUBLISH_READ_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_unversioned(detail_core(&state, &ctx, &id).await)
}

pub async fn detail_v1(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, PUBLISH_READ_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_versioned(&req_id, detail_core(&state, &ctx, &id).await)
}

pub async fn approve_unversioned(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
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
        &req_id,
        PUBLISH_DECIDE_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(decide_core(&state, &ctx, &id, true, body).await)
}

pub async fn approve_v1(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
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
        &req_id,
        PUBLISH_DECIDE_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_versioned(&req_id, decide_core(&state, &ctx, &id, true, body).await)
}

pub async fn reject_unversioned(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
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
        &req_id,
        PUBLISH_DECIDE_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(decide_core(&state, &ctx, &id, false, body).await)
}

pub async fn reject_v1(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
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
        &req_id,
        PUBLISH_DECIDE_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_versioned(&req_id, decide_core(&state, &ctx, &id, false, body).await)
}

fn is_person_mode(mode: Mode) -> bool {
    matches!(
        mode,
        Mode::DevHeaders | Mode::Supabase | Mode::JanuslySession
    )
}

async fn list_core(state: &AppState, ctx: &AuthContext, uri: &Uri) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let pairs = query_pairs(uri);
    let status = query_first(&pairs, "status").unwrap_or("");
    if !matches!(
        status,
        "" | "pending" | "published" | "rejected" | "expired" | "superseded"
    ) {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_status",
            "status must be pending, published, rejected, expired or superseded",
            None,
        );
    }

    let filter = (!status.is_empty()).then_some(status);
    let rows = match db_pr::list_publish_requests(resolver.pool(), &ctx.org_id, filter).await {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    };

    let viewer = match Viewer::build(resolver, ctx, &rows).await {
        Ok(v) => v,
        Err(_) => return OpResult::internal_error(),
    };

    let now = Utc::now();
    let requests: Vec<Value> = rows.iter().map(|row| viewer.view(row, now)).collect();
    OpResult::ok(&serde_json::json!({ "requests": requests }))
}

fn decode_workflow_doc_map(raw: &str) -> Value {
    let mut map = match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    };
    for key in ["nodes", "edges"] {
        if !map.get(key).is_some_and(Value::is_array) {
            map.insert(key.to_owned(), Value::Array(Vec::new()));
        }
    }
    Value::Object(map)
}

fn decode_json_list(raw: Option<&str>) -> Value {
    match raw.and_then(|s| serde_json::from_str::<Value>(s).ok()) {
        Some(Value::Array(arr)) => Value::Array(arr),
        _ => Value::Array(Vec::new()),
    }
}

fn project_publish_effects(wf: &Workflow) -> Value {
    let mut reaching: HashMap<String, i32> = HashMap::new();
    for id in reaches_out(wf) {
        *reaching.entry(id).or_insert(0) += 1;
    }
    let outputs_out = outputs_reach_out(wf);
    if outputs_out {
        *reaching.entry("/outputs".to_owned()).or_insert(0) -= 1;
    }
    let mut out: Vec<Value> = Vec::new();
    for node in &wf.nodes {
        if reaching.get(&node.id).copied().unwrap_or(0) <= 0 {
            continue;
        }
        let tool = node
            .config
            .get("tool")
            .and_then(Value::as_str)
            .unwrap_or("");
        let target = step_target(&node.config);
        let writes = node_may_have_effect(node);
        let creds = credential_names_from_value(&Value::Object(node.config.clone()));
        out.push(serde_json::json!({
            "kind": "step",
            "nodeId": node.id,
            "type": node.node_type,
            "tool": tool,
            "target": target,
            "writes": writes,
            "credentials": creds,
        }));
    }
    if outputs_out {
        let outputs_val = wf
            .outputs
            .as_ref()
            .and_then(|o| serde_json::to_value(o).ok())
            .unwrap_or(Value::Null);
        let creds = credential_names_from_value(&serde_json::json!({ "outputs": outputs_val }));
        out.push(serde_json::json!({
            "kind": "outputs",
            "nodeId": "",
            "type": "",
            "tool": "",
            "target": "",
            "writes": false,
            "credentials": creds,
        }));
    }
    Value::Array(out)
}

async fn detail_core(state: &AppState, ctx: &AuthContext, id: &str) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let pool = resolver.pool();
    let request = match db_pr::get_publish_request(pool, &ctx.org_id, id).await {
        Ok(Some(r)) => r,
        Ok(None) => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "publish_request_not_found",
                "publish request not found",
                None,
            );
        }
        Err(_) => return OpResult::internal_error(),
    };
    let draft = match db_pr::get_workflow_draft(pool, &ctx.org_id, &request.draft_id).await {
        Ok(Some(d)) => d,
        _ => return OpResult::internal_error(),
    };
    let receipt =
        match db_pr::get_draft_qualification(pool, &ctx.org_id, &request.qualification_id).await {
            Ok(Some(q)) => q,
            _ => return OpResult::internal_error(),
        };
    let viewer = match Viewer::build(resolver, ctx, std::slice::from_ref(&request)).await {
        Ok(v) => v,
        Err(_) => return OpResult::internal_error(),
    };

    let draft_raw = draft.document.0.get();
    let proposed = decode_workflow_doc_map(draft_raw);
    let wf = parse_workflow(draft_raw.as_bytes()).ok();
    let effects = match &wf {
        Some(parsed) => project_publish_effects(parsed),
        None => Value::Null,
    };

    let mut data = Map::new();
    data.insert("proposed".to_owned(), proposed);
    data.insert("effects".to_owned(), effects);
    data.insert("changes".to_owned(), Value::Null);
    data.insert(
        "qualification".to_owned(),
        serde_json::json!({
            "status": receipt.status,
            "checks": decode_json_list(receipt.checks.as_ref().map(|j| j.0.get())),
            "fixtureRuns": decode_json_list(receipt.fixture_runs.as_ref().map(|j| j.0.get())),
        }),
    );

    match db_pr::get_latest_workflow_version_raw(pool, &ctx.org_id, &request.workflow_id).await {
        Ok(Some(latest)) => {
            let latest_raw = latest.dag_json.0.get();
            data.insert(
                "current".to_owned(),
                serde_json::json!({
                    "versionId": latest.id,
                    "version": latest.version,
                    "document": decode_workflow_doc_map(latest_raw),
                }),
            );
            if let (Ok(live), Some(parsed)) = (parse_workflow(latest_raw.as_bytes()), &wf) {
                let shrink = compute_shrinks(&live, parsed);
                data.insert(
                    "changes".to_owned(),
                    serde_json::json!({
                        "triggersChanged": shrink.triggers_changed,
                        "stepsRemoved": shrink.steps_removed,
                        "outputsRemoved": shrink.outputs_removed,
                    }),
                );
            }
        }
        Ok(None) => {}
        Err(_) => return OpResult::internal_error(),
    }

    data.insert("request".to_owned(), viewer.view(&request, Utc::now()));
    OpResult::ok(&Value::Object(data))
}

#[derive(Deserialize, Default)]
struct DecisionBody {
    #[serde(default)]
    reason: Option<String>,
}

async fn decide_core(
    state: &AppState,
    ctx: &AuthContext,
    id: &str,
    approve: bool,
    body: Body,
) -> OpResult {
    if !is_person_mode(ctx.mode) {
        return OpResult::error(
            StatusCode::FORBIDDEN,
            "person_required",
            "only a person decides a publish request",
            None,
        );
    }
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };

    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_body",
            "request body is not a valid decision",
            None,
        );
    };
    let raw_reason = if bytes.is_empty() {
        String::new()
    } else {
        match serde_json::from_slice::<DecisionBody>(&bytes) {
            Ok(b) => b.reason.unwrap_or_default(),
            Err(_) => {
                return OpResult::error(
                    StatusCode::BAD_REQUEST,
                    "invalid_body",
                    "request body is not a valid decision",
                    None,
                );
            }
        }
    };

    decide_publish_request_by_actor(resolver, ctx, id, approve, &raw_reason, None).await
}

pub(crate) async fn decide_publish_request_by_actor(
    resolver: &AuthResolver,
    ctx: &AuthContext,
    id: &str,
    approve: bool,
    raw_reason: &str,
    extra_audit_metadata: Option<&Map<String, Value>>,
) -> OpResult {
    let reason = raw_reason.trim();
    if reason.chars().count() > MAX_REASON_LENGTH
        || reason
            .chars()
            .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        let mut params = Map::new();
        params.insert("max".to_owned(), Value::from(MAX_REASON_LENGTH));
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_reason",
            "reason must be at most 500 characters of text",
            Some(params),
        );
    }

    let pool = resolver.pool();
    let Some(found) = (match db_pr::get_publish_request(pool, &ctx.org_id, id).await {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    }) else {
        return not_found();
    };

    let Ok(mut conn) = pool.acquire().await else {
        return OpResult::internal_error();
    };
    let locked =
        match db_pr::try_advisory_lock_publish_workflow(&mut conn, &ctx.org_id, &found.workflow_id)
            .await
        {
            Ok(l) => l,
            Err(_) => return OpResult::internal_error(),
        };
    if !locked {
        return OpResult::error(
            StatusCode::CONFLICT,
            "publish_request_busy",
            "another decision for this workflow is in progress",
            None,
        );
    }

    let result = decide_under_lock(resolver, ctx, id, approve, reason, extra_audit_metadata).await;
    db_pr::advisory_unlock_publish_workflow(&mut conn, &ctx.org_id, &found.workflow_id).await;
    result
}

async fn check_second_person(
    pool: &PgPool,
    ctx: &AuthContext,
    request: &PublishRequestRow,
) -> Option<OpResult> {
    let Some(required) = load_agents_require_second_person(pool, &ctx.org_id).await else {
        return Some(OpResult::error(
            StatusCode::SERVICE_UNAVAILABLE,
            "publish_request_policy_unavailable",
            "the approval policy cannot be read; try again",
            None,
        ));
    };
    if !required {
        return None;
    }
    let mut accountable: HashSet<String> = HashSet::new();
    accountable.insert(request.on_behalf_of.clone());
    if let Some(client_id) = request.drafted_by.strip_prefix("agent:") {
        match db_pr::get_agent_client_created_by(pool, &ctx.org_id, client_id).await {
            Ok(Some(created_by)) => {
                accountable.insert(created_by);
            }
            Ok(None) => {
                return Some(OpResult::error(
                    StatusCode::CONFLICT,
                    "publish_request_creator_unknown",
                    "the drafting agent client no longer exists, so a second person cannot be confirmed; reject this request",
                    None,
                ));
            }
            Err(_) => return Some(OpResult::internal_error()),
        }
    } else {
        accountable.insert(request.drafted_by.clone());
    }
    if accountable.contains(&ctx.user_id) {
        return Some(OpResult::error(
            StatusCode::FORBIDDEN,
            "publish_request_second_person",
            "this organization requires someone other than the agent's creator to approve",
            None,
        ));
    }
    None
}

pub(crate) async fn settle_qualification_if_running(
    pool: &PgPool,
    receipt: DraftQualificationRow,
    fixtures: &[PublishFixture],
) -> Result<DraftQualificationRow, ()> {
    if receipt.status != "running" {
        return Ok(receipt);
    }
    let mut runs: Vec<PublishFixtureRun> = receipt
        .fixture_runs
        .as_ref()
        .and_then(|j| serde_json::from_str(j.0.get()).ok())
        .ok_or(())?;
    let mut checks: Vec<PublishCheck> = receipt
        .checks
        .as_ref()
        .and_then(|j| serde_json::from_str(j.0.get()).ok())
        .ok_or(())?;

    let run_ids: Vec<String> = runs
        .iter()
        .filter(|r| !r.run_id.is_empty())
        .map(|r| r.run_id.clone())
        .collect();
    let outcomes = db_pr::list_run_outcomes_for_org(pool, &receipt.org_id, &run_ids)
        .await
        .map_err(|_| ())?;
    let by_id: HashMap<&str, &db_pr::RunOutcomeRow> =
        outcomes.iter().map(|o| (o.id.as_str(), o)).collect();
    let expectations: HashMap<&str, &PublishFixture> =
        fixtures.iter().map(|f| (f.name.as_str(), f)).collect();

    let mut pending = false;
    let mut open_runs: Vec<String> = Vec::new();
    for run in &mut runs {
        if run.status != "running" {
            continue;
        }
        let outcome = by_id.get(run.run_id.as_str()).copied();
        let output_val = outcome
            .and_then(|o| o.output_json.as_ref())
            .and_then(|j| serde_json::from_str::<Value>(j.0.get()).ok());
        let expect = expectations
            .get(run.fixture.as_str())
            .map(|f| &f.expect)
            .cloned()
            .unwrap_or_default();
        let judged = judge_publish_fixture_run(
            &expect,
            outcome.map(|o| o.status.as_str()),
            outcome.is_some_and(|o| o.waiting),
            output_val.as_ref(),
        );
        let Some((verdict, detail)) = judged else {
            pending = true;
            continue;
        };
        run.status = verdict.to_owned();
        run.detail = detail;
        if let Some(o) = outcome
            && !matches!(o.status.as_str(), "succeeded" | "failed" | "cancelled")
        {
            open_runs.push(run.run_id.clone());
        }
    }

    let timed_out = Utc::now() > receipt.created_at + Duration::minutes(10);
    if pending && !timed_out {
        return Ok(receipt);
    }
    for run in &runs {
        if run.status == "running" && !run.run_id.is_empty() {
            open_runs.push(run.run_id.clone());
        }
    }
    for run_id in open_runs {
        db_pr::cancel_fixture_run(pool, &receipt.org_id, &run_id)
            .await
            .map_err(|_| ())?;
    }

    let mut status = "passed";
    for run in &mut runs {
        if run.status == "running" {
            run.status = "failed".to_owned();
            run.detail = "the run did not finish within 10 minutes".to_owned();
        }
        if run.status != "passed" {
            status = "failed";
            checks.push(PublishCheck::failed(
                "fixture_failed",
                "/fixtures",
                format!("fixture {:?}: {}", run.fixture, run.detail),
                "Fix the workflow or the fixture; workflows.test runs one case with the same stubs.",
            ));
        }
    }
    if checks.iter().any(|c| !c.is_passed()) {
        status = "failed";
    }
    let checks_val = serde_json::to_value(&checks).map_err(|_| ())?;
    let runs_val = serde_json::to_value(&runs).map_err(|_| ())?;
    match db_pr::settle_draft_qualification(
        pool,
        &receipt.org_id,
        &receipt.id,
        status,
        &checks_val,
        &runs_val,
    )
    .await
    .map_err(|_| ())?
    {
        Some(settled) => Ok(settled),
        None => db_pr::get_draft_qualification(pool, &receipt.org_id, &receipt.id)
            .await
            .map_err(|_| ())?
            .ok_or(()),
    }
}

enum ReceiptUsability {
    Usable(Box<Workflow>),
    NotUsable,
    Error,
}

async fn check_usable_receipt(
    pool: &PgPool,
    draft: &WorkflowDraftDocRow,
    receipt: DraftQualificationRow,
) -> ReceiptUsability {
    let raw_doc = draft.document.0.get();
    let Ok(wf) = parse_workflow(raw_doc.as_bytes()) else {
        return ReceiptUsability::Error;
    };
    let Ok(fixtures) = serde_json::from_str::<Vec<PublishFixture>>(draft.fixtures.0.get()) else {
        return ReceiptUsability::Error;
    };
    let Ok(settled) = settle_qualification_if_running(pool, receipt, &fixtures).await else {
        return ReceiptUsability::Error;
    };
    if settled.draft_id != draft.id
        || settled.digest != draft.digest
        || settled.status != "passed"
        || Utc::now() > settled.created_at + Duration::hours(RECEIPT_LIFETIME_HOURS)
    {
        return ReceiptUsability::NotUsable;
    }
    ReceiptUsability::Usable(Box::new(wf))
}

async fn decide_under_lock(
    resolver: &AuthResolver,
    ctx: &AuthContext,
    id: &str,
    approve: bool,
    reason: &str,
    extra_audit_metadata: Option<&Map<String, Value>>,
) -> OpResult {
    let pool = resolver.pool();
    if db_pr::expire_publish_request(pool, &ctx.org_id, id)
        .await
        .is_err()
    {
        return OpResult::internal_error();
    }
    let Some(request) = (match db_pr::get_publish_request(pool, &ctx.org_id, id).await {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    }) else {
        return not_found();
    };

    if request.status != "pending" {
        return OpResult::error(
            StatusCode::CONFLICT,
            "publish_request_settled",
            format!("this request is already {}", request.status),
            None,
        );
    }
    if ctx.user_id == request.requested_by {
        return OpResult::error(
            StatusCode::FORBIDDEN,
            "publish_request_requester",
            "the requester cannot decide its own request",
            None,
        );
    }

    if approve && let Some(refused) = check_second_person(pool, ctx, &request).await {
        return refused;
    }

    if !approve {
        return settle_decision(
            resolver,
            ctx,
            &request,
            "rejected",
            None,
            reason,
            extra_audit_metadata.cloned(),
        )
        .await;
    }

    let Some(draft) = db_pr::get_workflow_draft(pool, &ctx.org_id, &request.draft_id)
        .await
        .ok()
        .flatten()
    else {
        return OpResult::internal_error();
    };
    let Some(receipt) =
        db_pr::get_draft_qualification(pool, &ctx.org_id, &request.qualification_id)
            .await
            .ok()
            .flatten()
    else {
        return OpResult::internal_error();
    };

    let wf = match check_usable_receipt(pool, &draft, receipt).await {
        ReceiptUsability::Usable(w) => w,
        ReceiptUsability::NotUsable => {
            return OpResult::error(
                StatusCode::CONFLICT,
                "publish_request_stale",
                "the qualification expired; the agent must qualify again",
                None,
            );
        }
        ReceiptUsability::Error => return OpResult::internal_error(),
    };

    if let Some(ref scope_tag) = request.scope_tag
        && !scope_tag.is_empty()
        && request.reasons.iter().any(|r| r == "first_publish")
    {
        let meta_id = Uuid::new_v4().to_string();
        if db_pr::tag_workflow_if_untagged(pool, &meta_id, &ctx.org_id, &wf.id, scope_tag)
            .await
            .is_err()
        {
            return OpResult::internal_error();
        }
    }

    let Ok(canonical_bytes) = canonical_workflow_document(&wf) else {
        return OpResult::internal_error();
    };
    let Ok(canonical_str) = String::from_utf8(canonical_bytes) else {
        return OpResult::internal_error();
    };
    let Ok(extracted_schedules) = extract_workflow_schedules(&wf, Utc::now()) else {
        return OpResult::internal_error();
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
    let base = draft.base_version_id.as_deref().unwrap_or("");
    let workflow_name = if wf.name.is_empty() {
        wf.id.as_str()
    } else {
        wf.name.as_str()
    };

    let saved = match db_wl::save_workflow_version(
        pool,
        &SaveWorkflowVersionParams {
            org_id: &ctx.org_id,
            user_id: &ctx.user_id,
            workflow_id: &wf.id,
            workflow_name,
            canonical_dag_json: &canonical_str,
            upstream_health_sources: None,
            upstream_health_sources_provided: false,
            expected_base_version_id: Some(base),
            source: "mcp",
            schedules: &schedules,
        },
        || Uuid::new_v4().to_string(),
    )
    .await
    {
        Ok(res) => res,
        Err(SaveWorkflowVersionError::BaseMoved) => {
            return OpResult::error(
                StatusCode::CONFLICT,
                "publish_request_stale_base",
                "the workflow changed since the agent drafted this; reject it and let the agent draft again",
                None,
            );
        }
        Err(SaveWorkflowVersionError::RolloutActive) => {
            return OpResult::error(
                StatusCode::CONFLICT,
                "workflow_rollout_active",
                "finish the active rollout before publishing",
                None,
            );
        }
        Err(SaveWorkflowVersionError::Conflict) => {
            return OpResult::error(
                StatusCode::CONFLICT,
                "workflow_save_conflict",
                "a concurrent save changed the workflow; try again",
                None,
            );
        }
        Err(SaveWorkflowVersionError::NotFound | SaveWorkflowVersionError::IdTaken) => {
            return OpResult::error(
                StatusCode::CONFLICT,
                "workflow_unavailable",
                "the workflow no longer exists; reject this request",
                None,
            );
        }
        Err(SaveWorkflowVersionError::Other(_)) => return OpResult::internal_error(),
    };

    let mut extra = extra_audit_metadata.cloned().unwrap_or_default();
    extra.insert("versionId".to_owned(), json!(saved.version_id));
    extra.insert("version".to_owned(), json!(saved.version));
    settle_decision(
        resolver,
        ctx,
        &request,
        "published",
        Some(&saved.version_id),
        reason,
        Some(extra),
    )
    .await
}

async fn settle_decision(
    resolver: &AuthResolver,
    ctx: &AuthContext,
    request: &PublishRequestRow,
    status: &str,
    published_version_id: Option<&str>,
    reason: &str,
    extra: Option<Map<String, Value>>,
) -> OpResult {
    let pool = resolver.pool();
    let reason_opt = (!reason.is_empty()).then_some(reason);
    let Some(row) = (match db_pr::decide_publish_request(
        pool,
        &ctx.org_id,
        &request.id,
        status,
        &ctx.user_id,
        published_version_id,
        reason_opt,
    )
    .await
    {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    }) else {
        return OpResult::internal_error();
    };

    let audit_id = Uuid::new_v4().to_string();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let action = if status == "published" {
        "publish_request.approved"
    } else {
        "publish_request.rejected"
    };
    let mut meta = Map::new();
    meta.insert(
        "draftId".to_owned(),
        Value::String(request.draft_id.clone()),
    );
    meta.insert(
        "publishRequestId".to_owned(),
        Value::String(request.id.clone()),
    );
    meta.insert("reasons".to_owned(), serde_json::json!(request.reasons));
    meta.insert(
        "requestedBy".to_owned(),
        Value::String(request.requested_by.clone()),
    );
    if !reason.is_empty() {
        meta.insert("reason".to_owned(), Value::String(reason.to_owned()));
    }
    if let Some(ext) = extra {
        for (k, v) in ext {
            meta.insert(k, v);
        }
    }
    let audit_meta = Value::Object(meta);
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action,
            target_type: Some("workflow"),
            target_id: Some(&request.workflow_id),
            metadata: &audit_meta,
        },
    )
    .await;

    // A committed decision must still return even if enriching names fails.
    let viewer = Viewer::build(resolver, ctx, std::slice::from_ref(&row))
        .await
        .unwrap_or_else(|_| Viewer::empty(ctx.user_id.clone()));
    OpResult::ok(&serde_json::json!({
        "request": viewer.view(&row, Utc::now()),
    }))
}

struct Viewer {
    user_id: String,
    permitted: bool,
    second_person: bool,
    policy_error: bool,
    agents: HashMap<String, AgentClientNameRow>,
    context: HashMap<String, PublishRequestContextRow>,
}

impl Viewer {
    fn empty(user_id: String) -> Self {
        Self {
            user_id,
            permitted: false,
            second_person: false,
            policy_error: false,
            agents: HashMap::new(),
            context: HashMap::new(),
        }
    }

    async fn build(
        resolver: &AuthResolver,
        ctx: &AuthContext,
        rows: &[PublishRequestRow],
    ) -> Result<Self, sqlx::Error> {
        let mut viewer = Self::empty(ctx.user_id.clone());
        if is_person_mode(ctx.mode) {
            let role = resolver
                .resolve_role_from_membership(&ctx.org_id, &ctx.membership_role, ctx.mode)
                .await?;
            if let Some(ref r) = role
                && r.inherits_from.rank() >= Role::Editor.rank()
            {
                let perms = resolver.effective_permissions(&ctx.org_id, Some(r)).await?;
                viewer.permitted = perms.contains("workflows.write");
            }
        }
        let pool = resolver.pool();
        if viewer.permitted {
            match load_agents_require_second_person(pool, &ctx.org_id).await {
                Some(required) => {
                    viewer.second_person = required;
                    viewer.policy_error = false;
                }
                None => {
                    viewer.second_person = true;
                    viewer.policy_error = true;
                }
            }
        }

        let request_ids: Vec<String> = rows.iter().map(|r| r.id.clone()).collect();
        let cutoff = Utc::now() - Duration::hours(RECEIPT_LIFETIME_HOURS);
        for ctx_row in
            db_pr::list_publish_request_context(pool, &ctx.org_id, &request_ids, cutoff).await?
        {
            viewer.context.insert(ctx_row.id.clone(), ctx_row);
        }

        let mut agent_ids: HashSet<String> = HashSet::new();
        for row in rows {
            for actor in [&row.requested_by, &row.drafted_by] {
                if let Some(id) = actor.strip_prefix("agent:") {
                    agent_ids.insert(id.to_owned());
                }
            }
        }
        if !agent_ids.is_empty() {
            let ids_vec: Vec<String> = agent_ids.into_iter().collect();
            for agent in db_pr::list_agent_client_names(pool, &ctx.org_id, &ids_vec).await? {
                viewer.agents.insert(agent.id.clone(), agent);
            }
        }

        Ok(viewer)
    }

    fn refusal(&self, row: &PublishRequestRow, status: &str) -> Option<&'static str> {
        if status != "pending" {
            return Some("settled");
        }
        if !self.permitted {
            return Some("permission");
        }
        if row.requested_by == self.user_id {
            return Some("requester");
        }
        if self.policy_error {
            return Some("policy_unavailable");
        }
        if self.second_person {
            if row.on_behalf_of == self.user_id {
                return Some("second_person");
            }
            if let Some(client_id) = row.drafted_by.strip_prefix("agent:") {
                match self.agents.get(client_id) {
                    None => return Some("creator_unknown"),
                    Some(agent) if agent.created_by == self.user_id => {
                        return Some("second_person");
                    }
                    Some(_) => {}
                }
            } else if row.drafted_by == self.user_id {
                return Some("second_person");
            }
        }
        if let Some(c) = self.context.get(&row.id) {
            if c.base_version_id != c.latest_version_id {
                return Some("stale_base");
            }
            if c.receipt_status == "failed" || !c.receipt_current {
                return Some("stale");
            }
        }
        None
    }

    fn agent_name(&self, actor: &str) -> Value {
        actor
            .strip_prefix("agent:")
            .and_then(|id| self.agents.get(id))
            .map(|agent| Value::String(agent.name.clone()))
            .unwrap_or(Value::Null)
    }

    fn view(&self, row: &PublishRequestRow, now: DateTime<Utc>) -> Value {
        let status = if row.status == "pending" && now >= row.expires_at {
            "expired"
        } else {
            row.status.as_str()
        };
        let refusal = self.refusal(row, status);
        let (workflow_name, proposed_name) = match self.context.get(&row.id) {
            Some(c) if !c.live_name.is_empty() => {
                let proposed = if !c.draft_name.is_empty() && c.draft_name != c.live_name {
                    Value::String(c.draft_name.clone())
                } else {
                    Value::Null
                };
                (Value::String(c.live_name.clone()), proposed)
            }
            Some(c) if !c.draft_name.is_empty() => {
                (Value::String(c.draft_name.clone()), Value::Null)
            }
            _ => (Value::Null, Value::Null),
        };
        let decided_at = row
            .decided_at
            .map(|t| Value::String(format_rfc3339_secs(t)))
            .unwrap_or(Value::Null);

        serde_json::json!({
            "createdAt": format_rfc3339_secs(row.created_at),
            "decidedAt": decided_at,
            "decidedBy": row.decided_by,
            "decisionReason": row.decision_reason,
            "draftId": row.draft_id,
            "draftedBy": row.drafted_by,
            "drafterName": self.agent_name(&row.drafted_by),
            "expiresAt": format_rfc3339_secs(row.expires_at),
            "id": row.id,
            "onBehalfOf": row.on_behalf_of,
            "proposedName": proposed_name,
            "publishedVersionId": row.published_version_id,
            "qualificationId": row.qualification_id,
            "reasons": row.reasons,
            "requestedBy": row.requested_by,
            "requesterName": self.agent_name(&row.requested_by),
            "status": status,
            "viewer": {
                "canDecide": refusal.is_none(),
                "refusal": refusal,
            },
            "workflowId": row.workflow_id,
            "workflowName": workflow_name,
        })
    }
}

fn format_rfc3339_secs(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn not_found() -> OpResult {
    OpResult::error(
        StatusCode::NOT_FOUND,
        "publish_request_not_found",
        "publish request not found",
        None,
    )
}
