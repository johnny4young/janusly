use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::extract::{ConnectInfo, Extension, Path, State};
use axum::http::{HeaderMap, Response, StatusCode, Uri, header};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use janusly_core::agentclient::{
    Capability, ceiling_permissions, gate_matches, is_well_formed_token, parse_capabilities,
    token_digest,
};
use janusly_core::ai::safe_persist_payload;
use janusly_core::hookwire::{
    DECISION_ASK, DECISION_PENDING, GateReply, GateRequest, HookEvent, MAX_GATE_BODY_BYTES,
    MAX_GATE_CONTENT_BYTES, MAX_GATE_WAIT_SECONDS, MAX_HOOK_BODY_BYTES, MAX_OPEN_GATES_PER_CLIENT,
    SIGNATURE_HEADER, TYPE_SESSION_ENDED, TYPE_TOOL_REQUESTED, escalation_delay_secs,
    gate_ttl_secs, is_closing_event, live_gate_decision, parse_gate_request, parse_hook_event,
    signing_key_from_digest, verify_hook_signature,
};
use janusly_core::rbac::{Mode, Role};
use janusly_core::semantic_recovery::scrub_semantic_value;
use janusly_db::agent_sessions::{
    self as db_as, AgentClientAuthRow, AgentGateRow, NewAgentSessionEvent,
    ProjectAgentSessionParams,
};
use janusly_db::auth as db_auth;
use janusly_db::credentials::{NewAuditLog, insert_audit_log_row, insert_audit_log_row_tx};
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::AuthResolver;
use crate::ratelimit::RateLimitOptions;
use crate::response::{OpResult, write_unversioned};
use crate::routes::status_page::client_address;
use crate::routes::{agent_creator_excluded, query_first, query_pairs};
use crate::{AppState, RequestId};

const SYSTEM_ORG_ID: &str = "system";
const MAX_LIVE_SESSIONS_PER_CLIENT: i32 = 50;
const MAX_EVENTS_PER_SESSION: i32 = 5000;
const CLOSING_SLACK: i32 = 50;
const MAX_STORED_PER_SESSION: i32 = MAX_EVENTS_PER_SESSION + CLOSING_SLACK;
const IDLE_AFTER_MINUTES: i64 = 30;
const STALE_AFTER_HOURS: i64 = 1;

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

