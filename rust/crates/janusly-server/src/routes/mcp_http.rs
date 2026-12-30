use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::SocketAddr;
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::extract::{ConnectInfo, Extension, State};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri, header};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use janusly_core::agentclient::{
    Capability, ceiling_permissions, ceiling_tools_sorted, is_well_formed_token,
    mcp_write_permission, missing_permissions, parse_capabilities, token_digest,
};
use janusly_core::agentsession::{
    EventRow, MAX_STORED_PER_SESSION, SessionDraftError, build_session_draft, convertibility,
    safe_observed_name, workflow_draft_digest,
};
use janusly_core::authoring::{
    Binding, BindingReport, CompileBriefRequest, IntentBrief, bind_proposal, bind_workflow_json,
    compile_brief, deterministic_workflow, proposal_generation_prompt,
};
use janusly_core::hookwire::{
    PublishCheck, PublishFixture, PublishFixtureExpectation, PublishFixtureRun,
};
use janusly_core::mcp_protocol::{
    CEILING_CAPABILITIES, MAX_DRAFT_RUNS_PER_HOUR, MAX_MCP_ERROR_SUMMARY_RUNES,
    MAX_MCP_PROPOSAL_ISSUES, MAX_MCP_REQUEST_BYTES, MAX_MCP_RESPONSE_BYTES,
    MAX_MCP_VERSIONS_LISTED, MAX_MCP_WORKFLOW_DOCUMENT_BYTES, MAX_QUALIFICATIONS_PER_HOUR,
    MCP_WRITES_CONSENT, MCP_WRITES_SETTING, TEMPLATE_GUIDE, WORKFLOW_DOCUMENT_SHAPE,
    actionable_issues, assurance_projection, audit_tool_name, bounded_mcp_text,
    bounded_output_value, call_subject, catalog_read_checks, effect_nodes, forwarded_plain_http,
    host_allowed, is_json_batch, is_valid_credential_name, known_mcp_tool, mcp_binding_report_view,
    mcp_http_allowed_hosts_from_env, mcp_http_refuse_forwarded_http_from_env, mcp_tool_catalog,
    mcp_workflow_proposal_view, negotiate_protocol_version, node_guides_json, parse_page_bounds,
    parse_publish_fixtures, publish_wait_message, safe_error_projection, scalar_string,
    scrub_secret_shapes_value, static_publish_checks, string_slice_view, stub_required,
    token_in_query, valid_mcp_identifier, valid_optional_mcp_cursor, valid_optional_mcp_identifier,
    validation_issue_views, write_gate_refused_by, www_authenticate_header,
};
use janusly_core::oauth::resolve_oauth_issuer_from_env;
use janusly_core::ops_rollout::{RecoveryFailureClass, resolve_recovery_autonomy_profile};
use janusly_core::rbac::{Mode, Source};
use janusly_core::reports::ActionSurface;
use janusly_core::semantic_recovery::{
    parse_semantic_recovery_candidate_payload, parse_semantic_recovery_validation_payload,
};
use janusly_core::tools::{
    AuthoringCatalog, MAX_OPERATOR_REASON_RUNES, WORKFLOW_STATUS_PAUSED_CIRCUIT_BREAKER,
    WORKFLOW_STATUS_PAUSED_MANUAL, catalog_digest, sanitize_operator_reason,
};
use janusly_core::wire::format_rfc3339_nano;
use janusly_core::workflow::{
    DomainIssue, ReadinessOptions, Workflow, canonical_workflow_document, check_workflow_readiness,
    compute_shrinks, extract_workflow_schedules, parse_workflow, reaches_out,
};
use janusly_core::workflow_validate::{CODE_NODE_TYPE_NOT_EXECUTABLE, validate_workflow};
use janusly_db::agent_sessions::{self as db_as, AgentClientAuthRow, NewSessionWorkflowDraft};
use janusly_db::credentials::{NewAuditLog, insert_audit_log_row};
use janusly_db::mcp_server::{self as db_mcp, WorkflowDraftFullRow};
use janusly_db::ops_rollout::{self as db_or, RecoveryCaseArtifactRow, RecoveryCaseDetailRow};
use janusly_db::org_admin as db_org;
use janusly_db::org_catalog as db_cat;
use janusly_db::publish_requests::{self as db_pr, DraftQualificationRow};
use janusly_db::runs as db_runs;
use janusly_db::workflow_lifecycle::{
    self as db_wl, PreparedRollback, ReactivateWorkflowError, RollbackWorkflowError,
    SaveWorkflowVersionError, SaveWorkflowVersionParams, ScheduleSyncEntry,
};
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use tokio::sync::OnceCell;
use uuid::Uuid;

use crate::AppState;
use crate::auth::{AuthContext, AuthResolver};
use crate::ratelimit::RateLimitOptions;
use crate::response::{OpResult, write_unversioned};
use crate::routes::org_catalog::{LookupError, lookup_coalesce};
use crate::routes::publish_requests::settle_qualification_if_running;
use crate::routes::reports::build_operations_brief;
use crate::routes::workflow_lifecycle::build_authoring_catalog;
use crate::run_engine::{
    CancelRunError, DraftTestSpec, RedriveError, RedriveOptions, ResumeWorkflowError,
    StartAdmissionRequest, StartFailure, admit_and_start_run, cancel_run_with_result,
    redrive_dead_letter_with_options, resume_workflow,
};
use crate::semantic_recovery_engine::{
    ManualReplacementInput, SemanticRecoveryError, create_recovery_candidates,
    diagnose_recovery_case, optional_recovery_diagnosis_enrichment, resolve_semantic_outcome_case,
    validate_recovery_case_candidate,
};

const SYSTEM_ORG_ID: &str = "system";
const RECEIPT_LIFETIME_HOURS: i64 = 24;
const REQUEST_LIFETIME_HOURS: i64 = 24;

/* --------------------- Transport & Auth Middleware ----------------------- */

fn plain_text_error(
    status: StatusCode,
    message: &str,
    www_authenticate: Option<&str>,
) -> Response<Body> {
    let mut builder = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .header("X-Content-Type-Options", "nosniff");
    if let Some(auth_hdr) = www_authenticate {
        builder = builder.header(header::WWW_AUTHENTICATE, auth_hdr);
    }
    builder
        .body(Body::from(format!("{message}\n")))
        .expect("plain error response")
}

fn json_response(status: StatusCode, value: &Value) -> Response<Body> {
    let bytes = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(bytes))
        .expect("json response")
}

fn resource_metadata_url_from_env() -> Option<String> {
    resolve_oauth_issuer_from_env()
        .map(|issuer| format!("{issuer}/.well-known/oauth-protected-resource/mcp"))
}

fn guard_http(headers: &HeaderMap, uri: &Uri) -> Option<Response<Body>> {
    if token_in_query(uri.query()).is_some() {
        return Some(plain_text_error(
            StatusCode::BAD_REQUEST,
            "credentials belong in the Authorization header, never in the URL",
            None,
        ));
    }
    if mcp_http_refuse_forwarded_http_from_env() {
        let protos: Vec<&str> = headers
            .get_all("x-forwarded-proto")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .collect();
        if forwarded_plain_http(protos) {
            return Some(plain_text_error(
                StatusCode::FORBIDDEN,
                "agent endpoints require https",
                None,
            ));
        }
    }
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let allowed = mcp_http_allowed_hosts_from_env();
    if !host_allowed(host, &allowed) {
        return Some(plain_text_error(
            StatusCode::FORBIDDEN,
            "host not allowed",
            None,
        ));
    }
    if headers.get(header::ORIGIN).is_some() {
        return Some(plain_text_error(
            StatusCode::FORBIDDEN,
            "browser origins are not allowed",
            None,
        ));
    }
    None
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let mut parts = raw.split_whitespace();
    let scheme = parts.next()?;
    let token = parts.next()?;
    if parts.next().is_some() || !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    Some(token)
}

use crate::routes::status_page::client_address;

struct McpPrincipal {
    client_id: String,
    name: String,
    org_id: String,
    created_by: String,
    capabilities: Vec<Capability>,
    tools: HashSet<&'static str>,
    permissions: HashSet<String>,
    scope_workflow_ids: Vec<String>,
    scope_tags: Vec<String>,
    expires_at: DateTime<Utc>,
    rate_limit_per_minute: i32,
}

impl McpPrincipal {
    fn actor_id(&self) -> String {
        format!("agent:{}", self.client_id)
    }

    fn scoped(&self) -> bool {
        !self.scope_workflow_ids.is_empty() || !self.scope_tags.is_empty()
    }
}

struct RejectedToken {
    reason: &'static str,
    client_id: String,
    org_id: String,
}

async fn resolve_mcp_principal(
    resolver: &AuthResolver,
    token: &str,
) -> Result<McpPrincipal, Result<RejectedToken, ()>> {
    let reject = |reason: &'static str, row: Option<&AgentClientAuthRow>| {
        Err(Ok(RejectedToken {
            reason,
            client_id: row.map(|r| r.id.clone()).unwrap_or_default(),
            org_id: row.map(|r| r.org_id.clone()).unwrap_or_default(),
        }))
    };

    if !is_well_formed_token(token) {
        return reject("malformed", None);
    }
    let digest = token_digest(token);
    let row = match db_as::get_agent_client_by_token_digest(resolver.pool(), &digest).await {
        Ok(Some(r)) => r,
        Ok(None) => return reject("unknown", None),
        Err(_) => return Err(Err(())),
    };
    let now = Utc::now();
    if row.revoked_at.is_some() {
        return reject("revoked", Some(&row));
    }
    if now >= row.expires_at {
        return reject("expired", Some(&row));
    }
    if row.access_expires_at.is_some_and(|exp| now >= exp) {
        return reject("expired", Some(&row));
    }
    let Ok(capabilities) = parse_capabilities(&row.capabilities) else {
        return reject("invalid_capabilities", Some(&row));
    };

    let role = match resolver
        .resolve_member_role(&row.org_id, &row.created_by, Mode::Supabase)
        .await
    {
        Ok(Some(r)) => r,
        Ok(None) => return reject("creator_removed", Some(&row)),
        Err(_) => return Err(Err(())),
    };
    let held: HashSet<String> = match resolver
        .effective_permissions(&row.org_id, Some(&role))
        .await
    {
        Ok(p) => p,
        Err(_) => return Err(Err(())),
    };
    let permissions: HashSet<String> = ceiling_permissions(&capabilities)
        .into_iter()
        .filter(|p| held.contains(*p))
        .map(str::to_owned)
        .collect();
    let tools: HashSet<&'static str> = ceiling_tools_sorted(&capabilities).into_iter().collect();

    if row
        .last_used_at
        .is_none_or(|t| now - t >= ChronoDuration::minutes(1))
    {
        let _ = db_as::touch_agent_client_last_used(resolver.pool(), &row.id).await;
    }

    Ok(McpPrincipal {
        client_id: row.id,
        name: row.name,
        org_id: row.org_id,
        created_by: row.created_by,
        capabilities,
        tools,
        permissions,
        scope_workflow_ids: row.scope_workflow_ids,
        scope_tags: row.scope_tags,
        expires_at: row.expires_at,
        rate_limit_per_minute: row.rate_limit_per_minute.max(1),
    })
}

async fn authenticate_mcp(
    state: &AppState,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
) -> Result<McpPrincipal, Response<Body>> {
    let meta_url = resource_metadata_url_from_env();
    let Some(token) = bearer_token(headers) else {
        let chal = www_authenticate_header(meta_url.as_deref(), false);
        return Err(plain_text_error(
            StatusCode::UNAUTHORIZED,
            "no bearer token",
            Some(&chal),
        ));
    };
    let Some(resolver) = state.auth.as_ref() else {
        return Err(plain_text_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "token verification is temporarily unavailable",
            None,
        ));
    };
    match resolve_mcp_principal(resolver, token).await {
        Ok(p) => Ok(p),
        Err(Err(())) => Err(plain_text_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "token verification is temporarily unavailable",
            None,
        )),
        Err(Ok(rej)) => {
            let addr = client_address(headers, peer);
            let limit_key = format!("ip:{addr}");
            if let Some(limiter) = state.limiter.as_ref()
                && let Err(limit_err) = limiter
                    .enforce(
                        &limit_key,
                        RateLimitOptions {
                            name: "mcp.auth.failed",
                            max: 20,
                            window: Duration::from_secs(60),
                        },
                    )
                    .await
            {
                let res = OpResult::error(
                    StatusCode::TOO_MANY_REQUESTS,
                    "rate_limited",
                    limit_err.to_string(),
                    None,
                );
                let mut resp = write_unversioned(res);
                if let Ok(hv) =
                    axum::http::HeaderValue::from_str(&limit_err.retry_after_sec.to_string())
                {
                    resp.headers_mut().insert(header::RETRY_AFTER, hv);
                }
                return Err(resp);
            }
            let org_id = if rej.org_id.is_empty() {
                SYSTEM_ORG_ID
            } else {
                rej.org_id.as_str()
            };
            let mut meta = Map::new();
            meta.insert("reason".to_owned(), json!(rej.reason));
            meta.insert("transport".to_owned(), json!("http"));
            if !addr.is_empty() {
                meta.insert("clientAddress".to_owned(), json!(addr));
            }
            let meta_val = Value::Object(meta);
            let _ = insert_audit_log_row(
                resolver.pool(),
                NewAuditLog {
                    id: &Uuid::new_v4().to_string(),
                    org_id,
                    user_id: Some("anonymous"),
                    action: "mcp.auth.rejected",
                    target_type: Some("agent_client"),
                    target_id: (!rej.client_id.is_empty()).then_some(rej.client_id.as_str()),
                    metadata: &meta_val,
                },
            )
            .await;
            let chal = www_authenticate_header(meta_url.as_deref(), true);
            Err(plain_text_error(
                StatusCode::UNAUTHORIZED,
                "invalid token",
                Some(&chal),
            ))
        }
    }
}

/* --------------------- Streamable HTTP Entry Point ----------------------- */

pub async fn handle_mcp(
    State(state): State<AppState>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    if let Some(err_resp) = guard_http(&headers, &uri) {
        return err_resp;
    }
    let principal = match authenticate_mcp(&state, &headers, peer.map(|Extension(c)| c.0)).await {
        Ok(p) => p,
        Err(err_resp) => return err_resp,
    };

    if method != Method::POST {
        return Response::builder()
            .status(StatusCode::METHOD_NOT_ALLOWED)
            .header(header::ALLOW, "POST")
            .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
            .body(Body::from("method not allowed\n"))
            .expect("405 response");
    }

    let raw = match to_bytes(body, MAX_MCP_REQUEST_BYTES + 1).await {
        Ok(b) => b,
        Err(_) => {
            return plain_text_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "request body too large",
                None,
            );
        }
    };
    if raw.len() > MAX_MCP_REQUEST_BYTES {
        return plain_text_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "request body too large",
            None,
        );
    }
    if is_json_batch(&raw) {
        return plain_text_error(
            StatusCode::BAD_REQUEST,
            "JSON-RPC batches are not accepted; send one message per request",
            None,
        );
    }

    let Ok(msg) = serde_json::from_slice::<Value>(&raw) else {
        return json_response(
            StatusCode::BAD_REQUEST,
            &json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": { "code": -32700, "message": "invalid JSON" }
            }),
        );
    };
    let Some(obj) = msg.as_object() else {
        return json_response(
            StatusCode::BAD_REQUEST,
            &json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": { "code": -32600, "message": "invalid JSON-RPC message" }
            }),
        );
    };

    let id = obj.get("id").cloned();
    let method_name = obj.get("method").and_then(Value::as_str).unwrap_or("");
    let params = obj.get("params").cloned().unwrap_or(Value::Null);

    // JSON-RPC notifications (no id) get 202 Accepted with empty body per Streamable HTTP spec.
    if id.is_none() {
        return Response::builder()
            .status(StatusCode::ACCEPTED)
            .body(Body::empty())
            .expect("202 response");
    }
    let req_id = id.unwrap();

    if method_name == "subscriptions/listen" {
        return json_response(
            StatusCode::OK,
            &json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": { "code": -32601, "message": "subscriptions/listen is not supported" }
            }),
        );
    }

    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return json_response(
            StatusCode::OK,
            &json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": { "code": -32603, "message": "internal server error" }
            }),
        );
    };

    match method_name {
        "initialize" => {
            let requested = params
                .as_object()
                .and_then(|p| p.get("protocolVersion"))
                .and_then(Value::as_str);
            let negotiated = negotiate_protocol_version(requested);
            json_response(
                StatusCode::OK,
                &json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "protocolVersion": negotiated,
                        "capabilities": {
                            "tools": {}
                        },
                        "serverInfo": {
                            "name": "janusly",
                            "title": "Janusly",
                            "version": "0.1.0"
                        }
                    }
                }),
            )
        }
        "ping" => json_response(
            StatusCode::OK,
            &json!({ "jsonrpc": "2.0", "id": req_id, "result": {} }),
        ),
        "tools/list" => {
            let visible: Vec<Value> = mcp_tool_catalog()
                .iter()
                .filter(|t| {
                    t.get("name")
                        .and_then(Value::as_str)
                        .is_some_and(|name| principal.tools.contains(name))
                })
                .cloned()
                .collect();
            json_response(
                StatusCode::OK,
                &json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": { "tools": visible }
                }),
            )
        }
        "tools/call" => {
            let ctx = McpCallContext::new(&state, pool, &principal);
            let result = ctx.handle_tools_call(params).await;
            json_response(
                StatusCode::OK,
                &json!({ "jsonrpc": "2.0", "id": req_id, "result": result }),
            )
        }
        _ => json_response(
            StatusCode::OK,
            &json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": { "code": -32601, "message": format!("method {method_name:?} not found") }
            }),
        ),
    }
}

/* --------------------- Request Guard & Tool Envelope --------------------- */

#[derive(Default)]
struct ToolInvocationDecision {
    tool_name: String,
    permissions: Vec<String>,
    write: bool,
    allowed: bool,
    reason: String,
    refused_by: Option<Value>,
    phase: String,
    subject: Option<BTreeMap<String, String>>,
    decided: bool,
}

enum ToolResult {
    Ok(Value),
    Expected(String),
    ExpectedJson(Value),
    Internal(&'static str),
}

impl ToolResult {
    fn ok(payload: Value) -> Self {
        Self::Ok(payload)
    }

    fn expected(msg: impl Into<String>) -> Self {
        Self::Expected(msg.into())
    }

    fn expected_report(msg: &str, mut report: Map<String, Value>) -> Self {
        report.insert("error".to_owned(), Value::String(msg.to_owned()));
        Self::ExpectedJson(Value::Object(report))
    }

    fn gate_error(code: &str, message: &str, path: &str, fix: &str) -> Self {
        let mut body = Map::new();
        body.insert("code".to_owned(), json!(code));
        body.insert("message".to_owned(), json!(message));
        if !path.is_empty() {
            body.insert("path".to_owned(), json!(path));
        }
        if !fix.is_empty() {
            body.insert("fix".to_owned(), json!(fix));
        }
        Self::ExpectedJson(json!({ "error": Value::Object(body) }))
    }

    fn gate_checks_error(message: &str, checks: &[PublishCheck]) -> Self {
        Self::ExpectedJson(json!({
            "error": {
                "code": "validation_failed",
                "message": message,
                "issues": checks,
            }
        }))
    }

