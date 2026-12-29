use std::collections::HashSet;
use std::time::Duration;

use axum::body::{to_bytes, Body};
use axum::extract::{Extension, State};
use axum::http::{header, HeaderMap, Response, StatusCode, Uri};
use chrono::{Duration as ChronoDuration, Utc};
use janusly_core::agentclient::{
    ceiling_permissions, gate_matches, is_well_formed_token, parse_capabilities, token_digest,
    Capability,
};
use janusly_core::hookwire::{
    is_closing_event, parse_hook_event, signing_key_from_digest, verify_hook_signature,
    HookEvent, MAX_HOOK_BODY_BYTES, SIGNATURE_HEADER, TYPE_SESSION_ENDED, TYPE_TOOL_REQUESTED,
};
use janusly_core::rbac::Mode;
use janusly_db::agent_sessions::{
    self as db_as, AgentClientAuthRow, NewAgentSessionEvent, ProjectAgentSessionParams,
};
use janusly_db::credentials::{insert_audit_log_row, NewAuditLog};
use serde_json::{json, Map, Value};
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::AuthResolver;
use crate::ratelimit::RateLimitOptions;
use crate::response::{write_unversioned, OpResult};
use crate::{AppState, RequestId};

const SYSTEM_ORG_ID: &str = "system";
const MAX_LIVE_SESSIONS_PER_CLIENT: i32 = 50;
const MAX_EVENTS_PER_SESSION: i32 = 5000;
const CLOSING_SLACK: i32 = 50;
const MAX_STORED_PER_SESSION: i32 = MAX_EVENTS_PER_SESSION + CLOSING_SLACK;
const IDLE_AFTER_MINUTES: i64 = 30;
const STALE_AFTER_HOURS: i64 = 1;

const QUERY_CREDENTIAL_NAMES: &[&str] = &[
    "token",
    "access_token",
    "api_key",
    "apikey",
    "key",
    "bearer",
    "authorization",
    "auth",
    "secret",
];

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

fn token_in_query(uri: &Uri) -> bool {
    let Some(raw) = uri.query() else {
        return false;
    };
    if raw.contains("jly_agent_") {
        return true;
    }
    for (k, v) in url::form_urlencoded::parse(raw.as_bytes()) {
        if QUERY_CREDENTIAL_NAMES.contains(&k.to_ascii_lowercase().as_str())
            || v.contains("jly_agent_")
        {
            return true;
        }
    }
    false
}

fn guard_agent_http(headers: &HeaderMap, uri: &Uri) -> Option<Response<Body>> {
    if token_in_query(uri) {
        return Some(plain_text_error(
            StatusCode::BAD_REQUEST,
            "credentials belong in the Authorization header, never in the URL",
            None,
        ));
    }
    if std::env::var("JANUSLY_ENV")
        .map(|v| v.trim().eq_ignore_ascii_case("production"))
        .unwrap_or(false)
    {
        for val in headers.get_all("x-forwarded-proto") {
            if let Ok(s) = val.to_str()
                && s.split(',').any(|p| p.trim().eq_ignore_ascii_case("http"))
            {
                return Some(plain_text_error(
                    StatusCode::FORBIDDEN,
                    "agent endpoints require https",
                    None,
                ));
            }
        }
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

fn client_address(headers: &HeaderMap) -> String {
    if let Some(xff) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok())
        && let Some(first) = xff.split(',').next().map(str::trim)
        && !first.is_empty()
    {
        return first.to_owned();
    }
    if let Some(real) = headers.get("x-real-ip").and_then(|v| v.to_str().ok())
        && !real.trim().is_empty()
    {
        return real.trim().to_owned();
    }
    "unknown".to_owned()
}

struct AgentPrincipal {
    client_id: String,
    org_id: String,
    capabilities: Vec<Capability>,
    gate_tools: Vec<String>,
    capture_content: bool,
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
        capabilities,
        gate_tools: row.gate_tools,
        capture_content: row.capture_content,
        token_digest: row.token_digest,
    })
}

async fn authenticate_agent(
    state: &AppState,
    headers: &HeaderMap,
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
            let addr = client_address(headers);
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
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    if let Some(resp) = guard_agent_http(&headers, &uri) {
        return resp;
    }
    let principal = match authenticate_agent(&state, &headers).await {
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
                data.insert("captureContent".to_owned(), json!(principal.capture_content));
            }
            write_unversioned(OpResult::ok_status(status, &Value::Object(data)))
        }
    }
}