fn guard_agent_http(headers: &HeaderMap, uri: &Uri) -> Option<Response<Body>> {
    if janusly_core::mcp_protocol::token_in_query(uri.query()).is_some() {
        return Some(plain_text_error(
            StatusCode::BAD_REQUEST,
            "credentials belong in the Authorization header, never in the URL",
            None,
        ));
    }
    if janusly_core::mcp_protocol::mcp_http_refuse_forwarded_http_from_env() {
        let protos: Vec<&str> = headers
            .get_all("x-forwarded-proto")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .collect();
        if janusly_core::mcp_protocol::forwarded_plain_http(protos) {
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
    let allowed_hosts = janusly_core::mcp_protocol::mcp_http_allowed_hosts_from_env();
    if !janusly_core::mcp_protocol::host_allowed(host, &allowed_hosts) {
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

struct AgentPrincipal {
    client_id: String,
    org_id: String,
    created_by: String,
    capabilities: Vec<Capability>,
    gate_tools: Vec<String>,
    capture_content: bool,
    gate_assignee: Option<String>,
    gate_escalate_to: Option<String>,
    gate_escalate_after_seconds: Option<i32>,
    token_digest: Vec<u8>,
}

impl AgentPrincipal {
    fn has(&self, cap: Capability) -> bool {
        self.capabilities.contains(&cap)
    }

    fn hook_signing_key(&self) -> String {
        signing_key_from_digest(&self.token_digest)
    }
}

struct RejectedToken {
    reason: &'static str,
    client_id: String,
    org_id: String,
}

async fn resolve_agent_principal(
    resolver: &AuthResolver,
    token: &str,
) -> Result<AgentPrincipal, Result<RejectedToken, ()>> {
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

    // Creator must still be a live member of the org.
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
    let _intersected: HashSet<&'static str> = ceiling_permissions(&capabilities)
        .into_iter()
        .filter(|p| held.contains(*p))
        .collect();

    if row
        .last_used_at
        .is_none_or(|t| now - t >= ChronoDuration::minutes(1))
    {
        let _ = db_as::touch_agent_client_last_used(resolver.pool(), &row.id).await;
    }

    Ok(AgentPrincipal {
        client_id: row.id,
        org_id: row.org_id,
        created_by: row.created_by,
        capabilities,
        gate_tools: row.gate_tools,
        capture_content: row.capture_content,
        gate_assignee: row.gate_assignee,
        gate_escalate_to: row.gate_escalate_to,
        gate_escalate_after_seconds: row.gate_escalate_after_seconds,
        token_digest: row.token_digest,
    })
}

async fn authenticate_agent(
    state: &AppState,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
) -> Result<AgentPrincipal, Response<Body>> {
    let Some(resolver) = state.auth.as_ref() else {
        return Err(plain_text_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "agent token verification unavailable",
            None,
        ));
    };
    let Some(token) = bearer_token(headers) else {
        return Err(plain_text_error(
            StatusCode::UNAUTHORIZED,
            "no bearer token",
            Some("Bearer"),
        ));
    };

    match resolve_agent_principal(resolver, token).await {
        Ok(principal) => Ok(principal),
        Err(Ok(rej)) => {
            let addr = client_address(headers, peer);
            if let Some(ref limiter) = state.limiter
                && let Err(e) = limiter
                    .enforce(
                        &format!("ip:{addr}"),
                        RateLimitOptions {
                            name: "mcp.auth.failed",
                            max: 20,
                            window: Duration::from_secs(60),
                        },
                    )
                    .await
            {
                let mut res = write_unversioned(OpResult::error(
                    StatusCode::TOO_MANY_REQUESTS,
                    "rate_limited",
                    e.to_string(),
                    None,
                ));
                if e.retry_after_sec > 0
                    && let Ok(val) = e.retry_after_sec.to_string().parse()
                {
                    res.headers_mut().insert(header::RETRY_AFTER, val);
                }
                return Err(res);
            }
            let audit_org = if rej.org_id.is_empty() {
                SYSTEM_ORG_ID
            } else {
                rej.org_id.as_str()
            };
            let audit_id = Uuid::new_v4().to_string();
            let mut meta = Map::new();
            meta.insert("reason".to_owned(), json!(rej.reason));
            meta.insert("transport".to_owned(), json!("http"));
            if !addr.is_empty() {
                meta.insert("clientAddress".to_owned(), json!(addr));
            }
            let _ = insert_audit_log_row(
                resolver.pool(),
                NewAuditLog {
                    id: &audit_id,
                    org_id: audit_org,
                    user_id: Some("anonymous"),
                    action: "mcp.auth.rejected",
                    target_type: Some("agent_client"),
                    target_id: (!rej.client_id.is_empty()).then_some(rej.client_id.as_str()),
                    metadata: &Value::Object(meta),
                },
            )
            .await;
            Err(plain_text_error(
                StatusCode::UNAUTHORIZED,
                "agent token is invalid, expired or revoked",
                Some(r#"Bearer error="invalid_token""#),
            ))
        }
        Err(Err(())) => Err(plain_text_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "agent token verification unavailable",
            None,
        )),
    }
}

enum IngestError {
    LiveLimit,
    Truncated,
    ReceiptRace,
    Db,
}

struct IngestOutcome {
    session_id: String,
    outcome: String,
    prior_outcome: String,
}

async fn ingest_event_once(
    pool: &PgPool,
    principal: &AgentPrincipal,
    event: &HookEvent,
    now: chrono::DateTime<Utc>,
) -> Result<IngestOutcome, IngestError> {
    let mut tx = pool.begin().await.map_err(|_| IngestError::Db)?;

    let session = match db_as::lock_agent_session_by_external_tx(
        &mut tx,
        &principal.org_id,
        &principal.client_id,
        &event.data.session_id,
    )
    .await
    .map_err(|_| IngestError::Db)?
    {
        Some(s) => s,
        None => {
            db_as::lock_agent_client_sessions_tx(&mut tx, &principal.client_id)
                .await
                .map_err(|_| IngestError::Db)?;
            let live = db_as::count_live_agent_sessions_tx(
                &mut tx,
                &principal.client_id,
                now - ChronoDuration::minutes(IDLE_AFTER_MINUTES),
            )
            .await
            .map_err(|_| IngestError::Db)?;
            if live >= MAX_LIVE_SESSIONS_PER_CLIENT {
                return Err(IngestError::LiveLimit);
            }
            let session_id = Uuid::new_v4().to_string();
            match db_as::insert_agent_session_tx(
                &mut tx,
                &session_id,
                &principal.org_id,
                &principal.client_id,
                &event.data.session_id,
                event.runtime(),
                now,
            )
            .await
            .map_err(|_| IngestError::Db)?
            {
                Some(created) => created,
                None => db_as::lock_agent_session_by_external_tx(
                    &mut tx,
                    &principal.org_id,
                    &principal.client_id,
                    &event.data.session_id,
                )
                .await
                .map_err(|_| IngestError::Db)?
                .ok_or(IngestError::Db)?,
            }
        }
    };

    if let Some(receipt) =
        db_as::get_agent_session_receipt_tx(&mut tx, &principal.client_id, &event.id)
            .await
            .map_err(|_| IngestError::Db)?
    {
        tx.commit().await.map_err(|_| IngestError::Db)?;
        return Ok(IngestOutcome {
            session_id: receipt.session_id,
            outcome: "duplicate".to_owned(),
            prior_outcome: receipt.outcome,
        });
    }

    let stale = session
        .ended_at
        .is_some_and(|ended| now - ended > ChronoDuration::hours(STALE_AFTER_HOURS));

    let (outcome, seq) = if session.event_count >= MAX_STORED_PER_SESSION {
        return Err(IngestError::Truncated);
    } else if stale {
        db_as::count_agent_session_receipt_tx(&mut tx, &principal.org_id, &session.id)
            .await
            .map_err(|_| IngestError::Db)?;
        ("stale", None)
    } else if session.truncated && !is_closing_event(&event.event_type) {
        return Err(IngestError::Truncated);
    } else {
        let ends = event.event_type == TYPE_SESSION_ENDED;
        let next_seq = db_as::project_agent_session_event_tx(
            &mut tx,
            ProjectAgentSessionParams {
                org_id: &principal.org_id,
                id: &session.id,
                at: now,
                max_events: MAX_EVENTS_PER_SESSION,
                project: (!event.data.project.is_empty()).then_some(event.data.project.as_str()),
                runtime_version: (!event.data.runtime_version.is_empty())
                    .then_some(event.data.runtime_version.as_str()),
                model: (!event.data.model.is_empty()).then_some(event.data.model.as_str()),
                ends,
                end_status: (ends && !event.data.status.is_empty())
                    .then_some(event.data.status.as_str()),
            },
        )
        .await
        .map_err(|_| IngestError::Db)?;
        ("applied", Some(next_seq))
    };

    let refs_val = event
        .data
        .janusly_refs
        .as_ref()
        .filter(|r| !r.is_empty())
        .and_then(|r| serde_json::to_value(r).ok());
    let row_id = Uuid::new_v4().to_string();
    let d = &event.data;
    let inserted = db_as::insert_agent_session_event_tx(
        &mut tx,
        NewAgentSessionEvent {
            id: &row_id,
            org_id: &principal.org_id,
            agent_client_id: &principal.client_id,
            session_id: &session.id,
            event_id: &event.id,
            seq,
            outcome,
            event_type: &event.event_type,
            agent_id: (!d.agent_id.is_empty()).then_some(d.agent_id.as_str()),
            parent_agent_id: (!d.parent_agent_id.is_empty()).then_some(d.parent_agent_id.as_str()),
            agent_type: (!d.agent_type.is_empty()).then_some(d.agent_type.as_str()),
            tool_use_id: (!d.tool_use_id.is_empty()).then_some(d.tool_use_id.as_str()),
            tool: (!d.tool.is_empty()).then_some(d.tool.as_str()),
            tool_kind: (!d.tool_kind.is_empty()).then_some(d.tool_kind.as_str()),
            mcp_server: (!d.mcp_server.is_empty()).then_some(d.mcp_server.as_str()),
            status: (!d.status.is_empty()).then_some(d.status.as_str()),
            duration_ms: d.duration_ms,
            janusly_refs: refs_val.as_ref(),
            occurred_at: event.time,
            received_at: now,
        },
    )
    .await
    .map_err(|_| IngestError::Db)?;

    if inserted == 0 {
        return Err(IngestError::ReceiptRace);
    }

    tx.commit().await.map_err(|_| IngestError::Db)?;
    Ok(IngestOutcome {
        session_id: session.id,
        outcome: outcome.to_owned(),
        prior_outcome: String::new(),
    })
}

pub async fn post_agent_session_events(
    State(state): State<AppState>,
    Extension(RequestId(_req_id)): Extension<RequestId>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    if let Some(resp) = guard_agent_http(&headers, &uri) {
        return resp;
    }
    let principal = match authenticate_agent(&state, &headers, peer.map(|Extension(c)| c.0)).await {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if !principal.has(Capability::Report) {
        return write_unversioned(OpResult::error(
            StatusCode::FORBIDDEN,
            "agent_capability_missing",
            "this agent client lacks the report capability",
            None,
        ));
    }

    if let Some(ref limiter) = state.limiter {
        for (key, opts) in [
            (
                principal.client_id.as_str(),
                RateLimitOptions {
                    name: "agent.hooks.client.burst",
                    max: 100,
                    window: Duration::from_secs(10),
                },
            ),
            (
                principal.client_id.as_str(),
                RateLimitOptions {
                    name: "agent.hooks.client",
                    max: 600,
                    window: Duration::from_secs(60),
                },
            ),
            (
                principal.org_id.as_str(),
                RateLimitOptions {
                    name: "agent.hooks.org",
                    max: 3000,
                    window: Duration::from_secs(60),
                },
            ),
        ] {
            if let Err(e) = limiter.enforce(key, opts).await {
                let mut res = write_unversioned(OpResult::error(
                    StatusCode::TOO_MANY_REQUESTS,
                    "rate_limited",
                    e.to_string(),
                    None,
                ));
                if e.retry_after_sec > 0
                    && let Ok(val) = e.retry_after_sec.to_string().parse()
                {
                    res.headers_mut().insert(header::RETRY_AFTER, val);
                }
                return res;
            }
        }
    }

    let Ok(raw) = to_bytes(body, MAX_HOOK_BODY_BYTES).await else {
        return write_unversioned(OpResult::error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "body_too_large",
            "request body exceeds limit",
            None,
        ));
    };
    let Ok(body_str) = std::str::from_utf8(&raw) else {
        return write_unversioned(OpResult::error(
            StatusCode::UNAUTHORIZED,
            "agent_session_invalid_signature",
            "invalid agent session event signature",
            None,
        ));
    };

    let now = Utc::now();
    let sig_header = headers
        .get(SIGNATURE_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !verify_hook_signature(
        sig_header,
        &principal.hook_signing_key(),
        body_str,
        now.timestamp(),
    ) {
        return write_unversioned(OpResult::error(
            StatusCode::UNAUTHORIZED,
            "agent_session_invalid_signature",
            "invalid agent session event signature",
            None,
        ));
    }

    let event = match parse_hook_event(&raw, now) {
        Ok(e) => e,
        Err(msg) => {
            return write_unversioned(OpResult::error(
                StatusCode::BAD_REQUEST,
                "agent_session_invalid_event",
                msg,
                None,
            ));
        }
    };

    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    let result = match ingest_event_once(pool, &principal, &event, now).await {
        Err(IngestError::ReceiptRace) => ingest_event_once(pool, &principal, &event, now).await,
        other => other,
    };

    match result {
        Err(IngestError::LiveLimit) => write_unversioned(OpResult::error(
            StatusCode::TOO_MANY_REQUESTS,
            "agent_session_limit",
            "the agent client holds the most live sessions it may",
            None,
        )),
        Err(IngestError::Truncated) => write_unversioned(OpResult::error(
            StatusCode::CONFLICT,
            "agent_session_truncated",
            "the agent session holds the most events it may keep",
            None,
        )),
        Err(IngestError::ReceiptRace | IngestError::Db) => {
            write_unversioned(OpResult::internal_error())
        }
        Ok(res) => {
            let duplicate = res.outcome == "duplicate";
            let status = if duplicate {
                StatusCode::OK
            } else {
                StatusCode::ACCEPTED
            };
            let outcome = if duplicate {
                res.prior_outcome
            } else {
                res.outcome
            };
            let mut data = Map::new();
            data.insert("accepted".to_owned(), json!(true));
            data.insert("duplicate".to_owned(), json!(duplicate));
            data.insert("outcome".to_owned(), json!(outcome));
            data.insert("eventId".to_owned(), json!(event.id));
            data.insert("sessionId".to_owned(), json!(res.session_id));
            if event.event_type == TYPE_TOOL_REQUESTED
                && gate_matches(&principal.gate_tools, &event.data.tool)
            {
                data.insert("gate".to_owned(), json!(true));
                data.insert(
                    "captureContent".to_owned(),
                    json!(principal.capture_content),
                );
            }
            write_unversioned(OpResult::ok_status(status, &Value::Object(data)))
        }
    }
}

/* --------------------- Agent Session Gates (Open / Poll) ------------------ */

static POLL_SLOTS: LazyLock<Mutex<HashMap<String, i32>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

struct PollSlotGuard {
    client_id: Option<String>,
}

impl PollSlotGuard {
    fn try_acquire(client_id: &str) -> Option<Self> {
        let mut guard = POLL_SLOTS.lock().expect("poll slots lock");
        let count = guard.entry(client_id.to_owned()).or_insert(0);
        if *count >= MAX_OPEN_GATES_PER_CLIENT {
            return None;
        }
        *count += 1;
        Some(Self {
            client_id: Some(client_id.to_owned()),
        })
    }

    fn release_now(&mut self) {
        if let Some(id) = self.client_id.take() {
            let mut guard = POLL_SLOTS.lock().expect("poll slots lock");
            if let Some(count) = guard.get_mut(&id) {
                *count -= 1;
                if *count <= 0 {
                    guard.remove(&id);
                }
            }
        }
    }
}

impl Drop for PollSlotGuard {
    fn drop(&mut self) {
        self.release_now();
    }
}

async fn admit_agent_request(
    state: &AppState,
    uri: &Uri,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
    body: Body,
    max_body_bytes: usize,
) -> Result<(AgentPrincipal, Vec<u8>, DateTime<Utc>), Response<Body>> {
    if let Some(rejected) = guard_agent_http(headers, uri) {
        return Err(rejected);
    }
    let principal = authenticate_agent(state, headers, peer).await?;
    if !principal.has(Capability::Report) {
        return Err(write_unversioned(OpResult::error(
            StatusCode::FORBIDDEN,
            "agent_capability_missing",
            "this agent client lacks the report capability",
            None,
        )));
    }
    if let Some(ref limiter) = state.limiter {
        for (key, opts) in [
            (
                principal.client_id.as_str(),
                RateLimitOptions {
                    name: "agent.hooks.client.burst",
                    max: 100,
                    window: Duration::from_secs(10),
                },
            ),
            (
                principal.client_id.as_str(),
                RateLimitOptions {
                    name: "agent.hooks.client",
                    max: 600,
                    window: Duration::from_secs(60),
                },
            ),
            (
                principal.org_id.as_str(),
                RateLimitOptions {
                    name: "agent.hooks.org",
                    max: 3000,
                    window: Duration::from_secs(60),
                },
            ),
        ] {
            if let Err(e) = limiter.enforce(key, opts).await {
                let mut res = write_unversioned(OpResult::error(
                    StatusCode::TOO_MANY_REQUESTS,
                    "rate_limited",
                    e.to_string(),
                    None,
                ));
                if e.retry_after_sec > 0
                    && let Ok(val) = e.retry_after_sec.to_string().parse()
                {
                    res.headers_mut().insert(header::RETRY_AFTER, val);
                }
                return Err(res);
            }
        }
    }

    let raw = if max_body_bytes > 0 {
        let Ok(bytes) = to_bytes(body, max_body_bytes).await else {
            return Err(write_unversioned(OpResult::error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "body_too_large",
                "request body exceeds limit",
                None,
            )));
        };
        bytes.to_vec()
    } else {
        Vec::new()
    };
    let Ok(body_str) = std::str::from_utf8(&raw) else {
        return Err(write_unversioned(OpResult::error(
            StatusCode::UNAUTHORIZED,
            "agent_session_invalid_signature",
            "invalid agent session event signature",
            None,
        )));
    };
    let now = Utc::now();
    let sig_header = headers
        .get(SIGNATURE_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !verify_hook_signature(
        sig_header,
        &principal.hook_signing_key(),
        body_str,
        now.timestamp(),
    ) {
        return Err(write_unversioned(OpResult::error(
            StatusCode::UNAUTHORIZED,
            "agent_session_invalid_signature",
            "invalid agent session event signature",
            None,
        )));
    }
    Ok((principal, raw, now))
}

async fn can_user_decide_gates(
    resolver: &AuthResolver,
    principal: &AgentPrincipal,
    user_id: &str,
) -> Result<bool, sqlx::Error> {
    if user_id.is_empty() || user_id.contains('@') || user_id.chars().any(char::is_control) {
        return Ok(false);
    }
    let pool = resolver.pool();
    if user_id == principal.created_by && agent_creator_excluded(pool, &principal.org_id).await {
        return Ok(false);
    }
    let Some(membership) = db_auth::get_org_membership(pool, &principal.org_id, user_id).await?
    else {
        return Ok(false);
    };
    let Some(role) = resolver
        .resolve_role_from_membership(&principal.org_id, &membership.role, Mode::Supabase)
        .await?
    else {
        return Ok(false);
    };
    if role.inherits_from < Role::Editor {
        return Ok(false);
    }
    let perms = resolver
        .effective_permissions(&principal.org_id, Some(&role))
        .await?;
    Ok(perms.contains("agents.write"))
}

async fn resolve_gate_people(
    resolver: &AuthResolver,
    principal: &AgentPrincipal,
) -> Result<(Option<String>, Option<String>), sqlx::Error> {
    let Some(first) = principal.gate_assignee.as_deref().filter(|s| !s.is_empty()) else {
        return Ok((None, None));
    };
    let mut people = Vec::with_capacity(2);
    for candidate in [
        Some(first),
        principal
            .gate_escalate_to
            .as_deref()
            .filter(|s| !s.is_empty()),
    ]
    .into_iter()
    .flatten()
    {
        if can_user_decide_gates(resolver, principal, candidate).await? {
            people.push(candidate.to_owned());
        }
    }
    let assignee = people.first().cloned();
    let escalate_to = people.get(1).cloned();
    Ok((assignee, escalate_to))
}

struct GateState {
    reply: GateReply,
    expires_at: DateTime<Utc>,
    assignee: Option<String>,
    escalate_to: Option<String>,
    escalate_at: Option<DateTime<Utc>>,
}

impl GateState {
    fn escalation_due(&self, now: DateTime<Utc>) -> bool {
        self.reply.decision == DECISION_PENDING && self.escalate_at.is_some_and(|at| now >= at)
    }
}

enum GateError {
    NotGated,
    ContentRefused,
    NotFound,
    Internal,
}

fn gate_reply_from_row(row: &AgentGateRow, now: DateTime<Utc>) -> GateReply {
    GateReply {
        gate_id: row.id.clone(),
        decision: live_gate_decision(&row.status, row.expires_at, row.decided_at, now).to_owned(),
        reason: row.reason.clone().unwrap_or_default(),
    }
}

async fn read_gate(
    pool: &PgPool,
    principal: &AgentPrincipal,
    gate_id: &str,
    now: DateTime<Utc>,
) -> Result<GateState, GateError> {
    let mut row = match db_as::get_agent_gate_for_client(
        pool,
        &principal.org_id,
        &principal.client_id,
        gate_id,
    )
    .await
    {
        Ok(Some(r)) => r,
        Ok(None) => return Err(GateError::NotFound),
        Err(_) => return Err(GateError::Internal),
    };
    if row.status == "pending" && now >= row.expires_at {
        db_as::expire_agent_gate(pool, &principal.org_id, &principal.client_id, gate_id, now)
            .await
            .map_err(|_| GateError::Internal)?;
        row = match db_as::get_agent_gate_for_client(
            pool,
            &principal.org_id,
            &principal.client_id,
            gate_id,
        )
        .await
        {
            Ok(Some(r)) => r,
            Ok(None) => return Err(GateError::NotFound),
            Err(_) => return Err(GateError::Internal),
        };
    }
    let escalate_at = if row.escalated_at.is_none() {
        row.escalate_at
    } else {
        None
    };
    Ok(GateState {
        reply: GateReply {
            gate_id: row.id,
            decision: live_gate_decision(&row.status, row.expires_at, row.decided_at, now)
                .to_owned(),
            reason: row.reason.unwrap_or_default(),
        },
        expires_at: row.expires_at,
        assignee: row.assignee,
        escalate_to: row.escalate_to,
        escalate_at,
    })
}

async fn open_gate(
    resolver: &AuthResolver,
    principal: &AgentPrincipal,
    req: &GateRequest,
    now: DateTime<Utc>,
) -> Result<GateReply, GateError> {
    if !gate_matches(&principal.gate_tools, &req.tool) {
        return Err(GateError::NotGated);
    }
    if req.content.is_some() && !principal.capture_content {
        return Err(GateError::ContentRefused);
    }
    let pool = resolver.pool();
    let mut tx = pool.begin().await.map_err(|_| GateError::Internal)?;

    let Some(session_id) = db_as::get_agent_session_by_external_tx(
        &mut tx,
        &principal.org_id,
        &principal.client_id,
        &req.session_id,
    )
    .await
    .map_err(|_| GateError::Internal)?
    else {
        return Err(GateError::NotFound);
    };

    if let Some(existing) = db_as::get_agent_gate_by_call_tx(&mut tx, &session_id, &req.tool_use_id)
        .await
        .map_err(|_| GateError::Internal)?
    {
        tx.commit().await.map_err(|_| GateError::Internal)?;
        if existing.tool != req.tool
            || existing.mcp_server.as_deref().unwrap_or("") != req.mcp_server
        {
            return Ok(GateReply {
                gate_id: String::new(),
                decision: DECISION_ASK.to_owned(),
                reason: String::new(),
            });
        }
        return read_gate(pool, principal, &existing.id, now)
            .await
            .map(|g| g.reply);
    }

    db_as::lock_agent_client_sessions_tx(&mut tx, &principal.client_id)
        .await
        .map_err(|_| GateError::Internal)?;
    db_as::expire_agent_gates_for_client_tx(&mut tx, &principal.client_id, now)
        .await
        .map_err(|_| GateError::Internal)?;
    let open = db_as::count_pending_agent_gates_tx(&mut tx, &principal.client_id)
        .await
        .map_err(|_| GateError::Internal)?;
    if open >= MAX_OPEN_GATES_PER_CLIENT {
        tx.commit().await.map_err(|_| GateError::Internal)?;
        return Ok(GateReply {
            gate_id: String::new(),
            decision: DECISION_ASK.to_owned(),
            reason: String::new(),
        });
    }

    let content_json: Option<String> = req.content.as_ref().and_then(|c| {
        let scrubbed = scrub_semantic_value(json!({ "input": c.input }));
        let raw = safe_persist_payload(&scrubbed, &[], None);
        (raw.len() <= MAX_GATE_CONTENT_BYTES).then_some(raw)
    });

    let (assignee, escalate_to) = resolve_gate_people(resolver, principal)
        .await
        .map_err(|_| GateError::Internal)?;
    let escalate_at = escalate_to.as_ref().map(|_| {
        let after = i64::from(principal.gate_escalate_after_seconds.unwrap_or(60));
        now + ChronoDuration::seconds(escalation_delay_secs(after, req.wait_seconds))
    });
    let expires_at = now + ChronoDuration::seconds(gate_ttl_secs(req.wait_seconds));
    let gate_id = Uuid::new_v4().to_string();

    let inserted = db_as::insert_agent_gate_tx(
        &mut tx,
        &gate_id,
        &principal.org_id,
        &principal.client_id,
        &session_id,
        &req.tool_use_id,
        &req.tool,
        (!req.mcp_server.is_empty()).then_some(req.mcp_server.as_str()),
        (!req.agent_id.is_empty()).then_some(req.agent_id.as_str()),
        content_json.as_deref(),
        expires_at,
        assignee.as_deref(),
        escalate_to.as_deref(),
        escalate_at,
    )
    .await
    .map_err(|_| GateError::Internal)?;

    let Some(gate) = inserted else {
        let existing = db_as::get_agent_gate_by_call_tx(&mut tx, &session_id, &req.tool_use_id)
            .await
            .map_err(|_| GateError::Internal)?
            .ok_or(GateError::Internal)?;
        tx.commit().await.map_err(|_| GateError::Internal)?;
        if existing.tool != req.tool
            || existing.mcp_server.as_deref().unwrap_or("") != req.mcp_server
        {
            return Ok(GateReply {
                gate_id: String::new(),
                decision: DECISION_ASK.to_owned(),
                reason: String::new(),
            });
        }
        return read_gate(pool, principal, &existing.id, now)
            .await
            .map(|g| g.reply);
    };

    tx.commit().await.map_err(|_| GateError::Internal)?;
    {
        let pool_c = pool.clone();
        let org_c = principal.org_id.clone();
        let mut alert_payload = Map::new();
        alert_payload.insert("dedupeKey".to_owned(), json!(format!("gate:{}", gate.id)));
        alert_payload.insert("gateId".to_owned(), json!(gate.id));
        alert_payload.insert("sessionId".to_owned(), json!(gate.session_id));
        alert_payload.insert("tool".to_owned(), json!(gate.tool));
        alert_payload.insert("expiresAt".to_owned(), json!(gate.expires_at.to_rfc3339()));
        if let Some(ref a) = gate.assignee {
            alert_payload.insert("assigneeUserId".to_owned(), json!(a));
        }
        tokio::spawn(async move {
            crate::alerts::dispatch_alert(
                &pool_c,
                None,
                &org_c,
                "agent_gate.opened",
                alert_payload,
            )
            .await;
        });
    }
    Ok(gate_reply_from_row(&gate, now))
}

async fn escalate_gate_once(
    resolver: &AuthResolver,
    principal: &AgentPrincipal,
    gate: &GateState,
    now: DateTime<Utc>,
) -> Result<bool, sqlx::Error> {
    let Some(target) = gate.escalate_to.as_deref().filter(|s| !s.is_empty()) else {
        return Ok(false);
    };
    if !can_user_decide_gates(resolver, principal, target).await? {
        return Ok(false);
    }
    let pool = resolver.pool();
    let mut tx = pool.begin().await?;
    let Some(row) = db_as::escalate_agent_gate_tx(
        &mut tx,
        &principal.org_id,
        &principal.client_id,
        &gate.reply.gate_id,
        now,
    )
    .await?
    else {
        return Ok(false);
    };
    let audit_id = Uuid::new_v4().to_string();
    let meta = json!({
        "tool": row.tool,
        "sessionId": row.session_id,
        "agentClientId": row.agent_client_id,
        "from": gate.assignee.as_deref().unwrap_or(""),
        "to": row.assignee.as_deref().unwrap_or(""),
    });
    insert_audit_log_row_tx(
        &mut tx,
        NewAuditLog {
            id: &audit_id,
            org_id: &principal.org_id,
            user_id: Some("system"),
            action: "agent_gate.escalated",
            target_type: Some("agent_gate"),
            target_id: Some(&row.id),
            metadata: &meta,
        },
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}

fn gate_error_response(err: GateError) -> Response<Body> {
    match err {
        GateError::NotGated => write_unversioned(OpResult::error(
            StatusCode::CONFLICT,
            "agent_gate_not_gated",
            "this tool is not in the agent client's gateTools",
            None,
        )),
        GateError::ContentRefused => write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "agent_gate_content_refused",
            "this agent client does not capture content",
            None,
        )),
        GateError::NotFound => write_unversioned(OpResult::error(
            StatusCode::NOT_FOUND,
            "agent_gate_not_found",
            "gate or session not found",
            None,
        )),
        GateError::Internal => write_unversioned(OpResult::internal_error()),
    }
}

pub async fn post_agent_session_gates(
    State(state): State<AppState>,
    Extension(_req_id): Extension<RequestId>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let (principal, raw, now) = match admit_agent_request(
        &state,
        &uri,
        &headers,
        peer.map(|Extension(c)| c.0),
        body,
        MAX_GATE_BODY_BYTES,
    )
    .await
    {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let req = match parse_gate_request(&raw) {
        Ok(r) => r,
        Err(msg) => {
            return write_unversioned(OpResult::error(
                StatusCode::BAD_REQUEST,
                "agent_gate_invalid_request",
                msg,
                None,
            ));
        }
    };
    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    match open_gate(resolver, &principal, &req, now).await {
        Ok(reply) => write_unversioned(OpResult::ok(&reply)),
        Err(err) => gate_error_response(err),
    }
}

pub async fn get_agent_session_gate_decision(
    State(state): State<AppState>,
    Extension(_req_id): Extension<RequestId>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    Path(gate_id): Path<String>,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let (principal, _, _) = match admit_agent_request(
        &state,
        &uri,
        &headers,
        peer.map(|Extension(c)| c.0),
        Body::empty(),
        0,
    )
    .await
    {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    let pool = resolver.pool();
    let pairs = query_pairs(&uri);
    let requested_wait = query_first(&pairs, "wait")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0)
        .clamp(0, MAX_GATE_WAIT_SECONDS);

    let mut slot_guard = if requested_wait > 0 {
        PollSlotGuard::try_acquire(&principal.client_id)
    } else {
        None
    };
    let wait_secs = if slot_guard.is_some() {
        requested_wait
    } else {
        0
    };

    let deadline = tokio::time::Instant::now() + Duration::from_secs(wait_secs as u64);
    let mut shutdown_rx = state.shutdown_rx.clone();
    let mut may_escalate = true;

    loop {
        let now = Utc::now();
        let gate = match read_gate(pool, &principal, &gate_id, now).await {
            Ok(g) => g,
            Err(err) => return gate_error_response(err),
        };
        if may_escalate && gate.escalation_due(now) {
            may_escalate = false;
            if let Ok(true) = escalate_gate_once(resolver, &principal, &gate, now).await {
                if let Some(ref mut g) = slot_guard {
                    g.release_now();
                }
                return write_unversioned(OpResult::ok(&gate.reply));
            }
        }
        let now_inst = tokio::time::Instant::now();
        if gate.reply.decision != DECISION_PENDING || now_inst >= deadline {
            return write_unversioned(OpResult::ok(&gate.reply));
        }

        let mut sleep_dur = (deadline - now_inst).min(Duration::from_secs(1));
        if let Ok(exp_dur) = (gate.expires_at - now).to_std() {
            sleep_dur = sleep_dur.min(exp_dur);
        }
        if may_escalate
            && let Some(esc_at) = gate.escalate_at
            && let Ok(esc_dur) = (esc_at - now).to_std()
        {
            sleep_dur = sleep_dur.min(esc_dur);
        }
        if sleep_dur.is_zero() {
            sleep_dur = Duration::from_millis(50);
        }

        tokio::select! {
            _ = tokio::time::sleep(sleep_dur) => {}
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    return write_unversioned(OpResult::ok(&gate.reply));
                }
            }
        }
    }
}