    fn into_wire(self, tool_name: &str) -> Value {
        match self {
            Self::Ok(payload) => match serde_json::to_string_pretty(&payload) {
                Ok(text) if text.len() <= MAX_MCP_RESPONSE_BYTES => json!({
                    "content": [{ "type": "text", "text": text }],
                    "structuredContent": payload,
                }),
                Ok(_) => json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": "MCP response exceeds the bounded response limit" }],
                }),
                Err(_) => json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": format!("{tool_name} failed for an internal reason; retry later") }],
                }),
            },
            Self::Expected(msg) => {
                let text = bounded_mcp_text(&msg, MAX_MCP_ERROR_SUMMARY_RUNES);
                json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": text }],
                })
            }
            Self::ExpectedJson(val) => {
                let raw = serde_json::to_string(&val).unwrap_or_default();
                if raw.len() > MAX_MCP_RESPONSE_BYTES {
                    let fallback = val
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("request failed");
                    return Self::Expected(fallback.to_owned()).into_wire(tool_name);
                }
                json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": raw }],
                })
            }
            Self::Internal(detail) => {
                tracing::error!(tool = %tool_name, error = %detail, "mcp tool failed");
                json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": format!("{tool_name} failed for an internal reason; retry later") }],
                })
            }
        }
    }
}

struct McpCallContext<'a> {
    state: &'a AppState,
    pool: &'a PgPool,
    principal: &'a McpPrincipal,
    actor_id: String,
    scope_cache: OnceCell<Result<HashSet<String>, ()>>,
}

impl<'a> McpCallContext<'a> {
    fn new(state: &'a AppState, pool: &'a PgPool, principal: &'a McpPrincipal) -> Self {
        Self {
            state,
            pool,
            principal,
            actor_id: principal.actor_id(),
            scope_cache: OnceCell::new(),
        }
    }

    fn org_id(&self) -> &str {
        &self.principal.org_id
    }

    fn auth_context(&self) -> AuthContext {
        AuthContext {
            org_id: self.principal.org_id.clone(),
            user_id: self.actor_id.clone(),
            mode: Mode::Agent,
            source: Source::Mcp,
            service_token_suffix: String::new(),
            browser_session_id: String::new(),
            membership_role: String::new(),
            email: String::new(),
        }
    }

    async fn write_audit(
        &self,
        action: &str,
        target_type: Option<&str>,
        target_id: Option<&str>,
        metadata: Option<Value>,
    ) {
        let meta_val = metadata.unwrap_or_else(|| json!({}));
        let _ = insert_audit_log_row(
            self.pool,
            NewAuditLog {
                id: &Uuid::new_v4().to_string(),
                org_id: self.org_id(),
                user_id: Some(&self.actor_id),
                action,
                target_type,
                target_id,
                metadata: &meta_val,
            },
        )
        .await;
    }

    async fn audit_tool_decision(&self, decision: &ToolInvocationDecision) {
        let mut meta = Map::new();
        meta.insert("permissions".to_owned(), json!(decision.permissions));
        meta.insert("write".to_owned(), json!(decision.write));
        meta.insert("allowed".to_owned(), json!(decision.allowed));
        meta.insert("denial".to_owned(), json!(decision.reason));
        meta.insert("phase".to_owned(), json!(decision.phase));
        if let Some(ref rb) = decision.refused_by {
            meta.insert("refusedBy".to_owned(), rb.clone());
        }
        if let Some(ref subj) = decision.subject
            && !subj.is_empty()
        {
            meta.insert("subject".to_owned(), json!(subj));
        }
        meta.insert("transport".to_owned(), json!("http"));
        meta.insert(
            "agentClient".to_owned(),
            json!({ "id": self.principal.client_id, "name": self.principal.name }),
        );
        meta.insert("onBehalfOf".to_owned(), json!(self.principal.created_by));
        self.write_audit(
            "mcp.tool.invoked",
            Some("mcp_tool"),
            Some(&decision.tool_name),
            Some(Value::Object(meta)),
        )
        .await;
    }

    async fn reject_tool_request(
        &self,
        tool_name: &str,
        reason: &str,
        phase: &str,
        detail: &str,
    ) -> Value {
        let mut final_reason = reason.to_owned();
        let mut limited = false;
        if let Some(limiter) = self.state.limiter.as_ref() {
            let key = format!("{}:{}{}", self.org_id().len(), self.org_id(), self.actor_id);
            let bucket = format!("mcp.denied.{phase}");
            if let Err(err) = limiter
                .enforce(
                    &key,
                    RateLimitOptions {
                        name: &bucket,
                        max: 120,
                        window: Duration::from_secs(60),
                    },
                )
                .await
            {
                final_reason = err.to_string();
                limited = true;
            }
        }
        let decision = ToolInvocationDecision {
            tool_name: tool_name.to_owned(),
            permissions: Vec::new(),
            write: false,
            allowed: false,
            reason: final_reason.clone(),
            refused_by: None,
            phase: phase.to_owned(),
            subject: None,
            decided: true,
        };
        self.audit_tool_decision(&decision).await;
        let wire_msg = if !detail.is_empty() && !limited {
            detail.to_owned()
        } else {
            final_reason
        };
        ToolResult::expected(wire_msg).into_wire(tool_name)
    }

    async fn handle_tools_call(&self, params: Value) -> Value {
        let Some(params_obj) = params.as_object() else {
            return self
                .reject_tool_request(
                    "unknown",
                    "MCP tool request is malformed",
                    "request_decode",
                    "",
                )
                .await;
        };
        let raw_name = params_obj.get("name").and_then(Value::as_str).unwrap_or("");
        let tool_name = audit_tool_name(raw_name);
        let raw_bytes = serde_json::to_vec(&params).unwrap_or_default();
        if raw_bytes.len() > MAX_MCP_REQUEST_BYTES {
            return self
                .reject_tool_request(
                    &tool_name,
                    "MCP tool request is invalid or exceeds 256000 bytes",
                    "request_bounds",
                    "",
                )
                .await;
        }
        if !known_mcp_tool(raw_name) {
            return self
                .reject_tool_request(
                    &tool_name,
                    "MCP tool request did not pass the common authority envelope",
                    "request_decode",
                    &format!("unknown tool {tool_name:?}; tools/list shows the catalog"),
                )
                .await;
        }
        let args = match params_obj.get("arguments") {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(m)) => m.clone(),
            Some(_) => {
                return self
                    .reject_tool_request(
                        &tool_name,
                        "MCP tool request did not pass the common authority envelope",
                        "request_decode",
                        &format!(
                            "invalid arguments for {tool_name} (inputSchema in tools/list): arguments must be an object"
                        ),
                    )
                    .await;
            }
        };

        let mut decision = ToolInvocationDecision::default();
        let res = self.dispatch_tool(raw_name, &args, &mut decision).await;
        if !decision.decided {
            return self
                .reject_tool_request(
                    &tool_name,
                    "MCP tool request did not pass the common authority envelope",
                    "request_decode",
                    "",
                )
                .await;
        }
        decision.subject = call_subject(Some(&args));
        self.audit_tool_decision(&decision).await;
        res.into_wire(raw_name)
    }

    async fn guard_tool(
        &self,
        decision: &mut ToolInvocationDecision,
        tool_name: &str,
        permission: &str,
    ) -> Result<(), ToolResult> {
        self.guard_tool_any(decision, tool_name, &[permission])
            .await
    }

    async fn guard_write(
        &self,
        decision: &mut ToolInvocationDecision,
        tool_name: &str,
    ) -> Result<(), ToolResult> {
        let perm = mcp_write_permission(tool_name).unwrap_or("");
        self.guard_tool_any(decision, tool_name, &[perm]).await
    }

    async fn guard_tool_any(
        &self,
        decision: &mut ToolInvocationDecision,
        tool_name: &str,
        permissions: &[&str],
    ) -> Result<(), ToolResult> {
        let write = mcp_write_permission(tool_name).is_some();
        let mut required: Vec<String> = permissions.iter().map(|s| (*s).to_owned()).collect();
        required.sort();
        let mut allowed = true;
        let mut reason = String::new();
        let mut refused_by: Option<Value> = None;

        if !self.principal.tools.contains(tool_name) {
            allowed = false;
            reason = format!(
                "agent client lacks a capability that includes {tool_name}; agent.info lists the tools it can call."
            );
            if write {
                refused_by = Some(write_gate_refused_by(
                    "blocked_by_ceiling",
                    CEILING_CAPABILITIES,
                ));
            }
        }
        if allowed {
            let permissionless = tool_name == "agent.info" && required.is_empty();
            let has_perm = permissionless
                || required
                    .iter()
                    .any(|p| !p.is_empty() && self.principal.permissions.contains(p));
            if !has_perm {
                allowed = false;
                if !required.iter().any(|p| !p.is_empty()) {
                    reason = format!("MCP tool {tool_name} names no permission.");
                } else if required.len() == 1 {
                    reason = format!("MCP actor lacks permission {}.", required[0]);
                } else {
                    reason = format!(
                        "MCP actor lacks any required permission: {}.",
                        required.join(", ")
                    );
                }
                if write {
                    refused_by = Some(write_gate_refused_by(
                        "blocked_by_ceiling",
                        &required.join(","),
                    ));
                }
            }
        }
        if allowed && write {
            let server_on = std::env::var(MCP_WRITES_SETTING).as_deref() == Ok("true");
            if !server_on {
                allowed = false;
                reason = format!(
                    "MCP writes are disabled at the process level ({MCP_WRITES_SETTING} is not 'true')."
                );
                refused_by = Some(write_gate_refused_by(
                    "blocked_by_server",
                    MCP_WRITES_SETTING,
                ));
            } else {
                let consented = match db_org::get_org_config_value(
                    self.pool,
                    self.org_id(),
                    MCP_WRITES_CONSENT,
                )
                .await
                {
                    Ok(Some(raw)) => serde_json::from_str::<bool>(raw.0.get()).unwrap_or(false),
                    _ => false,
                };
                if !consented {
                    allowed = false;
                    reason = format!(
                        "MCP writes are not consented for this organization ({MCP_WRITES_CONSENT} is false)."
                    );
                    refused_by = Some(write_gate_refused_by(
                        "blocked_by_consent",
                        MCP_WRITES_CONSENT,
                    ));
                }
            }
        }

        let max_calls = if write { 60 } else { 120 };
        let mut phase = "guard";
        if let Some(limiter) = self.state.limiter.as_ref() {
            if let Err(err) = limiter
                .enforce(
                    &self.principal.client_id,
                    RateLimitOptions {
                        name: "mcp.agent",
                        max: self.principal.rate_limit_per_minute,
                        window: Duration::from_secs(60),
                    },
                )
                .await
            {
                allowed = false;
                reason = err.to_string();
                refused_by = None;
                phase = "rate_limit";
            }
            let (bucket, key) = if allowed {
                (format!("mcp.{tool_name}"), self.org_id().to_owned())
            } else {
                (
                    format!("mcp.denied.{tool_name}"),
                    format!("{}:{}{}", self.org_id().len(), self.org_id(), self.actor_id),
                )
            };
            if let Err(err) = limiter
                .enforce(
                    &key,
                    RateLimitOptions {
                        name: &bucket,
                        max: max_calls,
                        window: Duration::from_secs(60),
                    },
                )
                .await
            {
                allowed = false;
                reason = err.to_string();
                refused_by = None;
                phase = "rate_limit";
            }
        }

        *decision = ToolInvocationDecision {
            tool_name: tool_name.to_owned(),
            permissions: required,
            write,
            allowed,
            reason: reason.clone(),
            refused_by,
            phase: phase.to_owned(),
            subject: None,
            decided: true,
        };
        if allowed {
            Ok(())
        } else {
            Err(ToolResult::expected(reason))
        }
    }

    fn require_additional_permissions(
        &self,
        decision: &mut ToolInvocationDecision,
        tool_name: &str,
        permissions: &[String],
    ) -> Result<(), ToolResult> {
        let mut missing = Vec::new();
        let mut seen = HashSet::new();
        for perm in permissions {
            if perm.is_empty() || !seen.insert(perm.as_str()) {
                continue;
            }
            if !self.principal.permissions.contains(perm) {
                missing.push(perm.clone());
            }
        }
        if missing.is_empty() {
            return Ok(());
        }
        missing.sort();
        let joined = missing.join(", ");
        let reason = format!("MCP actor lacks candidate permission {joined}.");
        *decision = ToolInvocationDecision {
            tool_name: tool_name.to_owned(),
            permissions: missing.clone(),
            write: true,
            allowed: false,
            reason: reason.clone(),
            refused_by: Some(write_gate_refused_by(
                "blocked_by_ceiling",
                &missing.join(","),
            )),
            phase: "candidate_permissions".to_owned(),
            subject: None,
            decided: true,
        };
        Err(ToolResult::expected(reason))
    }

    /* --------------------- Scope Helpers --------------------------------- */

    async fn scope_set(&self) -> Result<&HashSet<String>, ()> {
        let res = self
            .scope_cache
            .get_or_init(|| async {
                let ids = db_mcp::resolve_agent_scope_workflow_ids(
                    self.pool,
                    self.org_id(),
                    &self.principal.scope_workflow_ids,
                    &self.principal.scope_tags,
                )
                .await
                .map_err(|_| ())?;
                Ok(ids.into_iter().collect())
            })
            .await;
        res.as_ref().map_err(|_| ())
    }

    async fn scope_list(&self) -> Result<Vec<String>, ()> {
        let set = self.scope_set().await?;
        let mut ids: Vec<String> = set.iter().cloned().collect();
        ids.sort();
        Ok(ids)
    }

    async fn workflow_visible(&self, workflow_id: &str) -> Result<bool, ()> {
        if !self.principal.scoped() {
            return Ok(true);
        }
        Ok(self.scope_set().await?.contains(workflow_id))
    }

    async fn run_visible(&self, run_id: &str) -> Result<bool, ()> {
        if !self.principal.scoped() {
            return Ok(true);
        }
        match db_mcp::get_run_workflow_for_org(self.pool, self.org_id(), run_id).await {
            Ok(None) => Ok(true),
            Ok(Some(row)) => {
                if row.created_by == self.actor_id {
                    return Ok(true);
                }
                self.workflow_visible(&row.workflow_id).await
            }
            Err(_) => Err(()),
        }
    }

    async fn dead_letter_visible(&self, dlq_id: &str) -> Result<bool, ()> {
        if !self.principal.scoped() {
            return Ok(true);
        }
        match db_mcp::get_dead_letter_workflow_for_org(self.pool, self.org_id(), dlq_id).await {
            Ok(None) => Ok(true),
            Ok(Some(wf_id)) => self.workflow_visible(&wf_id).await,
            Err(_) => Err(()),
        }
    }

    async fn recovery_case_visible(&self, case_id: &str) -> Result<bool, ()> {
        if !self.principal.scoped() {
            return Ok(true);
        }
        match db_mcp::get_recovery_case_workflow_for_org(self.pool, self.org_id(), case_id).await {
            Ok(None) => Ok(true),
            Ok(Some(wf_id)) => self.workflow_visible(&wf_id).await,
            Err(_) => Err(()),
        }
    }

    async fn draft_visible(&self, draft: &WorkflowDraftFullRow) -> Result<bool, ()> {
        if draft.created_by == self.actor_id {
            return Ok(true);
        }
        self.workflow_visible(&draft.workflow_id).await
    }

    async fn tenant_catalog(&self) -> Result<AuthoringCatalog, ()> {
        let mut catalog = build_authoring_catalog(self.pool, self.org_id()).await;
        if !self.principal.scoped() {
            return Ok(catalog);
        }
        let set = self.scope_set().await?;
        catalog
            .subworkflows
            .retain(|s| set.contains(&s.workflow_id));
        catalog.version = catalog_digest(&catalog);
        Ok(catalog)
    }

    async fn validation_report(&self, document: &Value) -> Map<String, Value> {
        let raw = serde_json::to_vec(document).unwrap_or_default();
        if raw.is_empty() || raw.len() > MAX_MCP_WORKFLOW_DOCUMENT_BYTES {
            let mut m = Map::new();
            m.insert("valid".to_owned(), json!(false));
            m.insert(
                "issues".to_owned(),
                json!([{
                    "code": "workflow_too_large",
                    "message": "workflow document is invalid or exceeds 128000 bytes",
                    "suggestion": "Split the workflow or remove large inline values."
                }]),
            );
            return m;
        }
        let wf = match parse_workflow(&raw) {
            Ok(w) => w,
            Err(issues) => {
                let mut m = Map::new();
                m.insert("valid".to_owned(), json!(false));
                m.insert("issues".to_owned(), json!(actionable_issues(&issues)));
                return m;
            }
        };
        let blocking: Vec<DomainIssue> = validate_workflow(&wf)
            .issues
            .into_iter()
            .filter(|i| i.code != CODE_NODE_TYPE_NOT_EXECUTABLE)
            .collect();
        let readiness = check_workflow_readiness(&wf, &readiness_options());
        let readiness_views: Vec<Value> = readiness
            .issues
            .iter()
            .take(MAX_MCP_PROPOSAL_ISSUES)
            .map(|i| {
                json!({
                    "code": i.code,
                    "severity": i.severity,
                    "nodeId": bounded_mcp_text(i.node_id.as_deref().unwrap_or(""), 160),
                    "message": bounded_mcp_text(&i.message, MAX_MCP_ERROR_SUMMARY_RUNES),
                    "suggestion": bounded_mcp_text(i.suggestion.as_deref().unwrap_or(""), MAX_MCP_ERROR_SUMMARY_RUNES),
                })
            })
            .collect();
        let mut report = Map::new();
        report.insert("valid".to_owned(), json!(blocking.is_empty()));
        report.insert("issues".to_owned(), json!(actionable_issues(&blocking)));
        report.insert(
            "readiness".to_owned(),
            json!({ "status": readiness.status, "issues": readiness_views }),
        );
        if self.principal.permissions.contains("credentials.read") {
            match self.tenant_catalog().await {
                Ok(catalog) => {
                    let (bindings, _, _) = bind_workflow_json(&catalog, document);
                    report.insert("bindings".to_owned(), mcp_binding_report_view(&bindings));
                }
                Err(()) => {
                    report.insert(
                        "bindingsWithheld".to_owned(),
                        json!("tenant bindings are temporarily unavailable"),
                    );
                }
            }
        } else {
            report.insert(
                "bindingsWithheld".to_owned(),
                json!("tenant bindings name credentials and require credentials.read"),
            );
        }
        report
    }

    /* --------------------- Tool Dispatch (38 tools) ---------------------- */

    async fn dispatch_tool(
        &self,
        tool: &str,
        args: &Map<String, Value>,
        decision: &mut ToolInvocationDecision,
    ) -> ToolResult {
        match tool {
            "agent.info" => self.tool_agent_info(decision).await,
            "workflows.save" => self.tool_workflows_save(args, decision).await,
            "runs.start" => self.tool_runs_start(args, decision).await,
            "runs.status" => self.tool_runs_status(args, decision).await,
            "runs.inspect" => self.tool_runs_inspect(args, decision).await,
            "runs.list" => self.tool_runs_list(args, decision).await,
            "workflows.list" => self.tool_workflows_list(args, decision).await,
            "workflows.assure" => self.tool_workflows_assure(args, decision).await,
            "dlq.list" => self.tool_dlq_list(args, decision).await,
            "dlq.redrive" => self.tool_dlq_redrive(args, decision).await,
            "drafts.save" => self.tool_drafts_save(args, decision).await,
            "sessions.to_draft" => self.tool_sessions_to_draft(args, decision).await,
            "drafts.get" => self.tool_drafts_get(args, decision).await,
            "drafts.list" => self.tool_drafts_list(args, decision).await,
            "workflows.test" => self.tool_workflows_test(args, decision).await,
            "workflows.qualify" => self.tool_workflows_qualify(args, decision).await,
            "qualifications.get" => self.tool_qualifications_get(args, decision).await,
            "workflows.publish" => self.tool_workflows_publish(args, decision).await,
            "publish.status" => self.tool_publish_status(args, decision).await,
            "credentials.request" => self.tool_credentials_request(args, decision).await,
            "operations.brief" => self.tool_operations_brief(decision).await,
            "workflows.propose" => self.tool_workflows_propose(args, decision).await,
            "recovery.cases.inspect" => self.tool_recovery_inspect(args, decision).await,
            "recovery.cases.diagnose" => self.tool_recovery_diagnose(args, decision).await,
            "recovery.cases.validate" => self.tool_recovery_validate(args, decision).await,
            "recovery.cases.apply" => self.tool_recovery_apply(args, decision).await,
            "catalog.describe" => self.tool_catalog_describe(args, decision).await,
            "workflows.validate" => self.tool_workflows_validate(args, decision).await,
            "catalog.list_types" => self.tool_catalog_list_types(decision).await,
            "catalog.lookup" => self.tool_catalog_lookup(args, decision).await,
            "workflows.get" => self.tool_workflows_get(args, decision).await,
            "workflows.rollback" => self.tool_workflows_rollback(args, decision).await,
            "workflows.deactivate" => self.tool_workflows_set_active(args, false, decision).await,
            "workflows.reactivate" => self.tool_workflows_set_active(args, true, decision).await,
            "workflows.pause" => self.tool_workflows_pause(args, decision).await,
            "workflows.resume" => self.tool_workflows_resume(args, decision).await,
            "runs.output" => self.tool_runs_output(args, decision).await,
            "runs.cancel" => self.tool_runs_cancel(args, decision).await,
            _ => ToolResult::expected(format!("unknown tool {tool:?}")),
        }
    }

    /* --------------------- Agent & Catalog Tools ------------------------- */

    async fn tool_agent_info(&self, decision: &mut ToolInvocationDecision) -> ToolResult {
        if let Err(err) = self.guard_tool_any(decision, "agent.info", &[]).await {
            return err;
        }
        let mut tools: Vec<&str> = self.principal.tools.iter().copied().collect();
        tools.sort_unstable();
        let mut permissions: Vec<&str> = self
            .principal
            .permissions
            .iter()
            .map(String::as_str)
            .collect();
        permissions.sort_unstable();
        let caps: Vec<&str> = self
            .principal
            .capabilities
            .iter()
            .map(|c| c.as_str())
            .collect();
        let missing = missing_permissions(
            &self.principal.capabilities,
            Some(&self.principal.permissions),
        );
        ToolResult::ok(json!({
            "kind": "agent",
            "clientId": self.principal.client_id,
            "name": self.principal.name,
            "organizationId": self.principal.org_id,
            "capabilities": caps,
            "tools": tools,
            "permissions": permissions,
            "missingPermissions": missing,
            "scope": {
                "workflowIds": self.principal.scope_workflow_ids,
                "tags": self.principal.scope_tags,
            },
            "expiresAt": format_rfc3339_secs(self.principal.expires_at),
            "rateLimitPerMinute": self.principal.rate_limit_per_minute,
        }))
    }

    async fn tool_catalog_describe(
        &self,
        args: &Map<String, Value>,
        decision: &mut ToolInvocationDecision,
    ) -> ToolResult {
        let section = str_arg(args, "section");
        let tool_name = str_arg(args, "tool");
        let permission = if section == "credentials" {
            "credentials.read"
        } else {
            "workflows.read"
        };
        if let Err(err) = self
            .guard_tool(decision, "catalog.describe", permission)
            .await
        {
            return err;
        }
        if !tool_name.is_empty() && section != "tools" {
            return ToolResult::expected("tool is only valid with section=tools");
        }
        let Ok(catalog) = self.tenant_catalog().await else {
            return ToolResult::Internal("catalog lookup failed");
        };
        let mut view = Map::new();
        view.insert("catalogVersion".to_owned(), json!(catalog.version));
        match section {
            "" => {
                let guides = node_guides_json();
                let types: Vec<&str> = guides
                    .iter()
                    .filter_map(|g| g.get("type").and_then(Value::as_str))
                    .collect();
                view.insert(
                    "sections".to_owned(),
                    json!(["nodes", "tools", "credentials", "triggers", "subworkflows"]),
                );
                view.insert("nodeTypes".to_owned(), json!(types));
                view.insert("toolCount".to_owned(), json!(catalog.builtin_tools.len()));
                view.insert(
                    "credentialCount".to_owned(),
                    json!(catalog.credentials.len()),
                );
            }
            "nodes" => {
                view.insert("documentShape".to_owned(), json!(WORKFLOW_DOCUMENT_SHAPE));
                view.insert("templates".to_owned(), json!(TEMPLATE_GUIDE));
                view.insert("nodeTypes".to_owned(), json!(node_guides_json()));
            }
            "tools" => {
                if tool_name.is_empty() {
                    let tools: Vec<Value> = catalog
                        .builtin_tools
                        .iter()
                        .map(|t| {
                            json!({
                                "name": t.name,
                                "description": t.description,
                                "required": t.required,
                                "writeSide": t.write_side,
                            })
                        })
                        .collect();
                    view.insert("tools".to_owned(), json!(tools));
                } else if let Some(found) =
                    catalog.builtin_tools.iter().find(|t| t.name == tool_name)
                {
                    view.insert(
                        "tool".to_owned(),
                        serde_json::to_value(found).unwrap_or(Value::Null),
                    );
                } else {
                    return ToolResult::expected(
                        "unknown tool; catalog.describe section=tools lists every name",
                    );
                }
            }
            "credentials" => {
                view.insert("credentials".to_owned(), json!(catalog.credentials));
                view.insert("mcpTools".to_owned(), json!(catalog.mcp_tools));
                view.insert("warnings".to_owned(), json!(catalog.warnings));
            }
            "triggers" => {
                view.insert("triggers".to_owned(), json!(catalog.triggers));
            }
            "subworkflows" => {
                view.insert("subworkflows".to_owned(), json!(catalog.subworkflows));
            }
            _ => {
                return ToolResult::expected(
                    "section must be nodes, tools, credentials, triggers or subworkflows; omit it for the index",
                );
            }
        }
        ToolResult::ok(Value::Object(view))
    }

    async fn tool_workflows_validate(
        &self,
        args: &Map<String, Value>,
        decision: &mut ToolInvocationDecision,
    ) -> ToolResult {
        if let Err(err) = self
            .guard_tool(decision, "workflows.validate", "workflows.read")
            .await
        {
            return err;
        }
        let doc = args.get("workflow").cloned().unwrap_or(Value::Null);
        let report = self.validation_report(&doc).await;
        ToolResult::ok(Value::Object(report))
    }

    async fn tool_catalog_list_types(&self, decision: &mut ToolInvocationDecision) -> ToolResult {
        if let Err(err) = self
            .guard_tool(decision, "catalog.list_types", "workflows.read")
            .await
        {
            return err;
        }
        let Ok(rows) = db_cat::list_catalog_types(self.pool, self.org_id()).await else {
            return ToolResult::Internal("catalog types lookup failed");
        };
        let counts: HashMap<String, i64> =
            match db_cat::count_catalog_entries_by_type(self.pool, self.org_id()).await {
                Ok(c) => c.into_iter().map(|r| (r.type_id, r.entry_count)).collect(),
                Err(_) => return ToolResult::Internal("catalog type counts failed"),
            };
        let views: Vec<Value> = rows
            .into_iter()
            .map(|r| {
                let entry_count = counts.get(&r.id).copied().unwrap_or(0);
                json!({
                    "id": r.id,
                    "slug": r.slug,
                    "name": r.name,
                    "description": r.description,
                    "entryCount": entry_count,
                    "createdAt": format_rfc3339_nano(r.created_at),
                    "updatedAt": format_rfc3339_nano(r.updated_at),
                })
            })
            .collect();
        ToolResult::ok(json!({ "types": views }))
    }

    async fn tool_catalog_lookup(
        &self,
        args: &Map<String, Value>,
        decision: &mut ToolInvocationDecision,
    ) -> ToolResult {
        if let Err(err) = self
            .guard_tool(decision, "catalog.lookup", "workflows.read")
            .await
        {
            return err;
        }
        let type_slug = str_arg(args, "type");
        let key = str_arg(args, "key");
        let fallback_key = str_arg(args, "fallbackKey");
        let path = str_arg(args, "path");
        let mut keys = vec![key];
        if !fallback_key.is_empty() {
            keys.push(fallback_key);
        }
        match lookup_coalesce(self.pool, self.org_id(), type_slug, &keys, path).await {
            Ok(res) => ToolResult::ok(json!({
                "found": res.found,
                "type": res.type_slug,
                "key": res.key,
                "resolvedKey": res.resolved_key,
                "path": res.path,
                "hops": res.hops,
                "cycleDetected": res.cycle_detected,
                "entry": res.entry,
                "value": res.value,
            })),
            Err(LookupError::Validation(e)) => ToolResult::expected(e.to_string()),
            Err(LookupError::Db) => ToolResult::Internal("catalog lookup failed"),
        }
    }

    /* --------------------- Core Workflow & Run Tools --------------------- */

    async fn tool_workflows_save(
        &self,
        args: &Map<String, Value>,
        decision: &mut ToolInvocationDecision,
    ) -> ToolResult {
        if let Err(err) = self.guard_write(decision, "workflows.save").await {
            return err;
        }
        let doc = args.get("workflow").cloned().unwrap_or(Value::Null);
        let raw = serde_json::to_vec(&doc).unwrap_or_default();
        if raw.is_empty() || raw.len() > MAX_MCP_WORKFLOW_DOCUMENT_BYTES {
            return ToolResult::expected("workflow document is invalid or exceeds 128000 bytes");
        }
        let Ok(mut wf) = parse_workflow(&raw) else {
            return ToolResult::expected_report(
                "workflow contract invalid",
                self.validation_report(&doc).await,
            );
        };
        if !valid_optional_mcp_identifier(&wf.id) {
            return ToolResult::expected("workflow id must be at most 256 characters");
        }
        for issue in validate_workflow(&wf).issues {
            if issue.code != CODE_NODE_TYPE_NOT_EXECUTABLE {
                return ToolResult::expected_report(
                    "workflow validation failed",
                    self.validation_report(&doc).await,
                );
            }
        }
        if wf.id.is_empty() {
            wf.id = Uuid::new_v4().to_string();
        }
        if wf.name.is_empty() {
            wf.name = wf.id.clone();
        }
        let Ok(canonical) = canonical_workflow_document(&wf) else {
            return ToolResult::expected("workflow save failed");
        };
        let Ok(dag_json_str) = String::from_utf8(canonical) else {
            return ToolResult::expected("workflow save failed");
        };
        let schedules = match extract_schedule_sync_entries(&wf) {
            Ok(s) => s,
            Err(_) => return ToolResult::expected("workflow save failed"),
        };
        let params = SaveWorkflowVersionParams {
            org_id: self.org_id(),
            user_id: &self.actor_id,
            workflow_id: &wf.id,
            workflow_name: &wf.name,
            canonical_dag_json: &dag_json_str,
            upstream_health_sources: None,
            upstream_health_sources_provided: false,
            expected_base_version_id: None,
            source: "mcp",
            schedules: &schedules,
        };
        let committed =
            match db_wl::save_workflow_version(self.pool, &params, || Uuid::new_v4().to_string())
                .await
            {
                Ok(res) => res,
                Err(SaveWorkflowVersionError::NotFound) => {
                    return ToolResult::expected("workflow not found");
                }
                Err(SaveWorkflowVersionError::IdTaken) => {
                    return ToolResult::expected("workflow id is already taken");
                }
                Err(SaveWorkflowVersionError::RolloutActive) => {
                    return ToolResult::expected(
                        "finish the active workflow rollout before saving a new version",
                    );
                }
                Err(SaveWorkflowVersionError::Conflict) => {
                    return ToolResult::expected(
                        "concurrent workflow save conflict; retry with the latest workflow state",
                    );
                }
                Err(_) => return ToolResult::expected("workflow save failed"),
            };
        self.write_audit(
            "workflow.saved",
            Some("workflow"),
            Some(&wf.id),
            Some(json!({
                "version": committed.version,
                "attempts": committed.attempts,
                "versionSource": "mcp",
            })),
        )
        .await;
        ToolResult::ok(json!({
            "workflowId": wf.id,
            "versionId": committed.version_id,
            "version": committed.version,
        }))
    }

    async fn tool_runs_start(
        &self,
        args: &Map<String, Value>,
        decision: &mut ToolInvocationDecision,
    ) -> ToolResult {
        if let Err(err) = self.guard_write(decision, "runs.start").await {
            return err;
        }
        let mut workflow_id = str_arg(args, "workflowId").trim().to_owned();
        let mut requested_version_id = str_arg(args, "workflowVersionId").trim().to_owned();
        let version_requested = !requested_version_id.is_empty();
        let mut idempotency_key = str_arg(args, "idempotencyKey").trim().to_owned();
        let mut document = args.get("workflow").filter(|v| !v.is_null()).cloned();
        let input = args.get("input").filter(|v| !v.is_null()).cloned();

        if !valid_optional_mcp_identifier(&requested_version_id)
            || !valid_optional_mcp_identifier(&workflow_id)
            || !valid_optional_mcp_identifier(&idempotency_key)
        {
            return ToolResult::expected(
                "workflowId, workflowVersionId and idempotencyKey must be at most 256 characters",
            );
        }
        if workflow_id.is_empty() == document.is_none() {
            return ToolResult::expected(
                "pass exactly one of workflowId or workflow; workflows.list shows saved ids",
            );
        }
        if document.is_some() {
            return ToolResult::expected(
                "an agent client starts saved workflows by workflowId; it cannot run an unsaved document",
            );
        }
        if !idempotency_key.is_empty() {
            idempotency_key = format!("{}:{idempotency_key}", self.actor_id);
        }
        if !workflow_id.is_empty() {
            match self.workflow_visible(&workflow_id).await {
                Ok(true) => {}
                Ok(false) => {
                    return ToolResult::expected(
                        "workflow not found or deactivated; workflows.list shows active workflows",
                    );
                }
                Err(()) => return ToolResult::Internal("scope lookup failed"),
            }
            match db_mcp::get_active_workflow_basic(self.pool, self.org_id(), &workflow_id).await {
                Ok(Some(_)) => {}
                Ok(None) => {
                    return ToolResult::expected(
                        "workflow not found or deactivated; workflows.list shows active workflows",
                    );
                }
                Err(_) => return ToolResult::expected("workflow lookup failed"),
            }
            let latest = match db_mcp::list_workflow_versions_mcp(
                self.pool,
                self.org_id(),
                &workflow_id,
                None,
                1,
            )
            .await
            {
                Ok(mut rows) if !rows.is_empty() => rows.remove(0),
                Ok(_) => return ToolResult::expected("workflow has no saved version"),
                Err(_) => return ToolResult::expected("workflow lookup failed"),
            };
            if !requested_version_id.is_empty() && requested_version_id != latest.id {
                return ToolResult::expected(
                    "workflowVersionId is not this workflow's latest version; omit it to run the latest, or read the latest with workflows.get",
                );
            }
            let Ok(doc_val) = serde_json::from_str::<Value>(latest.dag_json.0.get()) else {
                return ToolResult::expected("saved workflow version is unreadable");
            };
            document = Some(doc_val);
            requested_version_id = latest.id;
        }

        let doc = document.unwrap_or(Value::Null);
        let req_raw = serde_json::to_vec(&json!({
            "workflow": doc,
            "workflowVersionId": requested_version_id,
            "input": input,
        }))
        .unwrap_or_default();
        if req_raw.len() > MAX_MCP_REQUEST_BYTES {
            return ToolResult::expected("run request is invalid or exceeds 256000 bytes");
        }
        let doc_raw = serde_json::to_vec(&doc).unwrap_or_default();
        if doc_raw.len() > MAX_MCP_WORKFLOW_DOCUMENT_BYTES {
            return ToolResult::expected("workflow document is invalid or exceeds 128000 bytes");
        }
        let Ok(wf) = parse_workflow(&doc_raw) else {
            return ToolResult::expected_report(
                "workflow contract invalid",
                self.validation_report(&doc).await,
            );
        };
        if !valid_optional_mcp_identifier(&wf.id) {
            return ToolResult::expected("workflow id must be at most 256 characters");
        }
        match self.workflow_visible(&wf.id).await {
            Ok(true) => {}
            Ok(false) => {
                return ToolResult::expected(
                    "a scoped agent client starts only workflows in its scope; pass a workflowId from workflows.list",
                );
            }
            Err(()) => return ToolResult::Internal("scope lookup failed"),
        }

        let by_wf_id = !workflow_id.is_empty();
        workflow_id = wf.id.clone();
        let started = match admit_and_start_run(
            self.state,
            self.pool,
            StartAdmissionRequest {
                org_id: self.org_id().to_owned(),
                created_by: self.actor_id.clone(),
                service_principal: self.actor_id.clone(),
                workflow: Box::new(wf),
                requested_version_id,
                by_workflow_id: by_wf_id,
                pin_version: false,
                version_requested,
                input,
                idempotency_key,
                rerun: None,
                draft_test: None,
                source_trigger_event_id: String::new(),
            },
        )
        .await
        {
            Ok(res) => res,
            Err(StartFailure::Rejection { code, message, .. }) => {
                if code == "validation_failed" {
                    return ToolResult::expected_report(
                        "workflow validation failed",
                        self.validation_report(&doc).await,
                    );
                }
                if code == "idempotency_key_mismatch" {
                    return ToolResult::gate_error(
                        "idempotency_key_mismatch",
                        &message,
                        "/idempotencyKey",
                        "Reuse an idempotencyKey only with the same request, or pass a new key.",
                    );
                }
                return ToolResult::expected(format!("{code}: {message}"));
            }
            Err(StartFailure::InputInvalid(errs)) => {
                return ToolResult::expected(format!(
                    "Input validation failed: {}",
                    errs.join("; ")
                ));
            }
            Err(_) => return ToolResult::Internal("start run failed"),
        };

        if started.replayed {
            let own = db_mcp::get_mcp_run_record(self.pool, self.org_id(), &started.run_id)
                .await
                .ok()
                .flatten()
                .and_then(|r| r.created_by)
                .is_some_and(|c| c == self.actor_id);
            if !own {
                return ToolResult::gate_error(
                    "idempotency_key_mismatch",
                    "idempotencyKey was already used by another caller",
                    "/idempotencyKey",
                    "Choose a new idempotencyKey.",
                );
            }
            return ToolResult::ok(json!({ "runId": started.run_id, "replayed": true }));
        }

        let action = if started.binding.bound {
            "run.started"
        } else {
            "run.started.adhoc"
        };
        self.write_audit(
            action,
            Some("run"),
            Some(&started.run_id),
            Some(json!({
                "workflowId": workflow_id,
                "workflowVersionId": started.binding.version_id,
                "adhoc": !started.binding.bound,
            })),
        )
        .await;
        ToolResult::ok(json!({ "runId": started.run_id }))
    }

    async fn tool_runs_status(
        &self,
        args: &Map<String, Value>,
        decision: &mut ToolInvocationDecision,
    ) -> ToolResult {
        if let Err(err) = self.guard_tool(decision, "runs.status", "runs.read").await {
            return err;
        }
        let run_id = str_arg(args, "runId");
        if !valid_mcp_identifier(run_id) {
            return ToolResult::expected("runId is required and must be at most 256 characters");
        }
        match self.run_visible(run_id).await {
            Ok(true) => {}
            Ok(false) => return ToolResult::expected("run not found"),
            Err(()) => return ToolResult::Internal("scope lookup failed"),
        }
        let run = match db_mcp::get_mcp_run_record(self.pool, self.org_id(), run_id).await {
            Ok(Some(r)) => r,
            Ok(None) => return ToolResult::expected("run not found"),
            Err(_) => return ToolResult::Internal("run lookup failed"),
        };
        let Ok(nodes) = db_mcp::list_mcp_run_nodes(self.pool, self.org_id(), run_id).await else {
            return ToolResult::Internal("run nodes lookup failed");
        };
        let mut node_views = Map::new();
        for node in nodes {
            node_views.insert(
                node.node_id,
                json!({
                    "status": node.status,
                    "attempts": node.attempts.unwrap_or(0),
                }),
            );
        }
        ToolResult::ok(json!({
            "runId": run.id,
            "status": run.status,
            "nodes": Value::Object(node_views),
            "outputAvailable": run.output_json.as_ref().is_some_and(|j| !j.0.get().is_empty()),
        }))
    }

    async fn tool_runs_inspect(
        &self,
        args: &Map<String, Value>,
        decision: &mut ToolInvocationDecision,
    ) -> ToolResult {
        if let Err(err) = self.guard_tool(decision, "runs.inspect", "runs.read").await {
            return err;
        }
        let run_id = str_arg(args, "runId");
        if !valid_mcp_identifier(run_id) {
            return ToolResult::expected("runId is required and must be at most 256 characters");
        }
        match self.run_visible(run_id).await {
            Ok(true) => {}
            Ok(false) => return ToolResult::expected("run not found"),
            Err(()) => return ToolResult::Internal("scope lookup failed"),
        }
        let run = match db_mcp::get_mcp_run_record(self.pool, self.org_id(), run_id).await {
            Ok(Some(r)) => r,
            Ok(None) => return ToolResult::expected("run not found"),
            Err(_) => return ToolResult::Internal("run lookup failed"),
        };
        let Ok(nodes) = db_mcp::list_mcp_run_nodes(self.pool, self.org_id(), run_id).await else {
            return ToolResult::Internal("run nodes lookup failed");
        };
        let Ok(events) = db_mcp::list_mcp_run_events(self.pool, self.org_id(), run_id, 50).await
        else {
            return ToolResult::Internal("run events lookup failed");
        };
        let node_views: Vec<Value> = nodes
            .into_iter()
            .map(|n| {
                json!({
                    "nodeId": n.node_id,
                    "status": n.status,
                    "attempts": n.attempts.unwrap_or(0),
                    "stateAvailable": n.state_json.as_ref().is_some_and(|j| !j.0.get().is_empty()),
                    "error": safe_error_projection(n.error_json.as_ref().map(|j| j.0.get())),
                })
            })
            .collect();
        let event_views: Vec<Value> = events
            .into_iter()
            .map(|e| {
                json!({
                    "type": e.event_type,
                    "nodeId": e.node_id.unwrap_or_default(),
                })
            })
            .collect();
        ToolResult::ok(json!({
            "runId": run.id,
            "status": run.status,
            "inputAvailable": run.input_json.as_ref().is_some_and(|j| !j.0.get().is_empty()),
            "outputAvailable": run.output_json.as_ref().is_some_and(|j| !j.0.get().is_empty()),
            "nodes": node_views,
            "recentEvents": event_views,
        }))
    }

    async fn tool_runs_list(
        &self,
        args: &Map<String, Value>,
        decision: &mut ToolInvocationDecision,
    ) -> ToolResult {
        if let Err(err) = self.guard_tool(decision, "runs.list", "runs.read").await {
            return err;
        }
        let limit = int_arg(args, "limit");
        let cursor = str_arg(args, "cursor");
        let workflow_id = str_arg(args, "workflowId");
        let status = str_arg(args, "status");
        if !valid_optional_mcp_cursor(cursor) || !valid_optional_mcp_identifier(workflow_id) {
            return ToolResult::expected(
                "runs list cursor or workflowId exceeds its bounded length",
            );
        }
        if !status.is_empty() && !matches!(status, "running" | "succeeded" | "failed" | "cancelled")
        {
            return ToolResult::expected(
                "run status must be running, succeeded, failed, or cancelled",
            );
        }
        let page = match parse_page_bounds(limit, cursor) {
            Ok(p) => p,
            Err(msg) => return ToolResult::expected(msg),
        };
        let wf_filter = (!workflow_id.is_empty()).then_some(workflow_id);
        let st_filter = (!status.is_empty()).then_some(status);
        let mut rows = if self.principal.scoped() {
            let Ok(ids) = self.scope_list().await else {
                return ToolResult::Internal("scope lookup failed");
            };
            match db_mcp::list_agent_scoped_runs(
                self.pool,
                self.org_id(),
                &ids,
                page.before,
                &page.before_id,
                wf_filter,
                st_filter,
                page.limit + 1,
            )
            .await
            {
                Ok(r) => r,
                Err(_) => return ToolResult::Internal("runs list failed"),
            }
        } else {
            match db_mcp::list_run_summaries_mcp(
                self.pool,
                self.org_id(),
                page.before,
                &page.before_id,
                wf_filter,
                st_filter,
                page.limit + 1,
            )
            .await
            {
                Ok(r) => r,
                Err(_) => return ToolResult::Internal("runs list failed"),
            }
        };
        let has_more = rows.len() as i64 > page.limit;
        if has_more {
            rows.truncate(page.limit as usize);
        }
        let next_cursor = has_more
            .then(|| {
                rows.last()
                    .map(|r| format!("{}|{}", format_rfc3339_nano(r.created_at), r.id))
            })
            .flatten();
        let items: Vec<Value> = rows
            .into_iter()
            .map(|r| {
                json!({
                    "runId": r.id,
                    "status": r.status,
                    "workflowId": r.workflow_id,
                    "workflowName": bounded_mcp_text(&r.workflow_name, 240),
                    "createdAt": format_rfc3339_nano(r.created_at),
                })
            })
            .collect();
        let mut payload = Map::new();
        payload.insert("runs".to_owned(), Value::Array(items));
        payload.insert("hasMore".to_owned(), json!(has_more));
        if let Some(nc) = next_cursor {
            payload.insert("nextCursor".to_owned(), json!(nc));
        }
        ToolResult::ok(Value::Object(payload))
    }

    async fn tool_workflows_list(
        &self,
        args: &Map<String, Value>,
        decision: &mut ToolInvocationDecision,
    ) -> ToolResult {
        if let Err(err) = self
            .guard_tool(decision, "workflows.list", "workflows.read")
            .await
        {
            return err;
        }
        let limit = int_arg(args, "limit");
        let cursor = str_arg(args, "cursor");
        if !valid_optional_mcp_cursor(cursor) {
            return ToolResult::expected("workflow list cursor exceeds 1024 characters");
        }
        let page = match parse_page_bounds(limit, cursor) {
            Ok(p) => p,
            Err(msg) => return ToolResult::expected(msg),
        };
        let mut rows = if self.principal.scoped() {
            let Ok(ids) = self.scope_list().await else {
                return ToolResult::Internal("scope lookup failed");
            };
            match db_mcp::list_agent_scoped_workflows(
                self.pool,
                self.org_id(),
                &ids,
                page.before,
                &page.before_id,
                page.limit + 1,
            )
            .await
            {
                Ok(r) => r,
                Err(_) => return ToolResult::Internal("workflows list failed"),
            }
        } else {
            match db_mcp::list_workflow_rows_mcp(
                self.pool,
                self.org_id(),
                page.before,
                &page.before_id,
                page.limit + 1,
            )
            .await
            {
                Ok(r) => r,
                Err(_) => return ToolResult::Internal("workflows list failed"),
            }
        };
        let has_more = rows.len() as i64 > page.limit;
        if has_more {
            rows.truncate(page.limit as usize);
        }
        let next_cursor = has_more
            .then(|| {
                rows.last()
                    .map(|r| format!("{}|{}", format_rfc3339_nano(r.created_at), r.id))
            })
            .flatten();
        let items: Vec<Value> = rows
            .into_iter()
            .map(|r| {
                json!({
                    "workflowId": r.id,
                    "name": bounded_mcp_text(&r.name, 240),
                    "createdAt": format_rfc3339_nano(r.created_at),
                    "runCount": r.run_count,
                    "lastRunStatus": r.last_run_status,
                })
            })
            .collect();
        let mut payload = Map::new();
        payload.insert("workflows".to_owned(), Value::Array(items));
        payload.insert("hasMore".to_owned(), json!(has_more));
        if let Some(nc) = next_cursor {
            payload.insert("nextCursor".to_owned(), json!(nc));
        }
        ToolResult::ok(Value::Object(payload))
    }

    async fn tool_workflows_assure(
        &self,
        args: &Map<String, Value>,
        decision: &mut ToolInvocationDecision,
    ) -> ToolResult {
        if let Err(err) = self
            .guard_tool(decision, "workflows.assure", "workflows.read")
            .await
        {
            return err;
        }
        let workflow_id = str_arg(args, "workflowId");
        if !valid_mcp_identifier(workflow_id) {
            return ToolResult::expected(
                "workflowId is required and must be at most 256 characters",
            );
        }
        match self.workflow_visible(workflow_id).await {
            Ok(true) => {}
            Ok(false) => return ToolResult::expected("workflow not found"),
            Err(()) => return ToolResult::Internal("scope lookup failed"),
        }
        let workflow =
            match db_mcp::get_active_workflow_basic(self.pool, self.org_id(), workflow_id).await {
                Ok(Some(w)) => w,
                Ok(None) => return ToolResult::expected("workflow not found"),
                Err(_) => return ToolResult::Internal("workflow lookup failed"),
            };
        let version = match db_mcp::list_workflow_versions_mcp(
            self.pool,
            self.org_id(),
            &workflow.id,
            None,
            1,
        )
        .await
        {
            Ok(mut rows) if !rows.is_empty() => rows.remove(0),
            Ok(_) => return ToolResult::expected("workflow has no saved version"),
            Err(_) => return ToolResult::Internal("version lookup failed"),
        };
        match parse_workflow(version.dag_json.0.get().as_bytes()) {
            Err(issues) => ToolResult::ok(json!({
                "workflowId": workflow.id,
                "name": bounded_mcp_text(&workflow.name, 240),
                "versionId": version.id,
                "version": version.version,
                "status": "invalid",
                "validation": {
                    "valid": false,
                    "issues": validation_issue_views(&issues),
                }
            })),
            Ok(wf) => {
                let mut payload = assurance_projection(&wf, &readiness_options());
                payload.insert("workflowId".to_owned(), json!(workflow.id));
                payload.insert(
                    "name".to_owned(),
                    json!(bounded_mcp_text(&workflow.name, 240)),
                );
                payload.insert("versionId".to_owned(), json!(version.id));
                payload.insert("version".to_owned(), json!(version.version));
                ToolResult::ok(Value::Object(payload))
            }
        }
    }

    async fn tool_dlq_list(
        &self,
        args: &Map<String, Value>,
        decision: &mut ToolInvocationDecision,
    ) -> ToolResult {
        if let Err(err) = self.guard_tool(decision, "dlq.list", "dlq.read").await {
            return err;
        }
        let limit = int_arg(args, "limit");
        let cursor = str_arg(args, "cursor");
        if !valid_optional_mcp_cursor(cursor) {
            return ToolResult::expected("dead-letter list cursor exceeds 1024 characters");
        }
        let page = match parse_page_bounds(limit, cursor) {
            Ok(p) => p,
            Err(msg) => return ToolResult::expected(msg),
        };
        let mut rows = if self.principal.scoped() {
            let Ok(ids) = self.scope_list().await else {
                return ToolResult::Internal("scope lookup failed");
            };
            match db_mcp::list_agent_scoped_dead_letters(
                self.pool,
                self.org_id(),
                &ids,
                page.before,
                &page.before_id,
                page.limit + 1,
            )
            .await
            {
                Ok(r) => r,
                Err(_) => return ToolResult::Internal("dlq list failed"),
            }
        } else {
            let before_at = (!cursor.is_empty()).then_some(page.before);
            let before_id = (!cursor.is_empty()).then_some(page.before_id.as_str());
            match db_mcp::list_dead_letter_summaries_mcp(
                self.pool,
                self.org_id(),
                before_at,
                before_id,
                page.limit + 1,
            )
            .await
            {
                Ok(r) => r,
                Err(_) => return ToolResult::Internal("dlq list failed"),
            }
        };
        let has_more = rows.len() as i64 > page.limit;
        if has_more {
            rows.truncate(page.limit as usize);
        }
        let next_cursor = has_more
            .then(|| {
                rows.last()
                    .map(|r| format!("{}|{}", format_rfc3339_nano(r.created_at), r.id))
            })
            .flatten();
        let items: Vec<Value> = rows
            .into_iter()
            .map(|r| {
                json!({
                    "id": r.id,
                    "runId": r.run_id,
                    "nodeId": r.node_id,
                    "attempt": r.attempt,
                    "status": r.status,
                    "error": safe_error_projection(r.error_json.as_ref().map(|j| j.0.get())),
                })
            })
            .collect();
        let mut payload = Map::new();
        payload.insert("deadLetters".to_owned(), Value::Array(items));
        payload.insert("hasMore".to_owned(), json!(has_more));
        if let Some(nc) = next_cursor {
            payload.insert("nextCursor".to_owned(), json!(nc));
        }
        ToolResult::ok(Value::Object(payload))
    }

    async fn tool_dlq_redrive(
        &self,
        args: &Map<String, Value>,
        decision: &mut ToolInvocationDecision,
    ) -> ToolResult {
        if let Err(err) = self.guard_write(decision, "dlq.redrive").await {
            return err;
        }
        let dlq_id = str_arg(args, "deadLetterId");
        if !valid_mcp_identifier(dlq_id) {
            return ToolResult::expected(
                "deadLetterId is required and must be at most 256 characters",
            );
        }
        match self.dead_letter_visible(dlq_id).await {
            Ok(true) => {}
            Ok(false) => return ToolResult::expected("dead letter not found"),
            Err(()) => return ToolResult::Internal("scope lookup failed"),
        }
        match redrive_dead_letter_with_options(
            self.pool,
            self.state.master_keys.as_ref(),
            self.org_id(),
            dlq_id,
            RedriveOptions {
                actor: self.actor_id.clone(),
                ..Default::default()
            },
        )
        .await
        {
            Ok(()) => {
                self.write_audit("dlq.replayed", Some("dlq"), Some(dlq_id), None)
                    .await;
                let mut payload = Map::new();
                payload.insert("redriven".to_owned(), json!(true));
                payload.insert("deadLetterId".to_owned(), json!(dlq_id));
                if let Some(extra) = self.redrive_version_view(dlq_id).await {
                    payload.extend(extra);
                }
                ToolResult::ok(Value::Object(payload))
            }
            Err(RedriveError::LoopConfirmation(confirm)) => {
                let mut report = Map::new();
                report.insert(
                    "code".to_owned(),
                    json!("loop_replay_confirmation_required"),
                );
                report.insert("reason".to_owned(), json!(confirm.reason));
                report.insert(
                    "loopProgress".to_owned(),
                    serde_json::to_value(&confirm.progress).unwrap_or(Value::Null),
                );
                ToolResult::expected_report(
                    &format!("{}; a person must confirm it in Janusly", confirm.message()),
                    report,
                )
            }
            Err(RedriveError::NotFound) => ToolResult::expected("dead letter not found"),
            Err(RedriveError::Conflict(Some(msg))) => ToolResult::expected(msg),
            Err(RedriveError::Conflict(None)) => {
                ToolResult::expected("dead letter replay already claimed")
            }
            Err(RedriveError::Internal) => ToolResult::Internal("redrive failed"),
        }
    }

    async fn redrive_version_view(&self, dlq_id: &str) -> Option<Map<String, Value>> {
        let run_id = db_mcp::get_dead_letter_run_id(self.pool, self.org_id(), dlq_id)
            .await
            .ok()??;
        let run = db_mcp::get_mcp_run_record(self.pool, self.org_id(), &run_id)
            .await
            .ok()??;
        if run.workflow_version_id.is_empty() {
            return None;
        }
        let pinned = db_mcp::get_workflow_version_any_workflow(
            self.pool,
            self.org_id(),
            &run.workflow_version_id,
        )
        .await
        .ok()??;
        let latest = db_mcp::list_workflow_versions_mcp(
            self.pool,
            self.org_id(),
            &pinned.workflow_id,
            None,
            1,
        )
        .await
        .ok()?
        .into_iter()
        .next()?;
        let stale = latest.id != pinned.id;
        let mut view = Map::new();
        view.insert("runId".to_owned(), json!(run_id));
        view.insert("runVersion".to_owned(), json!(pinned.version));
        view.insert("latestVersion".to_owned(), json!(latest.version));
        view.insert("staleVersion".to_owned(), json!(stale));
        if stale {
            view.insert(
                "hint".to_owned(),
                json!(format!(
                    "the revived run keeps version {}; runs.start with workflowId {:?} runs version {}",
                    pinned.version, pinned.workflow_id, latest.version
                )),
            );
        }
        Some(view)
    }

    /* --------------------- Publish Gate & Draft Tools -------------------- */

    async fn load_draft(&self, draft_id: &str) -> Result<WorkflowDraftFullRow, ToolResult> {
        let not_found = || {
            ToolResult::gate_error(
                "not_found",
                "draft not found",
                "/draftId",
                "drafts.list shows your drafts.",
            )
        };
        if !valid_mcp_identifier(draft_id) {
            return Err(not_found());
        }
        let draft = match db_mcp::get_workflow_draft_full(self.pool, self.org_id(), draft_id).await
        {
            Ok(Some(d)) => d,
            Ok(None) => return Err(not_found()),
            Err(_) => return Err(ToolResult::Internal("draft lookup failed")),
        };
        match self.draft_visible(&draft).await {
            Ok(true) => Ok(draft),
            Ok(false) => Err(not_found()),
            Err(()) => Err(ToolResult::Internal("scope lookup failed")),
        }
    }

    async fn load_actionable_draft(
        &self,
        draft_id: &str,
    ) -> Result<WorkflowDraftFullRow, ToolResult> {
        let draft = self.load_draft(draft_id).await?;
        let exists = db_mcp::workflow_exists_in_org(self.pool, self.org_id(), &draft.workflow_id)
            .await
            .map_err(|_| ToolResult::Internal("workflow lookup failed"))?;
        let visible = if exists {
            self.workflow_visible(&draft.workflow_id)
                .await
                .map_err(|_| ToolResult::Internal("scope lookup failed"))?
        } else {
            draft.created_by == self.actor_id
        };
        if !visible {
            return Err(ToolResult::gate_error(
                "not_found",
                "draft not found",
                "/draftId",
                "drafts.list shows your drafts.",
            ));
        }
        Ok(draft)
    }

    async fn tool_drafts_save(
        &self,
        args: &Map<String, Value>,
        decision: &mut ToolInvocationDecision,
    ) -> ToolResult {
        if let Err(err) = self
            .guard_tool(decision, "drafts.save", "workflows.write")
            .await
        {
            return err;
        }
        let doc = args.get("workflow").cloned().unwrap_or(Value::Null);
        let raw = serde_json::to_vec(&doc).unwrap_or_default();
        if raw.is_empty() || raw.len() > MAX_MCP_WORKFLOW_DOCUMENT_BYTES {
            return ToolResult::gate_error(
                "invalid_argument",
                "workflow document is invalid or exceeds 128000 bytes",
                "/workflow",
                "Send one workflow document.",
            );
        }
        let Ok(mut wf) = parse_workflow(&raw) else {
            return ToolResult::expected_report(
                "workflow contract invalid",
                self.validation_report(&doc).await,
            );
        };

        let raw_wf_id = str_arg(args, "workflowId");
        let mut new_workflow = raw_wf_id.is_empty();
        let mut workflow_id = raw_wf_id.trim().to_owned();
        let mut base_version_id: Option<String> = None;

        if new_workflow {
            if self.principal.scoped() && self.principal.scope_tags.is_empty() {
                return ToolResult::gate_error(
                    "permission_denied",
                    "a client scoped to listed workflows cannot create one",
                    "/workflowId",
                    "Pass a workflowId in scope, or ask for a client scoped by tag.",
                );
            }
            workflow_id = format!("wf_{}", Uuid::new_v4());
        } else {
            if !valid_mcp_identifier(&workflow_id) {
                return ToolResult::gate_error(
                    "invalid_argument",
                    "workflowId must be at most 256 characters",
                    "/workflowId",
                    "",
                );
            }
            let Ok(exists) =
                db_mcp::workflow_exists_in_org(self.pool, self.org_id(), &workflow_id).await
            else {
                return ToolResult::Internal("workflow lookup failed");
            };
            let visible = if exists {
                match self.workflow_visible(&workflow_id).await {
                    Ok(v) => v,
                    Err(()) => return ToolResult::Internal("scope lookup failed"),
                }
            } else {
                match db_mcp::drafted_workflow_by(
                    self.pool,
                    self.org_id(),
                    &workflow_id,
                    &self.actor_id,
                )
                .await
                {
                    Ok(v) => {
                        new_workflow = v;
                        v
                    }
                    Err(_) => return ToolResult::Internal("draft lookup failed"),
                }
            };
            if !visible {
                return ToolResult::gate_error(
                    "not_found",
                    "workflow not found",
                    "/workflowId",
                    "workflows.list shows the workflows you can change; omit workflowId to propose a new one.",
                );
            }
            match db_mcp::list_workflow_versions_mcp(
                self.pool,
                self.org_id(),
                &workflow_id,
                None,
                1,
            )
            .await
            {
                Ok(rows) => {
                    if let Some(latest) = rows.into_iter().next() {
                        base_version_id = Some(latest.id);
                    }
                }
                Err(_) => return ToolResult::Internal("version lookup failed"),
            }
        }

        wf.id = workflow_id.clone();
        if wf.name.is_empty() {
            wf.name = workflow_id.clone();
        }
        let Ok(document_bytes) = canonical_workflow_document(&wf) else {
            return ToolResult::gate_error(
                "invalid_argument",
                "workflow document cannot be normalized",
                "/workflow",
                "",
            );
        };
        let raw_fixtures_bytes = match args.get("fixtures") {
            Some(v) => serde_json::to_vec(v).unwrap_or_default(),
            None => Vec::new(),
        };
        let (fixtures, problems) = parse_publish_fixtures(&raw_fixtures_bytes, &wf);
        if !problems.is_empty() {
            return ToolResult::gate_checks_error("fixtures are invalid", &problems);
        }
        let fixtures_bytes = serde_json::to_vec(&fixtures).unwrap_or_else(|_| b"[]".to_vec());
        let digest = workflow_draft_digest(
            base_version_id.as_deref().unwrap_or(""),
            &document_bytes,
            &fixtures_bytes,
        );
        let doc_val: Value = serde_json::from_slice(&document_bytes).unwrap_or(Value::Null);
        let fix_val: Value = serde_json::from_slice(&fixtures_bytes).unwrap_or_else(|_| json!([]));

        let draft_id_new = format!("draft_{}", Uuid::new_v4());
        let (draft, unchanged) = match db_mcp::insert_workflow_draft(
            self.pool,
            &draft_id_new,
            self.org_id(),
            &workflow_id,
            base_version_id.as_deref(),
            &doc_val,
            &fix_val,
            &digest,
            &self.actor_id,
        )
        .await
        {
            Ok(Some(row)) => (row, false),
            Ok(None) => {
                match db_mcp::get_workflow_draft_by_digest(
                    self.pool,
                    self.org_id(),
                    &workflow_id,
                    &self.actor_id,
                    &digest,
                )
                .await
                {
                    Ok(Some(row)) => (row, true),
                    _ => return ToolResult::Internal("draft conflict lookup failed"),
                }
            }
            Err(_) => return ToolResult::Internal("draft insert failed"),
        };

        if !unchanged {
            self.write_audit(
                "workflow.draft_saved",
                Some("workflow"),
                Some(&workflow_id),
                Some(json!({
                    "draftId": draft.id,
                    "fixtures": fixtures.len(),
                    "newWorkflow": new_workflow,
                })),
            )
            .await;
        }
        let validation = self.validation_report(&doc_val).await;
        ToolResult::ok(json!({
            "draftId": draft.id,
            "workflowId": workflow_id,
            "digest": digest,
            "unchanged": unchanged,
            "newWorkflow": new_workflow,
            "fixtures": fixtures.len(),
            "validation": Value::Object(validation),
            "next": "workflows.test to try a case, workflows.qualify to run the gate",
        }))
    }

    async fn tool_sessions_to_draft(
        &self,
        args: &Map<String, Value>,
        decision: &mut ToolInvocationDecision,
    ) -> ToolResult {
        if let Err(err) = self
            .guard_tool(decision, "sessions.to_draft", "workflows.write")
            .await
        {
            return err;
        }
        let session_id = str_arg(args, "sessionId");
        if !valid_mcp_identifier(session_id) || Uuid::parse_str(session_id).is_err() {
            return ToolResult::gate_error(
                "not_found",
                "agent session not found",
                "/sessionId",
                "Pass the session id of a session this client reported.",
            );
        }
        if self.principal.scoped() && self.principal.scope_tags.is_empty() {
            return ToolResult::gate_error(
                "permission_denied",
                "a client scoped to listed workflows cannot create one",
                "/sessionId",
                "Ask for a client scoped by tag.",
            );
        }
        let session = match db_as::get_agent_session(self.pool, self.org_id(), session_id).await {
            Ok(Some(row)) if row.agent_client_id == self.principal.client_id => row,
            Ok(_) => {
                return ToolResult::gate_error(
                    "not_found",
                    "agent session not found",
                    "/sessionId",
                    "Pass the session id of a session this client reported.",
                );
            }
            Err(_) => return ToolResult::Internal("session lookup failed"),
        };
        let Ok(event_rows) = db_as::list_agent_session_events(
            self.pool,
            self.org_id(),
            &session.id,
            MAX_STORED_PER_SESSION,
        )
        .await
        else {
            return ToolResult::Internal("session events lookup failed");
        };
        let events: Vec<EventRow> = event_rows
            .into_iter()
            .map(|ev| EventRow {
                seq: ev.seq.unwrap_or(0),
                event_type: ev.event_type,
                agent_id: ev.agent_id.unwrap_or_default(),
                parent_agent_id: ev.parent_agent_id.unwrap_or_default(),
                agent_type: ev.agent_type.unwrap_or_default(),
                tool: ev.tool.unwrap_or_default(),
                tool_kind: ev.tool_kind.unwrap_or_default(),
                mcp_server: ev.mcp_server.unwrap_or_default(),
                status: ev.status.unwrap_or_default(),
                duration_ms: ev.duration_ms,
                refs_json: ev.janusly_refs.map(|j| j.0.to_string()),
                at: ev.occurred_at,
            })
            .collect();
        let name = match session.project.as_deref() {
            Some(proj) => {
                let safe = safe_observed_name(proj, "");
                if safe.is_empty() {
                    "Observed session".to_owned()
                } else {
                    format!("Observed session in {safe}")
                }
            }
            None => "Observed session".to_owned(),
        };
        let existing = match db_as::get_workflow_draft_by_origin(
            self.pool,
            self.org_id(),
            &self.actor_id,
            &session.id,
        )
        .await
        {
            Ok(opt) => opt,
            Err(_) => return ToolResult::Internal("existing session draft lookup failed"),
        };
        let workflow_id = existing
            .as_ref()
            .map(|r| r.workflow_id.clone())
            .unwrap_or_else(|| format!("wf_{}", Uuid::new_v4()));
        let built = match build_session_draft(&workflow_id, &name, &events) {
            Ok(b) => b,
            Err(err @ (SessionDraftError::NotConvertible | SessionDraftError::TooManyAgents)) => {
                return ToolResult::gate_error(
                    "not_convertible",
                    &err.to_string(),
                    "/sessionId",
                    "Only sessions that called MCP tools convert; shell and file tools have no workflow equivalent.",
                );
            }
        };
        let conversion = convertibility(&events);
        if let Some(ex) = existing {
            return ToolResult::ok(json!({
                "draftId": ex.id,
                "workflowId": ex.workflow_id,
                "digest": ex.digest,
                "document": ex.document.0,
                "conversion": conversion,
                "agents": built.agents,
                "mcpServers": built.mcp_servers,
                "placeholders": built.placeholders,
                "next": "this session already has a draft; continue with drafts.get and drafts.save (same workflowId)",
            }));
        }
        let Ok(doc_bytes) = serde_json::to_vec(&built.document) else {
            return ToolResult::Internal("draft serialize failed");
        };
        let Ok(wf) = parse_workflow(&doc_bytes) else {
            return ToolResult::Internal("drafted workflow parse failed");
        };
        let Ok(canonical) = canonical_workflow_document(&wf) else {
            return ToolResult::Internal("draft canonicalize failed");
        };
        let digest = workflow_draft_digest("", &canonical, b"[]");
        let canonical_val: Value = serde_json::from_slice(&canonical).unwrap_or(Value::Null);
        let origin = json!({ "kind": "observed_session", "sessionId": session.id });
        let draft_id_new = format!("draft_{}", Uuid::new_v4());
        let empty_fixtures = json!([]);
        match db_as::insert_session_workflow_draft(
            self.pool,
            NewSessionWorkflowDraft {
                id: &draft_id_new,
                org_id: self.org_id(),
                workflow_id: &wf.id,
                document: &canonical_val,
                fixtures: &empty_fixtures,
                digest: &digest,
                created_by: &self.actor_id,
                origin: &origin,
            },
        )
        .await
        {
            Ok(Some(inserted)) => {
                self.write_audit(
                    "agent_session.converted",
                    Some("agent_session"),
                    Some(session_id),
                    Some(json!({ "draftId": inserted.id, "workflowId": inserted.workflow_id })),
                )
                .await;
                ToolResult::ok(json!({
                    "draftId": inserted.id,
                    "workflowId": inserted.workflow_id,
                    "digest": inserted.digest,
                    "document": inserted.document.0,
                    "conversion": conversion,
                    "agents": built.agents,
                    "mcpServers": built.mcp_servers,
                    "placeholders": built.placeholders,
                    "next": "replace every observed_placeholder with drafts.save (same workflowId), add fixtures, then workflows.qualify",
                }))
            }
            Ok(None) => {
                let Ok(Some(ex)) = db_as::get_workflow_draft_by_origin(
                    self.pool,
                    self.org_id(),
                    &self.actor_id,
                    &session.id,
                )
                .await
                else {
                    return ToolResult::Internal("session draft conflict lookup failed");
                };
                let Ok(existing_built) = build_session_draft(&ex.workflow_id, &name, &events)
                else {
                    return ToolResult::Internal("existing session draft rebuild failed");
                };
                ToolResult::ok(json!({
                    "draftId": ex.id,
                    "workflowId": ex.workflow_id,
                    "digest": ex.digest,
                    "document": ex.document.0,
                    "conversion": conversion,
                    "agents": existing_built.agents,
                    "mcpServers": existing_built.mcp_servers,
                    "placeholders": existing_built.placeholders,
                    "next": "this session already has a draft; continue with drafts.get and drafts.save (same workflowId)",
                }))
            }
            Err(_) => ToolResult::Internal("session draft insert failed"),
        }
    }

    async fn tool_drafts_get(
        &self,
        args: &Map<String, Value>,
        decision: &mut ToolInvocationDecision,
    ) -> ToolResult {
        if let Err(err) = self
            .guard_tool(decision, "drafts.get", "workflows.read")
            .await
        {
            return err;
        }
        let draft_id = str_arg(args, "draftId");
        let draft = match self.load_draft(draft_id).await {
            Ok(d) => d,
            Err(err) => return err,
        };
        let doc: Value = serde_json::from_str(draft.document.0.get()).unwrap_or(Value::Null);
        let fixtures: Value =
            serde_json::from_str(draft.fixtures.0.get()).unwrap_or_else(|_| json!([]));
        ToolResult::ok(json!({
            "draftId": draft.id,
            "workflowId": draft.workflow_id,
            "digest": draft.digest,
            "baseVersionId": draft.base_version_id.unwrap_or_default(),
            "createdBy": draft.created_by,
            "createdAt": format_rfc3339_nano(draft.created_at),
            "document": scrub_secret_shapes_value(&doc),
            "fixtures": scrub_secret_shapes_value(&fixtures),
        }))
    }

    async fn tool_drafts_list(
        &self,
        args: &Map<String, Value>,
        decision: &mut ToolInvocationDecision,
    ) -> ToolResult {
        if let Err(err) = self
            .guard_tool(decision, "drafts.list", "workflows.read")
            .await
        {
            return err;
        }
        let limit = int_arg(args, "limit");
        let cursor = str_arg(args, "cursor");
        let workflow_id = str_arg(args, "workflowId");
        if !valid_optional_mcp_cursor(cursor) || !valid_optional_mcp_identifier(workflow_id) {
            return ToolResult::expected(
                "drafts list cursor or workflowId exceeds its bounded length",
            );
        }
        let page = match parse_page_bounds(limit, cursor) {
            Ok(p) => p,
            Err(msg) => return ToolResult::expected(msg),
        };
        let scope_ids = if self.principal.scoped() {
            match self.scope_list().await {
                Ok(ids) => Some(ids),
                Err(()) => return ToolResult::Internal("scope lookup failed"),
            }
        } else {
            None
        };
        let mut rows = match db_mcp::list_workflow_drafts(
            self.pool,
            self.org_id(),
            (!workflow_id.is_empty()).then_some(workflow_id),
            scope_ids.as_deref(),
            &self.actor_id,
            page.before,
            &page.before_id,
            page.limit + 1,
        )
        .await
        {
            Ok(r) => r,
            Err(_) => return ToolResult::Internal("drafts list failed"),
        };
        let has_more = rows.len() as i64 > page.limit;
        if has_more {
            rows.truncate(page.limit as usize);
        }
        let next_cursor = has_more
            .then(|| {
                rows.last()
                    .map(|r| format!("{}|{}", format_rfc3339_nano(r.created_at), r.id))
            })
            .flatten();
        let items: Vec<Value> = rows
            .into_iter()
            .map(|r| {
                json!({
                    "draftId": r.id,
                    "workflowId": r.workflow_id,
                    "digest": r.digest,
                    "baseVersionId": r.base_version_id.unwrap_or_default(),
                    "createdBy": r.created_by,
                    "createdAt": format_rfc3339_nano(r.created_at),
                })
            })
            .collect();
        let mut payload = Map::new();
        payload.insert("drafts".to_owned(), Value::Array(items));
        payload.insert("hasMore".to_owned(), json!(has_more));
        if let Some(nc) = next_cursor {
            payload.insert("nextCursor".to_owned(), json!(nc));
        }
        ToolResult::ok(Value::Object(payload))
    }

    async fn start_fixture_runs(
        &self,
        wf: &Workflow,
        fixtures: &[PublishFixture],
    ) -> Result<Vec<PublishFixtureRun>, ()> {
        let mut runs = Vec::with_capacity(fixtures.len());
        for fixture in fixtures {
            let mut pins = HashMap::new();
            if let Some(stubs) = &fixture.stubs {
                for (node_id, output) in stubs {
                    pins.insert(
                        node_id.clone(),
                        json!({ "kind": "mocked", "output": output }),
                    );
                }
            }
            let input_val = fixture.input.clone().map(Value::Object);
            match admit_and_start_run(
                self.state,
                self.pool,
                StartAdmissionRequest {
                    org_id: self.org_id().to_owned(),
                    created_by: self.actor_id.clone(),
                    service_principal: self.actor_id.clone(),
                    workflow: Box::new(wf.clone()),
                    requested_version_id: String::new(),
                    by_workflow_id: false,
                    pin_version: false,
                    version_requested: false,
                    input: input_val,
                    idempotency_key: String::new(),
                    rerun: None,
                    draft_test: Some(DraftTestSpec {
                        pins,
                        step_node_id: String::new(),
                    }),
                    source_trigger_event_id: String::new(),
                },
            )
            .await
            {
                Ok(started) => runs.push(PublishFixtureRun {
                    fixture: fixture.name.clone(),
                    run_id: started.run_id,
                    status: "running".to_owned(),
                    detail: String::new(),
                }),
                Err(StartFailure::Rejection { code, message, .. }) => {
                    runs.push(PublishFixtureRun {
                        fixture: fixture.name.clone(),
                        run_id: String::new(),
                        status: "failed".to_owned(),
                        detail: format!("{code}: {message}"),
                    })
                }
                Err(_) => {
                    for run in &runs {
                        if !run.run_id.is_empty() {
                            let _ = cancel_run_with_result(
                                self.pool,
                                &run.run_id,
                                "",
                                Some(&json!("fixture run abandoned")),
                            )
                            .await;
                        }
                    }
                    return Err(());
                }
            }
        }
        Ok(runs)
    }

    async fn tool_workflows_test(
        &self,
        args: &Map<String, Value>,
        decision: &mut ToolInvocationDecision,
    ) -> ToolResult {
        if let Err(err) = self
            .guard_tool(decision, "workflows.test", "runs.start")
            .await
        {
            return err;
        }
        let draft_id = str_arg(args, "draftId");
        let draft = match self.load_actionable_draft(draft_id).await {
            Ok(d) => d,
            Err(err) => return err,
        };
        let Ok(recent) =
            db_mcp::count_recent_agent_draft_runs(self.pool, self.org_id(), &self.actor_id).await
        else {
            return ToolResult::Internal("draft run quota check failed");
        };
        if recent >= MAX_DRAFT_RUNS_PER_HOUR {
            return ToolResult::gate_error(
                "rate_limited",
                "at most 120 draft and fixture runs per hour",
                "",
                "Stub more steps and test fewer cases at a time.",
            );
        }
        let Ok(wf) = parse_workflow(draft.document.0.get().as_bytes()) else {
            return ToolResult::Internal("stored draft unreadable");
        };
        let input_map = args.get("input").and_then(Value::as_object).cloned();
        let stubs_map = args.get("stubs").and_then(Value::as_object).cloned();
        let fixture = PublishFixture {
            name: "test".to_owned(),
            input: input_map,
            stubs: stubs_map.clone(),
            expect: PublishFixtureExpectation {
                status: "succeeded".to_owned(),
                output: None,
            },
        };
        let raw_fixture = serde_json::to_vec(&[&fixture]).unwrap_or_default();
        let (_, mut problems) = parse_publish_fixtures(&raw_fixture, &wf);
        problems.extend(catalog_read_checks(&wf));
        for node_id in stub_required(&wf) {
            let stubbed = stubs_map.as_ref().is_some_and(|s| s.contains_key(&node_id));
            if !stubbed {
                problems.push(PublishCheck::failed(
                    "stub_required",
                    format!("/stubs/{node_id}"),
                    "this step reaches outside Janusly, or reads a secret or the organization catalog, so it does not run before a person approves the workflow",
                    "Pass a stand-in output for it in stubs.",
                ));
            }
        }
        if !problems.is_empty() {
            return ToolResult::gate_checks_error("the test cannot run as asked", &problems);
        }
        let Ok(runs) = self.start_fixture_runs(&wf, &[fixture]).await else {
            return ToolResult::Internal("start fixture run failed");
        };
        if runs[0].run_id.is_empty() {
            return ToolResult::gate_error(
                "validation_failed",
                &runs[0].detail,
                "/draftId",
                "Fix the draft and save it again.",
            );
        }
        ToolResult::ok(json!({
            "runId": runs[0].run_id,
            "writesSuppressed": true,
            "next": "runs.status until it ends, then runs.output",
        }))
    }

    async fn tool_workflows_qualify(
        &self,
        args: &Map<String, Value>,
        decision: &mut ToolInvocationDecision,
    ) -> ToolResult {
        if let Err(err) = self
            .guard_tool(decision, "workflows.qualify", "runs.start")
            .await
        {
            return err;
        }
        let draft_id = str_arg(args, "draftId");
        let draft = match self.load_actionable_draft(draft_id).await {
            Ok(d) => d,
            Err(err) => return err,
        };
        let Ok(recent_q) =
            db_mcp::count_recent_draft_qualifications(self.pool, self.org_id(), &self.actor_id)
                .await
        else {
            return ToolResult::Internal("qualification quota check failed");
        };
        if recent_q >= MAX_QUALIFICATIONS_PER_HOUR {
            return ToolResult::gate_error(
                "rate_limited",
                "at most 30 qualifications per hour",
                "",
                "Fix every reported check before qualifying again.",
            );
        }
        let Ok(wf) = parse_workflow(draft.document.0.get().as_bytes()) else {
            return ToolResult::Internal("stored draft unreadable");
        };
        let Ok(doc_val) = serde_json::from_str::<Value>(draft.document.0.get()) else {
            return ToolResult::Internal("stored draft unreadable");
        };
        let Ok(fixtures) = serde_json::from_str::<Vec<PublishFixture>>(draft.fixtures.0.get())
        else {
            return ToolResult::Internal("stored fixtures unreadable");
        };
        let Ok(catalog) = self.tenant_catalog().await else {
            return ToolResult::Internal("catalog lookup failed");
        };
        let checks =
            static_publish_checks(&wf, &doc_val, &fixtures, &catalog, &readiness_options());
        let all_passed = checks.iter().all(PublishCheck::is_passed);
        let (status, runs, completed_at) = if all_passed {
            let Ok(recent_r) =
                db_mcp::count_recent_agent_draft_runs(self.pool, self.org_id(), &self.actor_id)
                    .await
            else {
                return ToolResult::Internal("draft run quota check failed");
            };
            if recent_r as usize + fixtures.len() > MAX_DRAFT_RUNS_PER_HOUR as usize {
                return ToolResult::gate_error(
                    "rate_limited",
                    "at most 120 draft and fixture runs per hour",
                    "",
                    "Qualify again later or with fewer fixtures.",
                );
            }
            let Ok(started_runs) = self.start_fixture_runs(&wf, &fixtures).await else {
                return ToolResult::Internal("start fixture runs failed");
            };
            ("running", started_runs, None)
        } else {
            ("failed", Vec::new(), Some(Utc::now()))
        };

        let checks_val = serde_json::to_value(&checks).unwrap_or_else(|_| json!([]));
        let runs_val = serde_json::to_value(&runs).unwrap_or_else(|_| json!([]));
        let receipt_id = format!("qual_{}", Uuid::new_v4());
        let Ok(receipt) = db_mcp::insert_draft_qualification(
            self.pool,
            &receipt_id,
            self.org_id(),
            &draft.id,
            &draft.digest,
            status,
            &checks_val,
            &runs_val,
            &self.actor_id,
            completed_at,
        )
        .await
        else {
            return ToolResult::Internal("qualification insert failed");
        };
        let Ok(settled) = settle_qualification_if_running(self.pool, receipt, &fixtures).await
        else {
            return ToolResult::Internal("qualification settle failed");
        };
        self.write_audit(
            "workflow.qualified",
            Some("workflow"),
            Some(&draft.workflow_id),
            Some(json!({
                "draftId": draft.id,
                "qualificationId": settled.id,
                "status": settled.status,
            })),
        )
        .await;
        ToolResult::ok(qualification_view(&settled))
    }

    async fn load_receipt(
        &self,
        qualification_id: &str,
    ) -> Result<(DraftQualificationRow, WorkflowDraftFullRow), ToolResult> {
        let not_found = || {
            ToolResult::gate_error(
                "not_found",
                "qualification not found",
                "/qualificationId",
                "workflows.qualify returns one.",
            )
        };
        if !valid_mcp_identifier(qualification_id) {
            return Err(not_found());
        }
        let receipt = match db_pr::get_draft_qualification(
            self.pool,
            self.org_id(),
            qualification_id,
        )
        .await
        {
            Ok(Some(r)) => r,
            Ok(None) => return Err(not_found()),
            Err(_) => return Err(ToolResult::Internal("qualification lookup failed")),
        };
        let draft = match self.load_draft(&receipt.draft_id).await {
            Ok(d) => d,
            Err(ToolResult::Internal(m)) => return Err(ToolResult::Internal(m)),
            Err(_) => return Err(not_found()),
        };
        Ok((receipt, draft))
    }

    async fn tool_qualifications_get(
        &self,
        args: &Map<String, Value>,
        decision: &mut ToolInvocationDecision,
    ) -> ToolResult {
        if let Err(err) = self
            .guard_tool(decision, "qualifications.get", "workflows.read")
            .await
        {
            return err;
        }
        let qual_id = str_arg(args, "qualificationId");
        let (receipt, draft) = match self.load_receipt(qual_id).await {
            Ok(v) => v,
            Err(err) => return err,
        };
        let Ok(fixtures) = serde_json::from_str::<Vec<PublishFixture>>(draft.fixtures.0.get())
        else {
            return ToolResult::Internal("stored fixtures unreadable");
        };
        let Ok(settled) = settle_qualification_if_running(self.pool, receipt, &fixtures).await
        else {
            return ToolResult::Internal("qualification settle failed");
        };
        ToolResult::ok(qualification_view(&settled))
    }

    async fn tool_workflows_publish(
        &self,
        args: &Map<String, Value>,
        decision: &mut ToolInvocationDecision,
    ) -> ToolResult {
        if let Err(err) = self.guard_write(decision, "workflows.publish").await {
            return err;
        }
        let draft_id = str_arg(args, "draftId");
        let qual_id = str_arg(args, "qualificationId");
        let (receipt, draft) = match self.load_receipt(qual_id).await {
            Ok(v) => v,
            Err(err) => return err,
        };
        if let Err(err) = self.load_actionable_draft(&draft.id).await {
            return err;
        }
        if draft.id != draft_id {
            return ToolResult::gate_error(
                "invalid_argument",
                "the qualification belongs to another draft",
                "/qualificationId",
                "Pass the qualification workflows.qualify returned for this draft.",
            );
        }
        let Ok(wf) = parse_workflow(draft.document.0.get().as_bytes()) else {
            return ToolResult::Internal("stored draft unreadable");
        };
        let Ok(fixtures) = serde_json::from_str::<Vec<PublishFixture>>(draft.fixtures.0.get())
        else {
            return ToolResult::Internal("stored fixtures unreadable");
        };
        let Ok(settled) = settle_qualification_if_running(self.pool, receipt, &fixtures).await
        else {
            return ToolResult::Internal("qualification settle failed");
        };
        let usable = settled.draft_id == draft.id
            && settled.digest == draft.digest
            && settled.status == "passed"
            && Utc::now() <= settled.created_at + ChronoDuration::hours(RECEIPT_LIFETIME_HOURS);
        if !usable {
            return ToolResult::gate_error(
                "qualification_failed",
                &format!(
                    "the qualification is {}, stale or for another digest",
                    settled.status
                ),
                "/qualificationId",
                "Run workflows.qualify on this draft and publish when it passes.",
            );
        }

        // Compute publish approval reasons.
        let mut reasons = Vec::new();
        let mut shrink = janusly_core::workflow::PublishShrink::default();
        match db_mcp::list_workflow_versions_mcp(
            self.pool,
            self.org_id(),
            &draft.workflow_id,
            None,
            1,
        )
        .await
        {
            Ok(rows) if rows.is_empty() => reasons.push("first_publish".to_owned()),
            Ok(rows) => {
                let Ok(live_wf) = parse_workflow(rows[0].dag_json.0.get().as_bytes()) else {
                    return ToolResult::Internal("live workflow unreadable");
                };
                shrink = compute_shrinks(&live_wf, &wf);
                if !shrink.triggers_changed.is_empty() {
                    reasons.push("triggers_changed".to_owned());
                }
                if !shrink.steps_removed.is_empty() {
                    reasons.push("steps_removed".to_owned());
                }
                if !shrink.outputs_removed.is_empty() {
                    reasons.push("outputs_removed".to_owned());
                }
            }
            Err(_) => return ToolResult::Internal("live version lookup failed"),
        }
        if !effect_nodes(&wf).is_empty() {
            reasons.push("writes".to_owned());
        }
        if !reaches_out(&wf).is_empty() {
            reasons.push("outbound".to_owned());
        }
        match db_mcp::workflow_has_callers(self.pool, self.org_id(), &draft.workflow_id).await {
            Ok(true) => reasons.push("callers".to_owned()),
            Ok(false) => {}
            Err(_) => return ToolResult::Internal("callers lookup failed"),
        }

        if reasons.is_empty() {
            let Ok(canonical) = canonical_workflow_document(&wf) else {
                return ToolResult::Internal("draft canonicalize failed");
            };
            let Ok(dag_json_str) = String::from_utf8(canonical) else {
                return ToolResult::Internal("draft utf8 failed");
            };
            let Ok(schedules) = extract_schedule_sync_entries(&wf) else {
                return ToolResult::Internal("schedule extract failed");
            };
            let base = draft.base_version_id.as_deref().unwrap_or("");
            let params = SaveWorkflowVersionParams {
                org_id: self.org_id(),
                user_id: &self.actor_id,
                workflow_id: &wf.id,
                workflow_name: &wf.name,
                canonical_dag_json: &dag_json_str,
                upstream_health_sources: None,
                upstream_health_sources_provided: false,
                expected_base_version_id: Some(base),
                source: "mcp",
                schedules: &schedules,
            };
            let saved = match db_wl::save_workflow_version(self.pool, &params, || {
                Uuid::new_v4().to_string()
            })
            .await
            {
                Ok(s) => s,
                Err(SaveWorkflowVersionError::BaseMoved) => {
                    return ToolResult::gate_error(
                        "conflict",
                        "the workflow changed since this draft",
                        "/draftId",
                        "Read the current version with workflows.get, draft again from it, and qualify the new draft.",
                    );
                }
                Err(SaveWorkflowVersionError::RolloutActive) => {
                    return ToolResult::gate_error(
                        "conflict",
                        "an active rollout blocks a new version",
                        "",
                        "Finish the rollout, then publish.",
                    );
                }
                Err(SaveWorkflowVersionError::Conflict) => {
                    return ToolResult::gate_error(
                        "conflict",
                        "a concurrent save changed the workflow",
                        "",
                        "Retry workflows.publish.",
                    );
                }
                Err(SaveWorkflowVersionError::NotFound | SaveWorkflowVersionError::IdTaken) => {
                    return ToolResult::gate_error(
                        "not_found",
                        "workflow not found",
                        "/draftId",
                        "",
                    );
                }
                Err(_) => return ToolResult::Internal("publish save failed"),
            };
            self.write_audit(
                "workflow.published",
                Some("workflow"),
                Some(&draft.workflow_id),
                Some(json!({
                    "draftId": draft.id,
                    "qualificationId": settled.id,
                    "version": saved.version,
                    "approval": "not_required",
                })),
            )
            .await;
            return ToolResult::ok(json!({
                "status": "published",
                "workflowId": draft.workflow_id,
                "versionId": saved.version_id,
                "version": saved.version,
            }));
        }

        // Open a human-approval publish request under the same advisory xact lock.
        let Ok(mut tx) = self.pool.begin().await else {
            return ToolResult::Internal("tx begin failed");
        };
        let Ok(locked) = db_mcp::try_advisory_xact_lock_publish_workflow(
            &mut tx,
            self.org_id(),
            &draft.workflow_id,
        )
        .await
        else {
            return ToolResult::Internal("publish lock failed");
        };
        if !locked {
            return ToolResult::gate_error(
                "conflict",
                "a person is deciding a publish request for this workflow",
                "",
                "Retry workflows.publish in a moment.",
            );
        }
        if db_mcp::supersede_publish_requests_tx(&mut tx, self.org_id(), &draft.workflow_id)
            .await
            .is_err()
        {
            return ToolResult::Internal("supersede publish requests failed");
        }
        let pub_id = format!("pub_{}", Uuid::new_v4());
        let scope_tag = self.principal.scope_tags.first().map(String::as_str);
        let expires_at = Utc::now() + ChronoDuration::hours(REQUEST_LIFETIME_HOURS);
        let Ok(req_row) = db_mcp::insert_publish_request_tx(
            &mut tx,
            &pub_id,
            self.org_id(),
            &draft.workflow_id,
            &draft.id,
            &settled.id,
            &reasons,
            &self.actor_id,
            &self.principal.created_by,
            &draft.created_by,
            scope_tag,
            expires_at,
        )
        .await
        else {
            return ToolResult::Internal("insert publish request failed");
        };
        if tx.commit().await.is_err() {
            return ToolResult::Internal("commit publish request failed");
        }
        {
            let pool_c = self.pool.clone();
            let keys_c = self.state.master_keys.clone();
            let org_c = self.org_id().to_owned();
            let mut alert_payload = Map::new();
            alert_payload.insert(
                "dedupeKey".to_owned(),
                json!(format!("publish_request:{}", req_row.id)),
            );
            alert_payload.insert("publishRequestId".to_owned(), json!(req_row.id));
            alert_payload.insert("workflowId".to_owned(), json!(draft.workflow_id));
            alert_payload.insert("reasons".to_owned(), json!(reasons));
            alert_payload.insert(
                "expiresAt".to_owned(),
                json!(format_rfc3339_secs(req_row.expires_at)),
            );
            tokio::spawn(async move {
                crate::alerts::dispatch_alert(
                    &pool_c,
                    keys_c.as_ref(),
                    &org_c,
                    "publish_request.created",
                    alert_payload,
                )
                .await;
            });
        }
        self.write_audit(
            "publish_request.created",
            Some("workflow"),
            Some(&draft.workflow_id),
            Some(json!({
                "publishRequestId": req_row.id,
                "draftId": draft.id,
                "reasons": reasons,
            })),
        )
        .await;
        let mut view = Map::new();
        view.insert("status".to_owned(), json!("approval_required"));
        view.insert("workflowId".to_owned(), json!(draft.workflow_id));
        view.insert("publishRequestId".to_owned(), json!(req_row.id));
        view.insert("reasons".to_owned(), json!(reasons));
        view.insert("message".to_owned(), json!(publish_wait_message(&reasons)));
        view.insert(
            "expiresAt".to_owned(),
            json!(format_rfc3339_secs(req_row.expires_at)),
        );
        view.insert(
            "next".to_owned(),
            json!("a person with workflows.write approves it in Janusly; poll publish.status"),
        );
        let shrink_empty = shrink.triggers_changed.is_empty()
            && shrink.steps_removed.is_empty()
            && shrink.outputs_removed.is_empty();
        if !shrink_empty {
            let mut ch = Map::new();
            if !shrink.triggers_changed.is_empty() {
                ch.insert("triggersChanged".to_owned(), json!(shrink.triggers_changed));
            }
            if !shrink.steps_removed.is_empty() {
                ch.insert("stepsRemoved".to_owned(), json!(shrink.steps_removed));
            }
            if !shrink.outputs_removed.is_empty() {
                ch.insert("outputsRemoved".to_owned(), json!(shrink.outputs_removed));
            }
            view.insert("changes".to_owned(), Value::Object(ch));
        }
        ToolResult::ok(Value::Object(view))
    }

    async fn tool_publish_status(
        &self,
        args: &Map<String, Value>,
        decision: &mut ToolInvocationDecision,
    ) -> ToolResult {
        if let Err(err) = self
            .guard_tool(decision, "publish.status", "workflows.read")
            .await
        {
            return err;
        }
        let not_found = || {
            ToolResult::gate_error(
                "not_found",
                "publish request not found",
                "/publishRequestId",
                "workflows.publish returns one.",
            )
        };
        let req_id = str_arg(args, "publishRequestId");
        if !valid_mcp_identifier(req_id) {
            return not_found();
        }
        let req_row =
            match db_mcp::get_publish_request_by_id(self.pool, self.org_id(), req_id).await {
                Ok(Some(r)) => r,
                Ok(None) => return not_found(),
                Err(_) => return ToolResult::Internal("publish request lookup failed"),
            };
        if req_row.requested_by != self.actor_id {
            match self.workflow_visible(&req_row.workflow_id).await {
                Ok(true) => {}
                Ok(false) => return not_found(),
                Err(()) => return ToolResult::Internal("scope lookup failed"),
            }
        }
        let status = if req_row.status == "pending" && Utc::now() >= req_row.expires_at {
            "expired"
        } else {
            req_row.status.as_str()
        };
        let mut view = Map::new();
        view.insert("publishRequestId".to_owned(), json!(req_row.id));
        view.insert("workflowId".to_owned(), json!(req_row.workflow_id));
        view.insert("draftId".to_owned(), json!(req_row.draft_id));
        view.insert("status".to_owned(), json!(status));
        view.insert("reasons".to_owned(), json!(req_row.reasons));
        view.insert(
            "expiresAt".to_owned(),
            json!(format_rfc3339_secs(req_row.expires_at)),
        );
        if let Some(vid) = req_row.published_version_id {
            view.insert("versionId".to_owned(), json!(vid));
        }
        if let Some(at) = req_row.decided_at {
            view.insert("decidedAt".to_owned(), json!(format_rfc3339_secs(at)));
        }
        if let Some(reason) = req_row.decision_reason {
            view.insert("reason".to_owned(), json!(reason));
        }
        ToolResult::ok(Value::Object(view))
    }

    async fn tool_credentials_request(
        &self,
        args: &Map<String, Value>,
        decision: &mut ToolInvocationDecision,
    ) -> ToolResult {
        if let Err(err) = self
            .guard_tool(decision, "credentials.request", "workflows.write")
            .await
        {
            return err;
        }
        let name = str_arg(args, "name").trim();
        let kind = str_arg(args, "kind").trim();
        if !is_valid_credential_name(name) {
            return ToolResult::gate_error(
                "invalid_argument",
                "name must start with a letter and use letters, digits, . _ or -",
                "/name",
                "",
            );
        }
        let web_base = std::env::var("JANUSLY_WEB_BASE_URL").unwrap_or_default();
        let setup_url = format!("{}/#/credentials", web_base.trim_end_matches('/'));
        ToolResult::ok(json!({
            "name": name,
            "kind": kind,
            "setupUrl": setup_url,
            "message": "A person creates this credential in Janusly; you never receive its value. Reference it by name, then qualify again.",
        }))
    }

    /* --------------------- Operator & Recovery Tools --------------------- */

    async fn tool_operations_brief(&self, decision: &mut ToolInvocationDecision) -> ToolResult {
        if let Err(err) = self
            .guard_tool_any(
                decision,
                "operations.brief",
                &["recovery.read", "runs.read", "dlq.read"],
            )
            .await
        {
            return err;
        }
        if self.principal.scoped() {
            return ToolResult::expected(
                "operations.brief covers the whole organization; a scoped agent client reads runs.list and dlq.list instead",
            );
        }
        let brief = build_operations_brief(
            self.pool,
            self.org_id(),
            &self.principal.permissions,
            false,
            ActionSurface::Mcp,
        )
        .await;
        ToolResult::ok(serde_json::to_value(brief).unwrap_or(Value::Null))
    }

    async fn tool_workflows_propose(
        &self,
        args: &Map<String, Value>,
        decision: &mut ToolInvocationDecision,
    ) -> ToolResult {
        if let Err(err) = self
            .guard_tool(decision, "workflows.propose", "ai.write")
            .await
        {
            return err;
        }
        if serde_json::to_vec(args)
            .map(|b| b.len())
            .unwrap_or(usize::MAX)
            > MAX_MCP_REQUEST_BYTES
        {
            return ToolResult::expected(
                "workflow proposal request is invalid or exceeds 256000 bytes",
            );
        }
        let prompt = str_arg(args, "prompt").to_owned();
        let brief: IntentBrief = args
            .get("brief")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let structured_effects_provided = args
            .get("brief")
            .and_then(Value::as_object)
            .is_some_and(|b| b.contains_key("externalEffects"));
        let compiled = match compile_brief(&CompileBriefRequest {
            prompt: prompt.clone(),
            brief,
            structured_effects_provided,
        }) {
            Ok(c) => c,
            Err(msg) => return ToolResult::expected(msg),
        };
        if compiled.brief.objective.is_empty() {
            return ToolResult::expected("a business objective is required");
        }
        let catalog = build_authoring_catalog(self.pool, self.org_id()).await;
        let mut document = args.get("workflow").filter(|v| !v.is_null()).cloned();
        let mut mode = "caller_draft";
        let mut bindings;
        let mut workflow: Option<Workflow> = None;
        let mut parse_issues: Vec<DomainIssue> = Vec::new();

        if document.is_none() && !compiled.complete {
            mode = "clarification_required";
            bindings = BindingReport {
                catalog_version: catalog.version.clone(),
                resolved: Vec::new(),
                missing: Vec::new(),
                complete: false,
            };
        } else {
            if document.is_none() {
                let gen_prompt = proposal_generation_prompt(&compiled, &prompt);
                document = Some(deterministic_workflow(
                    &gen_prompt,
                    Utc::now(),
                    Some(&catalog),
                    Some(&compiled.brief),
                ));
                mode = "deterministic_fallback";
            }
            let doc_ref = document.as_ref().unwrap();
            if serde_json::to_vec(doc_ref)
                .map(|b| b.len())
                .unwrap_or(usize::MAX)
                > MAX_MCP_WORKFLOW_DOCUMENT_BYTES
            {
                return ToolResult::expected("workflow draft is invalid or exceeds 128000 bytes");
            }
            let (b, wf_opt, issues) = bind_workflow_json(&catalog, doc_ref);
            bindings = b;
            parse_issues = issues;
            if let Some(wf) = wf_opt {
                bindings = bind_proposal(&catalog, &compiled.brief, Some(&wf));
                workflow = Some(wf);
            }
        }
        let req_catalog_version = str_arg(args, "catalogVersion");
        if !req_catalog_version.is_empty() && req_catalog_version != catalog.version {
            bindings.missing.push(Binding {
                kind: "catalog_version".to_owned(),
                node_id: String::new(),
                field: "catalogVersion".to_owned(),
                requested: req_catalog_version.to_owned(),
                resolved_id: catalog.version.clone(),
                alternatives: Vec::new(),
                reason: "capability_catalog_changed".to_owned(),
            });
            bindings.complete = false;
        }

        let mut view = mcp_workflow_proposal_view(
            &compiled,
            &catalog,
            &bindings,
            workflow.as_ref(),
            &parse_issues,
            mode,
            &readiness_options(),
        );
        let include_doc = args
            .get("includeDocument")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if include_doc
            && workflow.is_some()
            && let Some(doc_val) = document.as_ref()
        {
            view.insert("document".to_owned(), scrub_secret_shapes_value(doc_val));
        }
        ToolResult::ok(Value::Object(view))
    }

    async fn tool_recovery_inspect(
        &self,
        args: &Map<String, Value>,
        decision: &mut ToolInvocationDecision,
    ) -> ToolResult {
        if let Err(err) = self
            .guard_tool(decision, "recovery.cases.inspect", "recovery.read")
            .await
        {
            return err;
        }
        let case_id = str_arg(args, "caseId");
        if !valid_mcp_identifier(case_id) {
            return ToolResult::expected("caseId is required and must be at most 256 characters");
        }
        match self.recovery_case_visible(case_id).await {
            Ok(true) => {}
            Ok(false) => return ToolResult::expected("recovery case not found"),
            Err(()) => return ToolResult::Internal("scope lookup failed"),
        }
        let case_row = match db_or::get_recovery_case(self.pool, self.org_id(), case_id).await {
            Ok(Some(c)) => c,
            Ok(None) => return ToolResult::expected("recovery case not found"),
            Err(_) => return ToolResult::expected("recovery operation failed"),
        };
        let contract = match db_runs::get_run(self.pool, &case_row.run_id, self.org_id()).await {
            Ok(Some(run)) => run
                .input_json
                .as_ref()
                .and_then(|j| serde_json::from_str::<Value>(j.0.get()).ok())
                .and_then(|v| v.get("__workflowSnapshot").cloned())
                .and_then(|snap| serde_json::to_vec(&snap).ok())
                .and_then(|raw| parse_workflow(&raw).ok())
                .and_then(|wf| wf.recovery)
                .and_then(|r| r.contract),
            _ => None,
        };
        let transitions = db_or::list_recovery_case_transitions(self.pool, self.org_id(), case_id)
            .await
            .unwrap_or_default();
        let artifacts = db_or::list_recovery_case_artifacts(self.pool, self.org_id(), case_id)
            .await
            .unwrap_or_default();
        let transition_views: Vec<Value> = transitions
            .into_iter()
            .map(|t| {
                json!({
                    "id": t.id,
                    "fromState": t.from_state,
                    "toState": t.to_state,
                    "actorKind": t.actor_kind,
                    "occurredAt": format_rfc3339_nano(t.occurred_at),
                })
            })
            .collect();
        let artifact_views: Vec<Value> = artifacts.iter().map(mcp_recovery_artifact_view).collect();
        let autonomy = resolve_recovery_autonomy_profile(
            contract.as_ref(),
            RecoveryFailureClass::Semantic {
                detector_id: &case_row.detector_id,
            },
        );
        ToolResult::ok(json!({
            "case": mcp_recovery_case_view(&case_row),
            "transitions": transition_views,
            "artifacts": artifact_views,
            "autonomy": autonomy,
            "approvalRequiredOutsideMcp": case_row.state == "awaiting_approval",
        }))
    }

    async fn tool_recovery_diagnose(
        &self,
        args: &Map<String, Value>,
        decision: &mut ToolInvocationDecision,
    ) -> ToolResult {
        if let Err(err) = self.guard_write(decision, "recovery.cases.diagnose").await {
            return err;
        }
        let case_id = str_arg(args, "caseId");
        let expected_revision = int_arg(args, "expectedRevision");
        if !valid_mcp_identifier(case_id) || expected_revision < 1 {
            return ToolResult::expected("caseId and a positive expectedRevision are required");
        }
        if serde_json::to_vec(args)
            .map(|b| b.len())
            .unwrap_or(usize::MAX)
            > MAX_MCP_WORKFLOW_DOCUMENT_BYTES
        {
            return ToolResult::expected("recovery request is invalid or exceeds 128000 bytes");
        }
        match self.recovery_case_visible(case_id).await {
            Ok(true) => {}
            Ok(false) => return ToolResult::expected("recovery case not found"),
            Err(()) => return ToolResult::Internal("scope lookup failed"),
        }
        let mut case_row = match db_or::get_recovery_case(self.pool, self.org_id(), case_id).await {
            Ok(Some(c)) => c,
            Ok(None) => return ToolResult::expected("recovery case not found"),
            Err(_) => return ToolResult::expected("recovery operation failed"),
        };
        if case_row.revision != expected_revision {
            return ToolResult::expected("recovery case conflict");
        }
        let manual = args.get("manualReplacement").and_then(|v| {
            let obj = v.as_object()?;
            Some(ManualReplacementInput {
                output: obj.get("output").cloned().unwrap_or(Value::Null),
                reason: obj
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
            })
        });
        let accept_loss_reason = str_arg(args, "acceptLossReason");
        let auth_ctx = self.auth_context();

        let mut mode = "existing_diagnosis".to_owned();
        let mut diagnosis_row: Option<RecoveryCaseArtifactRow> = None;
        if case_row.state == "detected" || case_row.state == "contained" {
            let enrichment = optional_recovery_diagnosis_enrichment(
                self.state,
                self.pool,
                &auth_ctx,
                self.principal.permissions.contains("ai.write"),
                case_id,
                expected_revision,
                "en",
            )
            .await;
            match diagnose_recovery_case(
                self.pool,
                &auth_ctx,
                case_id,
                expected_revision,
                "en",
                enrichment,
            )
            .await
            {
                Ok(res) => {
                    case_row = res.case_row;
                    mode = res.mode;
                    diagnosis_row = Some(res.diagnosis);
                }
                Err(e) => return map_mcp_recovery_error(e),
            }
        } else if case_row.state != "diagnosed" {
            return ToolResult::expected("recovery case conflict");
        }

        let created = match create_recovery_candidates(
            self.pool,
            &auth_ctx,
            case_id,
            case_row.revision,
            manual.as_ref(),
            accept_loss_reason,
        )
        .await
        {
            Ok(c) => c,
            Err(e) => return map_mcp_recovery_error(e),
        };
        let candidates: Vec<Value> = created
            .candidates
            .iter()
            .map(mcp_recovery_artifact_view)
            .collect();
        let mut payload = Map::new();
        payload.insert("case".to_owned(), mcp_recovery_case_view(&created.case_row));
        payload.insert("mode".to_owned(), json!(mode));
        payload.insert("candidates".to_owned(), Value::Array(candidates));
        payload.insert("approvalCreated".to_owned(), json!(false));
        if let Some(diag) = diagnosis_row {
            payload.insert("diagnosis".to_owned(), mcp_recovery_artifact_view(&diag));
        }
        ToolResult::ok(Value::Object(payload))
    }

    async fn tool_recovery_validate(
        &self,
        args: &Map<String, Value>,
        decision: &mut ToolInvocationDecision,
    ) -> ToolResult {
        if let Err(err) = self.guard_write(decision, "recovery.cases.validate").await {
            return err;
        }
        let case_id = str_arg(args, "caseId");
        let expected_revision = int_arg(args, "expectedRevision");
        let cand_id = str_arg(args, "candidateArtifactId");
        if !valid_mcp_identifier(case_id) || expected_revision < 1 || !valid_mcp_identifier(cand_id)
        {
            return ToolResult::expected(
                "caseId, candidateArtifactId and a positive expectedRevision are required",
            );
        }
        match self.recovery_case_visible(case_id).await {
            Ok(true) => {}
            Ok(false) => return ToolResult::expected("recovery case not found"),
            Err(()) => return ToolResult::Internal("scope lookup failed"),
        }
        let auth_ctx = self.auth_context();
        match validate_recovery_case_candidate(
            self.pool,
            &auth_ctx,
            case_id,
            expected_revision,
            cand_id,
        )
        .await
        {
            Ok(res) => ToolResult::ok(json!({
                "case": mcp_recovery_case_view(&res.case_row),
                "validation": mcp_recovery_artifact_view(&res.validation),
                "passed": res.passed,
                "approvalCreated": false,
            })),
            Err(e) => map_mcp_recovery_error(e),
        }
    }

    async fn tool_recovery_apply(
        &self,
        args: &Map<String, Value>,
        decision: &mut ToolInvocationDecision,
    ) -> ToolResult {
        if let Err(err) = self.guard_write(decision, "recovery.cases.apply").await {
            return err;
        }
        let case_id = str_arg(args, "caseId");
        let expected_revision = int_arg(args, "expectedRevision");
        let cand_id = str_arg(args, "candidateArtifactId");
        let val_id = str_arg(args, "validationArtifactId");
        if !valid_mcp_identifier(case_id)
            || expected_revision < 1
            || !valid_mcp_identifier(cand_id)
            || !valid_mcp_identifier(val_id)
        {
            return ToolResult::expected(
                "caseId, candidateArtifactId, validationArtifactId and a positive expectedRevision are required",
            );
        }
        match self.recovery_case_visible(case_id).await {
            Ok(true) => {}
            Ok(false) => return ToolResult::expected("recovery case not found"),
            Err(()) => return ToolResult::Internal("scope lookup failed"),
        }
        let artifact = match db_mcp::get_recovery_case_artifact_for_case(
            self.pool,
            self.org_id(),
            case_id,
            cand_id,
        )
        .await
        {
            Ok(Some(a)) if a.kind == "candidate" => a,
            _ => return ToolResult::expected("recovery case conflict"),
        };
        let Ok(candidate) =
            parse_semantic_recovery_candidate_payload(artifact.payload_json.0.get())
        else {
            return ToolResult::expected("recovery candidate is invalid");
        };
        if let Err(err) = self.require_additional_permissions(
            decision,
            "recovery.cases.apply",
            &candidate.required_permissions,
        ) {
            return err;
        }
        let auth_ctx = self.auth_context();
        match resolve_semantic_outcome_case(
            self.pool,
            &auth_ctx,
            case_id,
            expected_revision,
            cand_id,
            val_id,
        )
        .await
        {
            Ok(res) => ToolResult::ok(json!({
                "runId": res.run_id,
                "sourceNodeId": res.source_node_id,
                "decision": res.decision,
                "resumed": res.resumed,
                "resolvedCaseIds": res.resolved_case_ids,
            })),
            Err(e) => map_mcp_recovery_error(e),
        }
    }

    /* --------------------- Lifecycle Tools ------------------------------- */

    async fn tool_workflows_get(
        &self,
        args: &Map<String, Value>,
        decision: &mut ToolInvocationDecision,
    ) -> ToolResult {
        if let Err(err) = self
            .guard_tool(decision, "workflows.get", "workflows.read")
            .await
        {
            return err;
        }
        let workflow_id = str_arg(args, "workflowId");
        let version_arg = int_arg(args, "version");
        let include_doc = args
            .get("includeDocument")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        if !valid_mcp_identifier(workflow_id) {
            return ToolResult::expected(
                "workflowId is required and must be at most 256 characters",
            );
        }
        if version_arg < 0 {
            return ToolResult::expected("version must be a positive version number");
        }
        match self.workflow_visible(workflow_id).await {
            Ok(true) => {}
            Ok(false) => {
                return ToolResult::expected(
                    "workflow not found or deactivated; workflows.list shows active workflows",
                );
            }
            Err(()) => return ToolResult::Internal("scope lookup failed"),
        }
        let parent =
            match db_mcp::get_active_workflow_basic(self.pool, self.org_id(), workflow_id).await {
                Ok(Some(p)) => p,
                Ok(None) => {
                    return ToolResult::expected(
                        "workflow not found or deactivated; workflows.list shows active workflows",
                    );
                }
                Err(_) => return ToolResult::Internal("workflow lookup failed"),
            };
        let Ok(rows) = db_mcp::list_workflow_versions_mcp(
            self.pool,
            self.org_id(),
            workflow_id,
            None,
            MAX_MCP_VERSIONS_LISTED,
        )
        .await
        else {
            return ToolResult::Internal("versions lookup failed");
        };
        let versions: Vec<Value> = rows
            .iter()
            .map(|r| {
                json!({
                    "versionId": r.id,
                    "version": r.version,
                    "createdAt": format_rfc3339_nano(r.created_at),
                })
            })
            .collect();
        let Ok(entries) =
            db_mcp::list_schedule_entries_for_workflow_mcp(self.pool, self.org_id(), workflow_id)
                .await
        else {
            return ToolResult::Internal("schedules lookup failed");
        };
        let schedules: Vec<Value> = entries
            .into_iter()
            .map(|e| {
                json!({
                    "nodeId": e.node_id,
                    "cronExpression": e.cron_expression,
                    "enabled": e.enabled,
                    "nextFireAt": e.next_fire_at.map(format_rfc3339_nano).unwrap_or_default(),
                    "lastRunAt": e.last_run_at.map(format_rfc3339_nano).unwrap_or_default(),
                })
            })
            .collect();
        let mut view = Map::new();
        view.insert("workflowId".to_owned(), json!(workflow_id));
        view.insert(
            "name".to_owned(),
            json!(bounded_mcp_text(&parent.name, 240)),
        );
        view.insert("status".to_owned(), json!(parent.status));
        view.insert("versions".to_owned(), Value::Array(versions));
        view.insert("schedules".to_owned(), Value::Array(schedules));
        if rows.is_empty() {
            return ToolResult::ok(Value::Object(view));
        }
        let selected = if version_arg > 0 {
            match db_mcp::list_workflow_versions_mcp(
                self.pool,
                self.org_id(),
                workflow_id,
                Some(version_arg as i32),
                1,
            )
            .await
            {
                Ok(mut exact) if !exact.is_empty() => exact.remove(0),
                Ok(_) => {
                    return ToolResult::expected(
                        "workflow version not found; versions lists the recent ones",
                    );
                }
                Err(_) => return ToolResult::Internal("exact version lookup failed"),
            }
        } else {
            rows[0].clone()
        };
        view.insert("version".to_owned(), json!(selected.version));
        view.insert("versionId".to_owned(), json!(selected.id));
        if include_doc {
            let Ok(doc) = serde_json::from_str::<Value>(selected.dag_json.0.get()) else {
                return ToolResult::expected("saved workflow version is unreadable");
            };
            view.insert("document".to_owned(), scrub_secret_shapes_value(&doc));
        }
        ToolResult::ok(Value::Object(view))
    }

    async fn tool_workflows_rollback(
        &self,
        args: &Map<String, Value>,
        decision: &mut ToolInvocationDecision,
    ) -> ToolResult {
        if let Err(err) = self.guard_write(decision, "workflows.rollback").await {
            return err;
        }
        let workflow_id = str_arg(args, "workflowId");
        let source_version_id = str_arg(args, "sourceVersionId");
        if !valid_mcp_identifier(workflow_id) || !valid_mcp_identifier(source_version_id) {
            return ToolResult::expected(
                "workflowId and sourceVersionId are required and must be at most 256 characters",
            );
        }
        match self.workflow_visible(workflow_id).await {
            Ok(true) => {}
            Ok(false) => return ToolResult::expected("workflow not found"),
            Err(()) => return ToolResult::Internal("scope lookup failed"),
        }
        let committed = match db_wl::rollback_workflow_version(
            self.pool,
            self.org_id(),
            workflow_id,
            source_version_id,
            Some(&self.actor_id),
            || Uuid::new_v4().to_string(),
            |raw| {
                let mut wf = parse_workflow(raw.as_bytes())
                    .map_err(|_| RollbackWorkflowError::VersionMalformed)?;
                if wf.id.is_empty() {
                    wf.id = workflow_id.to_owned();
                }
                if wf.name.is_empty() {
                    wf.name = wf.id.clone();
                }
                let canonical = canonical_workflow_document(&wf)
                    .map_err(|_| RollbackWorkflowError::VersionMalformed)?;
                let schedules = extract_schedule_sync_entries(&wf)
                    .map_err(|_| RollbackWorkflowError::VersionMalformed)?;
                Ok(PreparedRollback {
                    canonical_dag_json: canonical,
                    schedules,
                })
            },
        )
        .await
        {
            Ok(c) => c,
            Err(RollbackWorkflowError::WorkflowNotFound) => {
                return ToolResult::expected("workflow not found");
            }
            Err(RollbackWorkflowError::SourceVersionNotFound) => {
                return ToolResult::expected(
                    "source version not found; workflows.get lists versions",
                );
            }
            Err(RollbackWorkflowError::VersionMalformed) => {
                return ToolResult::expected("source version is malformed");
            }
            Err(RollbackWorkflowError::RolloutActive) => {
                return ToolResult::expected(
                    "finish the active workflow rollout before rolling back",
                );
            }
            Err(RollbackWorkflowError::Conflict) => {
                return ToolResult::expected("concurrent rollback conflict; retry");
            }
            Err(RollbackWorkflowError::Other(_)) => return ToolResult::Internal("rollback failed"),
        };
        self.write_audit(
            "workflow.rolled_back",
            Some("workflow"),
            Some(workflow_id),
            Some(json!({
                "sourceVersionId": source_version_id,
                "sourceVersion": committed.source_version,
                "newVersion": committed.version,
                "attempts": committed.attempts,
            })),
        )
        .await;
        ToolResult::ok(json!({
            "workflowId": workflow_id,
            "versionId": committed.version_id,
            "version": committed.version,
            "sourceVersion": committed.source_version,
        }))
    }

    async fn tool_workflows_set_active(
        &self,
        args: &Map<String, Value>,
        active: bool,
        decision: &mut ToolInvocationDecision,
    ) -> ToolResult {
        let (tool_name, action) = if active {
            ("workflows.reactivate", "workflow.restored")
        } else {
            ("workflows.deactivate", "workflow.deleted")
        };
        if let Err(err) = self.guard_write(decision, tool_name).await {
            return err;
        }
        let workflow_id = str_arg(args, "workflowId");
        if !valid_mcp_identifier(workflow_id) {
            return ToolResult::expected(
                "workflowId is required and must be at most 256 characters",
            );
        }
        match self.workflow_visible(workflow_id).await {
            Ok(true) => {}
            Ok(false) => {
                return ToolResult::expected(if active {
                    "workflow not found or already active"
                } else {
                    "workflow not found or already deactivated"
                });
            }
            Err(()) => return ToolResult::Internal("scope lookup failed"),
        }
        if active {
            match db_wl::reactivate_workflow(
                self.pool,
                self.org_id(),
                workflow_id,
                Some(&self.actor_id),
                |raw| {
                    let wf = parse_workflow(raw.as_bytes())
                        .map_err(|_| ReactivateWorkflowError::VersionMalformed)?;
                    extract_schedule_sync_entries(&wf)
                        .map_err(|_| ReactivateWorkflowError::VersionMalformed)
                },
            )
            .await
            {
                Ok(()) => {}
                Err(ReactivateWorkflowError::NotFound) => {
                    return ToolResult::expected("workflow not found or already active");
                }
                Err(
                    ReactivateWorkflowError::VersionMalformed
                    | ReactivateWorkflowError::ScheduleError(_),
                ) => {
                    return ToolResult::expected("latest workflow version is malformed");
                }
                Err(ReactivateWorkflowError::Db(_)) => {
                    return ToolResult::Internal("reactivate failed");
                }
            }
        } else {
            match db_wl::deactivate_workflow(self.pool, self.org_id(), workflow_id).await {
                Ok(true) => {}
                Ok(false) => {
                    return ToolResult::expected("workflow not found or already deactivated");
                }
                Err(_) => return ToolResult::Internal("deactivate failed"),
            }
        }
        self.write_audit(
            action,
            Some("workflow"),
            Some(workflow_id),
            (!active).then(|| json!({ "soft": true })),
        )
        .await;
        ToolResult::ok(json!({ "workflowId": workflow_id, "active": active }))
    }

    async fn tool_workflows_pause(
        &self,
        args: &Map<String, Value>,
        decision: &mut ToolInvocationDecision,
    ) -> ToolResult {
        if let Err(err) = self.guard_write(decision, "workflows.pause").await {
            return err;
        }
        let workflow_id = str_arg(args, "workflowId");
        let reason = str_arg(args, "reason");
        if !valid_mcp_identifier(workflow_id) {
            return ToolResult::expected(
                "workflowId is required and must be at most 256 characters",
            );
        }
        match self.workflow_visible(workflow_id).await {
            Ok(true) => {}
            Ok(false) => return ToolResult::expected("workflow not found"),
            Err(()) => return ToolResult::Internal("scope lookup failed"),
        }
        if reason.chars().count() > MAX_OPERATOR_REASON_RUNES {
            return ToolResult::gate_error(
                "invalid_argument",
                "reason must be at most 500 characters",
                "/reason",
                "Shorten the reason to 500 characters or fewer.",
            );
        }
        let sanitized = sanitize_operator_reason(reason);
        let pause = match db_wl::pause_workflow(
            self.pool,
            self.org_id(),
            workflow_id,
            WORKFLOW_STATUS_PAUSED_MANUAL,
            WORKFLOW_STATUS_PAUSED_CIRCUIT_BREAKER,
            &sanitized,
        )
        .await
        {
            Ok(Some(p)) => p,
            Ok(None) => return ToolResult::expected("workflow not found"),
            Err(_) => return ToolResult::Internal("pause failed"),
        };
        let changed = pause.previous != pause.status;
        if changed {
            self.write_audit(
                "workflow.paused",
                Some("workflow"),
                Some(workflow_id),
                Some(json!({
                    "previousStatus": pause.previous,
                    "hasReason": !pause.reason.is_empty(),
                })),
            )
            .await;
        }
        ToolResult::ok(json!({
            "workflowId": workflow_id,
            "status": pause.status,
            "changed": changed,
        }))
    }

    async fn tool_workflows_resume(
        &self,
        args: &Map<String, Value>,
        decision: &mut ToolInvocationDecision,
    ) -> ToolResult {
        if let Err(err) = self.guard_write(decision, "workflows.resume").await {
            return err;
        }
        let workflow_id = str_arg(args, "workflowId");
        if !valid_mcp_identifier(workflow_id) {
            return ToolResult::expected(
                "workflowId is required and must be at most 256 characters",
            );
        }
        match self.workflow_visible(workflow_id).await {
            Ok(true) => {}
            Ok(false) => return ToolResult::expected("workflow not found"),
            Err(()) => return ToolResult::Internal("scope lookup failed"),
        }
        let auth_ctx = self.auth_context();
        let (outcome, lifted) = match resume_workflow(self.pool, &auth_ctx, workflow_id).await {
            Ok(v) => v,
            Err(ResumeWorkflowError::NotFound) => {
                return ToolResult::expected("workflow not found");
            }
            Err(ResumeWorkflowError::BreakerNeedsPerson) => {
                return ToolResult::gate_error(
                    "permission_denied",
                    "the circuit breaker paused this workflow after repeated failures; only a person can resume it",
                    "/workflowId",
                    "Ask a person to review the failures and resume the workflow in Janusly.",
                );
            }
            Err(ResumeWorkflowError::NotResumable(st)) => {
                return ToolResult::expected(format!(
                    "an upstream this workflow depends on is degraded; it resumes when the upstream recovers (status: {st})"
                ));
            }
            Err(ResumeWorkflowError::Internal) => return ToolResult::Internal("resume failed"),
        };
        if lifted == WORKFLOW_STATUS_PAUSED_MANUAL {
            self.write_audit(
                "workflow.resumed",
                Some("workflow"),
                Some(workflow_id),
                None,
            )
            .await;
        }
        if outcome.backfilled > 0 || outcome.failed > 0 {
            self.write_audit(
                "workflow.trigger_backfill",
                Some("workflow"),
                Some(workflow_id),
                Some(json!({
                    "backfilled": outcome.backfilled,
                    "failed": outcome.failed,
                    "discarded": outcome.discarded,
                    "remaining": outcome.remaining,
                })),
            )
            .await;
        }
        ToolResult::ok(json!({
            "workflowId": workflow_id,
            "status": "active",
            "changed": !lifted.is_empty(),
            "backfilled": outcome.backfilled,
            "failed": outcome.failed,
            "discarded": outcome.discarded,
            "remaining": outcome.remaining,
        }))
    }

    async fn tool_runs_output(
        &self,
        args: &Map<String, Value>,
        decision: &mut ToolInvocationDecision,
    ) -> ToolResult {
        if let Err(err) = self.guard_tool(decision, "runs.output", "runs.read").await {
            return err;
        }
        let run_id = str_arg(args, "runId");
        let node_id = str_arg(args, "nodeId");
        if !valid_mcp_identifier(run_id) || !valid_optional_mcp_identifier(node_id) {
            return ToolResult::expected(
                "runId is required; runId and nodeId must be at most 256 characters",
            );
        }
        match self.run_visible(run_id).await {
            Ok(true) => {}
            Ok(false) => return ToolResult::expected("run not found"),
            Err(()) => return ToolResult::Internal("scope lookup failed"),
        }
        let run = match db_mcp::get_mcp_run_record(self.pool, self.org_id(), run_id).await {
            Ok(Some(r)) => r,
            Ok(None) => return ToolResult::expected("run not found"),
            Err(_) => return ToolResult::Internal("run lookup failed"),
        };
        let Ok(nodes) = db_mcp::list_mcp_run_nodes(self.pool, self.org_id(), run_id).await else {
            return ToolResult::Internal("run nodes lookup failed");
        };
        let mut view = Map::new();
        view.insert("runId".to_owned(), json!(run.id));
        view.insert("status".to_owned(), json!(run.status));
        view.insert(
            "workflowVersionId".to_owned(),
            json!(run.workflow_version_id),
        );
        if node_id.is_empty()
            && let Some(out) = run.output_json.as_ref()
            && !out.0.get().is_empty()
        {
            view.insert("output".to_owned(), bounded_output_value(out.0.get()));
        }
        let mut steps = Map::new();
        for node in nodes {
            if !node_id.is_empty() && node.node_id != node_id {
                continue;
            }
            let Some(state) = node.state_json.as_ref() else {
                continue;
            };
            let Ok(Value::Object(state_obj)) = serde_json::from_str::<Value>(state.0.get()) else {
                continue;
            };
            let Some(out_val) = state_obj.get("output") else {
                continue;
            };
            let out_raw = serde_json::to_string(out_val).unwrap_or_default();
            if out_raw.is_empty() {
                continue;
            }
            steps.insert(node.node_id, bounded_output_value(&out_raw));
        }
        if !node_id.is_empty() && steps.is_empty() {
            return ToolResult::expected("step has no recorded output");
        }
        view.insert("steps".to_owned(), Value::Object(steps));
        ToolResult::ok(Value::Object(view))
    }

    async fn tool_runs_cancel(
        &self,
        args: &Map<String, Value>,
        decision: &mut ToolInvocationDecision,
    ) -> ToolResult {
        if let Err(err) = self.guard_write(decision, "runs.cancel").await {
            return err;
        }
        let run_id = str_arg(args, "runId");
        let reason_raw = str_arg(args, "reason");
        if !valid_mcp_identifier(run_id) {
            return ToolResult::expected("runId is required and must be at most 256 characters");
        }
        match self.run_visible(run_id).await {
            Ok(true) => {}
            Ok(false) => return ToolResult::expected("run not found"),
            Err(()) => return ToolResult::Internal("scope lookup failed"),
        }
        match db_mcp::get_mcp_run_record(self.pool, self.org_id(), run_id).await {
            Ok(Some(_)) => {}
            Ok(None) => return ToolResult::expected("run not found"),
            Err(_) => return ToolResult::Internal("run lookup failed"),
        }
        let reason_text = bounded_mcp_text(reason_raw, MAX_MCP_ERROR_SUMMARY_RUNES);
        let reason_val = (!reason_text.is_empty()).then_some(Value::String(reason_text));
        match cancel_run_with_result(self.pool, run_id, &self.actor_id, reason_val.as_ref()).await {
            Ok(cancelled_children) => {
                self.write_audit(
                    "run.cancelled",
                    Some("run"),
                    Some(run_id),
                    Some(json!({
                        "reason": reason_val,
                        "cancelledChildren": cancelled_children,
                    })),
                )
                .await;
                ToolResult::ok(json!({
                    "runId": run_id,
                    "status": "cancelled",
                    "cancelledChildren": cancelled_children,
                }))
            }
            Err(CancelRunError::AlreadyTerminal) => {
                ToolResult::expected("run already finished; nothing to cancel")
            }
            Err(CancelRunError::Internal) => ToolResult::Internal("cancel run failed"),
        }
    }
}

/* --------------------- Small Helpers ------------------------------------- */

fn str_arg<'a>(args: &'a Map<String, Value>, key: &str) -> &'a str {
    args.get(key).and_then(Value::as_str).unwrap_or("")
}

fn int_arg(args: &Map<String, Value>, key: &str) -> i64 {
    args.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn format_rfc3339_secs(dt: DateTime<Utc>) -> String {
    dt.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn readiness_options() -> ReadinessOptions {
    ReadinessOptions {
        require_eval_coverage: std::env::var("JANUSLY_REQUIRE_EVAL_COVERAGE").as_deref()
            == Ok("true"),
    }
}

fn extract_schedule_sync_entries(wf: &Workflow) -> Result<Vec<ScheduleSyncEntry>, String> {
    let extracted = extract_workflow_schedules(wf, Utc::now())?;
    Ok(extracted
        .into_iter()
        .map(|s| ScheduleSyncEntry {
            id: Uuid::new_v4().to_string(),
            node_id: s.node_id,
            cron_expression: s.cron_expression,
            next_fire_at: s.next_fire_at,
        })
        .collect())
}

fn qualification_view(receipt: &DraftQualificationRow) -> Value {
    let checks: Value = receipt
        .checks
        .as_ref()
        .and_then(|j| serde_json::from_str(j.0.get()).ok())
        .unwrap_or_else(|| json!([]));
    let runs: Value = receipt
        .fixture_runs
        .as_ref()
        .and_then(|j| serde_json::from_str(j.0.get()).ok())
        .unwrap_or_else(|| json!([]));
    let next = match receipt.status.as_str() {
        "running" => "qualifications.get until it settles",
        "passed" => "workflows.publish with this qualificationId",
        _ => "fix every failed check, drafts.save, then workflows.qualify again",
    };
    json!({
        "qualificationId": receipt.id,
        "draftId": receipt.draft_id,
        "digest": receipt.digest,
        "status": receipt.status,
        "checks": checks,
        "fixtureRuns": runs,
        "createdAt": format_rfc3339_nano(receipt.created_at),
        "next": next,
    })
}

fn map_mcp_recovery_error(err: SemanticRecoveryError) -> ToolResult {
    match err {
        SemanticRecoveryError::NotFound => ToolResult::expected("recovery case not found"),
        SemanticRecoveryError::Conflict
        | SemanticRecoveryError::ReceiptGone
        | SemanticRecoveryError::HumanApprovalRequired
        | SemanticRecoveryError::SelfApproval => ToolResult::expected("recovery case conflict"),
        SemanticRecoveryError::ArtifactTooLarge => {
            ToolResult::expected("recovery artifact exceeds 64000 bytes")
        }
        SemanticRecoveryError::InputInvalid => ToolResult::expected("recovery request is invalid"),
        SemanticRecoveryError::PolicyBlocked(_) => {
            ToolResult::expected("recovery policy blocks this action")
        }
        SemanticRecoveryError::OutputInvalid { .. } => {
            ToolResult::expected("recovery candidate failed deterministic validation")
        }
        SemanticRecoveryError::Internal => ToolResult::expected("recovery operation failed"),
    }
}

fn mcp_recovery_case_view(row: &RecoveryCaseDetailRow) -> Value {
    json!({
        "id": row.id,
        "runId": row.run_id,
        "workflowId": row.workflow_id.clone().unwrap_or_default(),
        "workflowVersionId": row.workflow_version_id,
        "source": row.source,
        "detectorId": row.detector_id,
        "sourceNodeId": row.source_node_id,
        "detectorKind": row.detector_kind,
        "action": row.action,
        "state": row.state,
        "revision": row.revision,
        "createdAt": format_rfc3339_nano(row.created_at),
        "updatedAt": format_rfc3339_nano(row.updated_at),
        "resolvedAt": row.resolved_at.map(format_rfc3339_nano),
    })
}

fn mcp_recovery_artifact_view(row: &RecoveryCaseArtifactRow) -> Value {
    let mut view = Map::new();
    view.insert("id".to_owned(), json!(row.id));
    view.insert("kind".to_owned(), json!(row.kind));
    view.insert("sha256".to_owned(), json!(row.payload_sha256));
    view.insert("actorKind".to_owned(), json!(row.actor_kind));
    view.insert(
        "createdAt".to_owned(),
        json!(format_rfc3339_nano(row.created_at)),
    );
    let payload_str = row.payload_json.as_ref().map(|j| j.0.get()).unwrap_or("");
    match row.kind.as_str() {
        "candidate" => {
            if let Ok(cand) = parse_semantic_recovery_candidate_payload(payload_str) {
                let mut cv = Map::new();
                cv.insert("kind".to_owned(), json!(cand.kind));
                cv.insert("decision".to_owned(), json!(cand.decision));
                cv.insert("risk".to_owned(), json!(cand.risk));
                cv.insert(
                    "expectedResult".to_owned(),
                    json!(bounded_mcp_text(&cand.expected_result, 500)),
                );
                cv.insert(
                    "requiredPermissions".to_owned(),
                    json!(string_slice_view(&cand.required_permissions, 4, 80)),
                );
                cv.insert("evidenceCount".to_owned(), json!(cand.evidence.len()));
                cv.insert("outputWithheld".to_owned(), json!(cand.output.is_some()));
                if let Some(target) = cand.target {
                    cv.insert(
                        "target".to_owned(),
                        json!({
                            "workflowId": target.workflow_id,
                            "workflowVersionId": target.workflow_version_id,
                            "detectorId": target.detector_id,
                        }),
                    );
                }
                view.insert("candidate".to_owned(), Value::Object(cv));
            }
        }
        "validation" => {
            if let Ok(val) = parse_semantic_recovery_validation_payload(payload_str) {
                view.insert(
                    "validation".to_owned(),
                    json!({
                        "candidateArtifactId": val.candidate_artifact_id,
                        "candidateSha256": val.candidate_sha256,
                        "caseRevision": val.case_revision,
                        "passed": val.passed,
                        "summary": bounded_mcp_text(&val.summary, 500),
                    }),
                );
            }
        }
        "diagnosis" => {
            view.insert("diagnosis".to_owned(), mcp_diagnosis_summary(payload_str));
        }
        _ => {}
    }
    Value::Object(view)
}

fn mcp_diagnosis_summary(raw: &str) -> Value {
    let mut view = Map::new();
    view.insert("hypotheses".to_owned(), json!([]));
    let Ok(Value::Object(payload)) = serde_json::from_str::<Value>(raw) else {
        return Value::Object(view);
    };
    if let Some(mode) = payload.get("mode").and_then(Value::as_str)
        && !mode.is_empty()
    {
        view.insert("mode".to_owned(), json!(bounded_mcp_text(mode, 80)));
    }
    let hypotheses: Vec<Value> = payload
        .get("hypotheses")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .take(3)
                .map(|h| {
                    let obj = h.as_object();
                    let id = obj
                        .and_then(|o| o.get("id"))
                        .and_then(scalar_string)
                        .unwrap_or_default();
                    let conf = obj
                        .and_then(|o| o.get("confidence"))
                        .cloned()
                        .unwrap_or(Value::Null);
                    let ev_count = obj
                        .and_then(|o| o.get("evidenceRefs"))
                        .and_then(Value::as_array)
                        .map_or(0, Vec::len);
                    let counter_count = obj
                        .and_then(|o| o.get("counterEvidenceRefs"))
                        .and_then(Value::as_array)
                        .map_or(0, Vec::len);
                    json!({
                        "id": bounded_mcp_text(&id, 160),
                        "confidence": conf,
                        "evidenceCount": ev_count,
                        "counterEvidenceCount": counter_count,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    view.insert("hypotheses".to_owned(), Value::Array(hypotheses));
    Value::Object(view)
}
