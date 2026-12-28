use std::net::SocketAddr;
use std::time::Duration;

use axum::body::{to_bytes, Body};
use axum::extract::{ConnectInfo, Extension, Path, State};
use axum::http::header::{self, HeaderValue};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use chrono::{DateTime, Duration as ChronoDuration, SecondsFormat, Utc};
use janusly_core::agentclient::{
    generate_token, missing_permissions, parse_capabilities, Capability, DEFAULT_EXPIRY_DAYS,
    DEFAULT_RATE_PER_MINUTE, MAX_EXPIRY_DAYS, MAX_SCOPE_TAGS, MAX_SCOPE_WORKFLOW_IDS,
};
use janusly_core::oauth::{
    self, ACCESS_TTL_SECS, CODE_PREFIX, CODE_REUSE_ACTION, CODE_TTL_SECS, EVICTION_MIN_AGE_SECS,
    MAX_FORM_BYTES, MAX_PENDING_PER_CLIENT, MAX_PENDING_REQUESTS, MAX_UNUSED_CLIENTS,
    REFRESH_PREFIX, REFRESH_REUSE_ACTION, REQUEST_TTL_SECS, RETRY_GRACE_SECS,
};
use janusly_core::rbac::Role;
use janusly_db::agent_clients::{create_agent_client_tx, NewAgentClient};
use janusly_db::credentials::{insert_audit_log_row, NewAuditLog};
use janusly_db::oauth as db_oauth;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sqlx::{PgPool, Postgres, Transaction};
use url::Url;
use uuid::Uuid;

use crate::auth::{AuthContext, RouteGate};
use crate::ratelimit::RateLimitOptions;
use crate::response::{write_unversioned, OpResult};
use crate::routes::agent_clients::{
    compute_expiry, creator_permissions, input_err, is_person_mode, sanitize_scope_values,
};
use crate::routes::status_page::client_address;
use crate::routes::{authenticate_and_gate, query_first, query_pairs};
use crate::{AppState, RequestId};

const OAUTH_CONSENT_GATE: RouteGate = RouteGate {
    role: Some(Role::Editor),
    permission: Some("agents.write"),
};

const REGISTER_LIMIT: RateLimitOptions<'static> = RateLimitOptions {
    name: "oauth.register",
    max: 10,
    window: Duration::from_secs(3600),
};
const AUTHORIZE_LIMIT: RateLimitOptions<'static> = RateLimitOptions {
    name: "oauth.authorize",
    max: 30,
    window: Duration::from_secs(60),
};
const TOKEN_LIMIT: RateLimitOptions<'static> = RateLimitOptions {
    name: "oauth.token",
    max: 60,
    window: Duration::from_secs(60),
};

fn current_issuer() -> String {
    oauth::resolve_oauth_issuer_from_env().unwrap_or_default()
}

fn json_response<T: Serialize>(status: StatusCode, body: &T) -> Response<Body> {
    let mut bytes = serde_json::to_vec(body).unwrap_or_else(|_| b"{}".to_vec());
    bytes.push(b'\n');
    let mut resp = Response::new(Body::from(bytes));
    *resp.status_mut() = status;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    resp
}

fn oauth_error(status: StatusCode, code: &str, description: &str) -> Response<Body> {
    let mut resp = json_response(
        status,
        &json!({ "error": code, "error_description": description }),
    );
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

fn with_no_store(mut resp: Response<Body>) -> Response<Body> {
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

fn redirect_found(target: &str) -> Response<Body> {
    let mut resp = Response::new(Body::empty());
    *resp.status_mut() = StatusCode::FOUND;
    if let Ok(loc) = HeaderValue::from_str(target) {
        resp.headers_mut().insert(header::LOCATION, loc);
    }
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("frame-ancestors 'none'"),
    );
    resp
}

async fn check_limit(
    state: &AppState,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
    opts: RateLimitOptions<'static>,
) -> Option<Response<Body>> {
    let limiter = state.limiter.as_ref()?;
    let addr = client_address(headers, peer);
    let key = format!("ip:{}", oauth::address_bucket(&addr));
    match limiter.enforce(&key, opts).await {
        Ok(()) => None,
        Err(limit) => {
            let mut resp = oauth_error(
                StatusCode::TOO_MANY_REQUESTS,
                "temporarily_unavailable",
                "too many requests; retry later",
            );
            if let Ok(val) = HeaderValue::from_str(&limit.retry_after_sec.to_string()) {
                resp.headers_mut().insert(header::RETRY_AFTER, val);
            }
            Some(resp)
        }
    }
}

/* ----------------------------- public routes ----------------------------- */

pub async fn resource_metadata() -> Response<Body> {
    let issuer = current_issuer();
    json_response(
        StatusCode::OK,
        &json!({
            "resource": oauth::resource_url(&issuer),
            "authorization_servers": [issuer],
            "scopes_supported": oauth::scope_names(),
            "bearer_methods_supported": ["header"],
            "resource_name": "Janusly",
        }),
    )
}

pub async fn server_metadata() -> Response<Body> {
    let issuer = current_issuer();
    json_response(
        StatusCode::OK,
        &json!({
            "issuer": issuer,
            "authorization_endpoint": format!("{issuer}/oauth/authorize"),
            "token_endpoint": format!("{issuer}/oauth/token"),
            "registration_endpoint": format!("{issuer}/oauth/register"),
            "scopes_supported": oauth::scope_names(),
            "response_types_supported": ["code"],
            "grant_types_supported": ["authorization_code", "refresh_token"],
            "code_challenge_methods_supported": ["S256"],
            "token_endpoint_auth_methods_supported": ["none"],
            "authorization_response_iss_parameter_supported": true,
        }),
    )
}

pub async fn register(
    State(state): State<AppState>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let peer_addr = peer.map(|Extension(c)| c.0);
    if let Some(resp) = check_limit(&state, &headers, peer_addr, REGISTER_LIMIT).await {
        return resp;
    }
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return oauth_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            "registration failed",
        );
    };

    #[derive(Deserialize)]
    struct RegistrationBody {
        #[serde(default)]
        client_name: Option<String>,
        #[serde(default)]
        redirect_uris: Option<Vec<String>>,
        #[serde(default)]
        grant_types: Option<Vec<String>>,
        #[serde(default)]
        token_endpoint_auth_method: Option<String>,
    }

    let Ok(bytes) = to_bytes(body, MAX_FORM_BYTES).await else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_client_metadata",
            "the registration is not valid JSON under 8 KB",
        );
    };
    let Ok(parsed) = serde_json::from_slice::<RegistrationBody>(&bytes) else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_client_metadata",
            "the registration is not valid JSON under 8 KB",
        );
    };

    let redirect_uris = parsed.redirect_uris.unwrap_or_default();
    if redirect_uris.is_empty() || redirect_uris.len() > 5 {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_redirect_uri",
            "register between 1 and 5 redirect_uris",
        );
    }
    for redirect in &redirect_uris {
        if !oauth::valid_redirect(redirect) {
            return oauth_error(
                StatusCode::BAD_REQUEST,
                "invalid_redirect_uri",
                "a redirect_uri must be https, or http on a loopback address, without fragment or credentials",
            );
        }
    }
    if let Some(ref method) = parsed.token_endpoint_auth_method
        && !method.is_empty()
        && method != "none"
    {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_client_metadata",
            "only public clients are supported: token_endpoint_auth_method must be none",
        );
    }
    for grant in parsed.grant_types.unwrap_or_default() {
        if grant != "authorization_code" && grant != "refresh_token" {
            return oauth_error(
                StatusCode::BAD_REQUEST,
                "invalid_client_metadata",
                "grant_types may be authorization_code and refresh_token",
            );
        }
    }

    let Ok(unused) = db_oauth::count_unused_oauth_clients(pool).await else {
        return oauth_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            "registration failed",
        );
    };
    if unused >= MAX_UNUSED_CLIENTS {
        let now = Utc::now();
        let settled_before = now - ChronoDuration::seconds(EVICTION_MIN_AGE_SECS);
        match db_oauth::evict_oldest_unused_oauth_client(pool, settled_before, now).await {
            Ok(evicted) if evicted > 0 => {}
            _ => {
                return oauth_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "temporarily_unavailable",
                    "too many new registrations; retry in a few minutes",
                );
            }
        }
    }

    let id = format!("oc_{}", Uuid::new_v4());
    let name = oauth::sanitize_client_name(parsed.client_name.as_deref().unwrap_or(""));
    let registered_from = client_address(&headers, peer_addr);
    let Ok(client) =
        db_oauth::insert_oauth_client(pool, &id, &name, &redirect_uris, &registered_from).await
    else {
        return oauth_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            "registration failed",
        );
    };

    with_no_store(json_response(
        StatusCode::CREATED,
        &json!({
            "client_id": client.id,
            "client_id_issued_at": client.created_at.timestamp(),
            "client_name": client.client_name,
            "redirect_uris": client.redirect_uris,
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "token_endpoint_auth_method": "none",
        }),
    ))
}

pub async fn authorize(
    State(state): State<AppState>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let peer_addr = peer.map(|Extension(c)| c.0);
    if let Some(mut resp) = check_limit(&state, &headers, peer_addr, AUTHORIZE_LIMIT).await {
        resp.headers_mut().insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("frame-ancestors 'none'"),
        );
        return resp;
    }
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return oauth_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            "the request could not be stored",
        );
    };

    let issuer = current_issuer();
    let pairs = query_pairs(&uri);
    let client_id = query_first(&pairs, "client_id").unwrap_or("");
    let redirect = query_first(&pairs, "redirect_uri").unwrap_or("");

    let client = match db_oauth::get_oauth_client(pool, client_id).await {
        Ok(Some(c)) if oauth::redirect_usable(&c.redirect_uris, redirect) => c,
        _ => {
            let mut resp = Response::new(Body::from(
                "This authorization link is not valid: unknown client or redirect address.\n",
            ));
            *resp.status_mut() = StatusCode::BAD_REQUEST;
            resp.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/plain; charset=utf-8"),
            );
            resp.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            resp.headers_mut().insert(
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static("frame-ancestors 'none'"),
            );
            return resp;
        }
    };

    let raw_state = query_first(&pairs, "state").unwrap_or("");
    let state_param = if raw_state.len() > 512 { "" } else { raw_state };
    let fail = |code: &str, description: &str| {
        let target = oauth::redirect_with(
            redirect,
            &[
                ("error", code),
                ("error_description", description),
                ("iss", &issuer),
                ("state", state_param),
            ],
        );
        redirect_found(&target)
    };

    let response_type = query_first(&pairs, "response_type").unwrap_or("");
    let challenge_method = query_first(&pairs, "code_challenge_method").unwrap_or("");
    let challenge = query_first(&pairs, "code_challenge").unwrap_or("");
    let resource = query_first(&pairs, "resource").unwrap_or("");
    let scope_raw = query_first(&pairs, "scope").unwrap_or("");
    let expected_resource = oauth::resource_url(&issuer);

    if state_param.is_empty() {
        return fail("invalid_request", "state is required, at most 512 characters");
    }
    if response_type != "code" {
        return fail("unsupported_response_type", "response_type must be code");
    }
    if challenge_method != "S256" || !oauth::valid_challenge(challenge) {
        return fail(
            "invalid_request",
            "PKCE with code_challenge_method S256 is required",
        );
    }
    if !resource.is_empty() && resource != expected_resource {
        return fail(
            "invalid_target",
            "resource must be this server's MCP endpoint",
        );
    }
    let Some(scopes) = oauth::parse_scopes(scope_raw) else {
        return fail("invalid_scope", "unknown scope");
    };

    let Ok(mut tx) = pool.begin().await else {
        return fail("server_error", "the request could not be stored");
    };
    let lock_key = format!("oauth_authorize:{}", client.id);
    if db_oauth::advisory_xact_lock(&mut tx, &lock_key)
        .await
        .is_err()
    {
        return fail("server_error", "the request could not be stored");
    }
    let now = Utc::now();
    match db_oauth::count_pending_oauth_requests_tx(&mut tx, &client.id, now).await {
        Ok(pending) if pending < MAX_PENDING_PER_CLIENT => {}
        _ => {
            return fail(
                "temporarily_unavailable",
                "too many pending requests for this client; retry later",
            );
        }
    }
    let Ok(mut total) = db_oauth::count_all_pending_oauth_requests_tx(&mut tx).await else {
        return fail("server_error", "the request could not be stored");
    };
    if total >= MAX_PENDING_REQUESTS {
        if db_oauth::advisory_xact_lock(&mut tx, "oauth_authorize_global_evict")
            .await
            .is_err()
        {
            return fail("server_error", "the request could not be stored");
        }
        let Ok(rechecked) = db_oauth::count_all_pending_oauth_requests_tx(&mut tx).await else {
            return fail("server_error", "the request could not be stored");
        };
        total = rechecked;
        if total >= MAX_PENDING_REQUESTS
            && db_oauth::evict_oldest_pending_oauth_request_tx(&mut tx)
                .await
                .is_err()
        {
            return fail("server_error", "the request could not be stored");
        }
    }

    let req_id = Uuid::new_v4().to_string();
    let expires_at = now + ChronoDuration::seconds(REQUEST_TTL_SECS);
    let Ok(inserted) = db_oauth::insert_oauth_request_tx(
        &mut tx,
        &req_id,
        &client.id,
        redirect,
        challenge,
        &scopes,
        state_param,
        &expected_resource,
        expires_at,
    )
    .await
    else {
        return fail("server_error", "the request could not be stored");
    };
    if tx.commit().await.is_err() {
        return fail("server_error", "the request could not be stored");
    }

    let encoded_id: String =
        url::form_urlencoded::byte_serialize(inserted.id.as_bytes()).collect();
    let target = format!("{issuer}/?oauth_request={encoded_id}#/operations/agents");
    redirect_found(&target)
}

#[derive(Serialize)]
struct TokenReply {
    access_token: String,
    token_type: &'static str,
    expires_in: i64,
    refresh_token: String,
    scope: String,
}

enum TokenError {
    InvalidGrant,
    Internal(String),
}

pub async fn token(
    State(state): State<AppState>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let peer_addr = peer.map(|Extension(c)| c.0);
    if let Some(resp) = check_limit(&state, &headers, peer_addr, TOKEN_LIMIT).await {
        return resp;
    }
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return oauth_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            "the token could not be issued",
        );
    };

    let Ok(bytes) = to_bytes(body, MAX_FORM_BYTES).await else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "the token request is not a valid form",
        );
    };
    let form: Vec<(String, String)> = url::form_urlencoded::parse(&bytes)
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let grant_type = query_first(&form, "grant_type").unwrap_or("");
    let addr = client_address(&headers, peer_addr);

    let outcome = match grant_type {
        "authorization_code" => exchange_code(pool, &form, &addr).await,
        "refresh_token" => refresh_token(pool, &form, &addr).await,
        _ => {
            return oauth_error(
                StatusCode::BAD_REQUEST,
                "unsupported_grant_type",
                "grant_type must be authorization_code or refresh_token",
            );
        }
    };

    match outcome {
        Ok(reply) => {
            let mut resp = json_response(StatusCode::OK, &reply);
            resp.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            resp.headers_mut()
                .insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
            resp
        }
        Err(TokenError::InvalidGrant) => oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_grant",
            "the code or refresh token is invalid, expired or already used",
        ),
        Err(TokenError::Internal(err)) => {
            tracing::error!(error = %err, "oauth token failed");
            oauth_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "the token could not be issued",
            )
        }
    }
}

async fn exchange_code(
    pool: &PgPool,
    form: &[(String, String)],
    addr: &str,
) -> Result<TokenReply, TokenError> {
    let now = Utc::now();
    let code = query_first(form, "code").unwrap_or("");
    if !code.starts_with(CODE_PREFIX) {
        return Err(TokenError::InvalidGrant);
    }

    let mut tx = pool
        .begin()
        .await
        .map_err(|e| TokenError::Internal(e.to_string()))?;
    let Some(request) = db_oauth::lock_oauth_request_by_code_tx(&mut tx, &oauth::digest(code))
        .await
        .map_err(|e| TokenError::Internal(e.to_string()))?
    else {
        return Err(TokenError::InvalidGrant);
    };

    let client_id = query_first(form, "client_id").unwrap_or("");
    let redirect_uri = query_first(form, "redirect_uri").unwrap_or("");
    let verifier = query_first(form, "code_verifier").unwrap_or("");

    if let Some(used_at) = request.code_used_at {
        let same_caller = client_id == request.oauth_client_id
            && redirect_uri == request.redirect_uri
            && oauth::pkce_matches(verifier, &request.code_challenge);
        if same_caller && (now - used_at) <= ChronoDuration::seconds(RETRY_GRACE_SECS) {
            return Err(TokenError::InvalidGrant);
        }
        let org_id = request.org_id.as_deref().unwrap_or("");
        let agent_id = request.agent_client_id.as_deref().unwrap_or("");
        end_grant(pool, &mut tx, org_id, agent_id, CODE_REUSE_ACTION, addr).await?;
        tx.commit()
            .await
            .map_err(|e| TokenError::Internal(e.to_string()))?;
        return Err(TokenError::InvalidGrant);
    }

    let resource = query_first(form, "resource").unwrap_or("");
    let valid_expiry = request.code_expires_at.is_some_and(|exp| now < exp);
    if !valid_expiry
        || client_id != request.oauth_client_id
        || redirect_uri != request.redirect_uri
        || !oauth::valid_redirect(&request.redirect_uri)
        || (!resource.is_empty() && resource != request.resource)
        || !oauth::pkce_matches(verifier, &request.code_challenge)
    {
        return Err(TokenError::InvalidGrant);
    }

    db_oauth::mark_oauth_code_used_tx(&mut tx, &request.id, now)
        .await
        .map_err(|e| TokenError::Internal(e.to_string()))?;
    let agent_id = request.agent_client_id.as_deref().unwrap_or("");
    let reply = issue_tokens(&mut tx, agent_id, &request.oauth_client_id, now).await?;
    db_oauth::touch_oauth_client_tx(&mut tx, &request.oauth_client_id)
        .await
        .map_err(|e| TokenError::Internal(e.to_string()))?;
    tx.commit()
        .await
        .map_err(|e| TokenError::Internal(e.to_string()))?;
    Ok(reply)
}

async fn refresh_token(
    pool: &PgPool,
    form: &[(String, String)],
    addr: &str,
) -> Result<TokenReply, TokenError> {
    let presented = query_first(form, "refresh_token").unwrap_or("");
    if !presented.starts_with(REFRESH_PREFIX) {
        return Err(TokenError::InvalidGrant);
    }

    let mut tx = pool
        .begin()
        .await
        .map_err(|e| TokenError::Internal(e.to_string()))?;
    let now = Utc::now();
    let presented_digest = oauth::digest(presented);
    let client_id = query_first(form, "client_id").unwrap_or("");

    let Some(client) = db_oauth::lock_agent_client_by_refresh_tx(&mut tx, &presented_digest)
        .await
        .map_err(|e| TokenError::Internal(e.to_string()))?
    else {
        let Some(rotated) = db_oauth::get_oauth_refresh_history_tx(&mut tx, &presented_digest)
            .await
            .map_err(|e| TokenError::Internal(e.to_string()))?
        else {
            return Err(TokenError::InvalidGrant);
        };
        if client_id == rotated.oauth_client_id
            && (now - rotated.rotated_at) <= ChronoDuration::seconds(RETRY_GRACE_SECS)
        {
            return Err(TokenError::InvalidGrant);
        }
        end_grant(
            pool,
            &mut tx,
            &rotated.org_id,
            &rotated.agent_client_id,
            REFRESH_REUSE_ACTION,
            addr,
        )
        .await?;
        tx.commit()
            .await
            .map_err(|e| TokenError::Internal(e.to_string()))?;
        return Err(TokenError::InvalidGrant);
    };

    if client_id.is_empty() || client.oauth_client_id.as_deref() != Some(client_id) {
        return Err(TokenError::InvalidGrant);
    }

    db_oauth::insert_oauth_refresh_history_tx(&mut tx, &presented_digest, &client.id, now)
        .await
        .map_err(|e| TokenError::Internal(e.to_string()))?;
    let reply = issue_tokens(&mut tx, &client.id, client_id, now).await?;
    tx.commit()
        .await
        .map_err(|e| TokenError::Internal(e.to_string()))?;
    Ok(reply)
}

async fn issue_tokens(
    tx: &mut Transaction<'_, Postgres>,
    agent_client_id: &str,
    oauth_client_id: &str,
    now: DateTime<Utc>,
) -> Result<TokenReply, TokenError> {
    let generated = generate_token();
    let (refresh, refresh_digest) = oauth::new_secret(REFRESH_PREFIX);
    let access_expires = now + ChronoDuration::seconds(ACCESS_TTL_SECS);
    let oauth_cid = (!oauth_client_id.is_empty()).then_some(oauth_client_id);

    let Some(client) = db_oauth::issue_oauth_tokens_tx(
        tx,
        agent_client_id,
        oauth_cid,
        &generated.digest,
        &generated.last4,
        access_expires,
        &refresh_digest,
        now,
    )
    .await
    .map_err(|e| TokenError::Internal(e.to_string()))?
    else {
        return Err(TokenError::InvalidGrant);
    };

    let remaining = (client.expires_at - now).num_seconds().max(0);
    let expires_in = ACCESS_TTL_SECS.min(remaining);
    Ok(TokenReply {
        access_token: generated.token,
        token_type: "Bearer",
        expires_in,
        refresh_token: refresh,
        scope: oauth::scope_string(&client.capabilities),
    })
}

async fn end_grant(
    pool: &PgPool,
    tx: &mut Transaction<'_, Postgres>,
    org_id: &str,
    agent_client_id: &str,
    action: &str,
    addr: &str,
) -> Result<(), TokenError> {
    let revoked = db_oauth::revoke_oauth_agent_client_tx(tx, agent_client_id, "oauth:replay")
        .await
        .map_err(|e| TokenError::Internal(e.to_string()))?;
    if revoked == 0 {
        return Ok(());
    }
    let audit_id = Uuid::new_v4().to_string();
    let meta = json!({ "clientAddress": addr });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id,
            user_id: Some("anonymous"),
            action,
            target_type: Some("agent_client"),
            target_id: Some(agent_client_id),
            metadata: &meta,
        },
    )
    .await;
    Ok(())
}

/* ----------------------------- consent routes ---------------------------- */

fn request_not_found() -> OpResult {
    OpResult::error(
        StatusCode::NOT_FOUND,
        "oauth_request_not_found",
        "this connection request does not exist or has expired",
        None,
    )
}

fn require_person(ctx: &AuthContext) -> Option<OpResult> {
    if !is_person_mode(ctx.mode) {
        return Some(OpResult::error(
            StatusCode::FORBIDDEN,
            "person_required",
            "only a signed-in person connects an agent",
            None,
        ));
    }
    None
}

pub async fn get_consent_request(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path(id_raw): Path<String>,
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
        OAUTH_CONSENT_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    with_no_store(write_unversioned(
        consent_view_core(&state, &ctx, &id_raw).await,
    ))
}

async fn consent_view_core(state: &AppState, ctx: &AuthContext, id_raw: &str) -> OpResult {
    if let Some(refused) = require_person(ctx) {
        return refused;
    }
    let Ok(parsed_id) = Uuid::parse_str(id_raw) else {
        return request_not_found();
    };
    let id = parsed_id.to_string();
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let pool = resolver.pool();

    let request = match db_oauth::get_pending_oauth_request(pool, &id, Utc::now()).await {
        Ok(Some(r)) => r,
        Ok(None) => return request_not_found(),
        Err(_) => return OpResult::internal_error(),
    };

    let held = match creator_permissions(resolver, &ctx.org_id, &ctx.user_id).await {
        Ok(h) => h,
        Err(_) => return OpResult::internal_error(),
    };

    let capabilities: Vec<Value> = request
        .scopes
        .iter()
        .map(|name| {
            let missing = Capability::parse(name)
                .map(|cap| missing_permissions(&[cap], held.as_ref()))
                .unwrap_or_default();
            json!({
                "capability": name,
                "grantable": held.is_some() && missing.is_empty(),
                "missingPermissions": missing,
            })
        })
        .collect();

    let parsed_redirect = Url::parse(&request.redirect_uri).ok();
    let redirect_host = parsed_redirect
        .as_ref()
        .and_then(oauth::url_host_with_port)
        .unwrap_or_default();
    let redirect_is_local = parsed_redirect
        .as_ref()
        .and_then(|u| u.host_str())
        .is_some_and(oauth::loopback_host);

    let org_name = match db_oauth::get_organization_name(pool, &ctx.org_id).await {
        Ok(Some(name)) => name,
        Ok(None) => String::new(),
        Err(_) => return OpResult::internal_error(),
    };

    OpResult::ok(&json!({
        "id": request.id,
        "clientName": request.client_name,
        "redirectHost": redirect_host,
        "redirectIsLocal": redirect_is_local,
        "organizationId": ctx.org_id,
        "organizationName": org_name,
        "capabilities": capabilities,
        "maxExpiresInDays": MAX_EXPIRY_DAYS,
        "defaultExpiresInDays": DEFAULT_EXPIRY_DAYS,
        "expiresAt": request.expires_at.to_rfc3339_opts(SecondsFormat::Secs, true),
    }))
}

pub async fn decide_consent_request(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path(id_raw): Path<String>,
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
        OAUTH_CONSENT_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    with_no_store(write_unversioned(
        decide_core(&state, &ctx, &id_raw, body).await,
    ))
}

async fn decide_core(state: &AppState, ctx: &AuthContext, id_raw: &str, body: Body) -> OpResult {
    if let Some(refused) = require_person(ctx) {
        return refused;
    }

    #[derive(Default, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct DecisionScope {
        #[serde(default)]
        workflow_ids: Option<Vec<String>>,
        #[serde(default)]
        tags: Option<Vec<String>>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct DecisionBody {
        #[serde(default)]
        approve: bool,
        #[serde(default)]
        capabilities: Option<Vec<String>>,
        #[serde(default)]
        scope: Option<DecisionScope>,
        #[serde(default)]
        expires_in_days: Option<i32>,
    }

    let Ok(bytes) = to_bytes(body, MAX_FORM_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_body",
            "request body is not a valid decision",
            None,
        );
    };
    let Ok(parsed) = serde_json::from_slice::<DecisionBody>(&bytes) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_body",
            "request body is not a valid decision",
            None,
        );
    };
    let Ok(parsed_id) = Uuid::parse_str(id_raw) else {
        return request_not_found();
    };
    let id = parsed_id.to_string();

    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let pool = resolver.pool();
    let now = Utc::now();
    let issuer = current_issuer();

    let Ok(mut tx) = pool.begin().await else {
        return OpResult::internal_error();
    };
    let request = match db_oauth::get_pending_oauth_request_tx(&mut tx, &id, now).await {
        Ok(Some(r)) => r,
        Ok(None) => return request_not_found(),
        Err(_) => return OpResult::internal_error(),
    };
    if !oauth::valid_redirect(&request.redirect_uri) {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "redirect_not_allowed",
            "the client's redirect address is no longer allowed",
            None,
        );
    }

    let decided_by = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    if !parsed.approve {
        match db_oauth::deny_oauth_request_tx(&mut tx, &id, decided_by, now).await {
            Ok(Some(_)) => {}
            _ => return request_not_found(),
        }
        if tx.commit().await.is_err() {
            return OpResult::internal_error();
        }
        let redirect_to = oauth::redirect_with(
            &request.redirect_uri,
            &[
                ("error", "access_denied"),
                ("iss", &issuer),
                ("state", &request.state),
            ],
        );
        return OpResult::ok(&json!({ "redirectTo": redirect_to }));
    }

    let requested_caps = parsed.capabilities.unwrap_or_default();
    for cap in &requested_caps {
        if !request.scopes.iter().any(|s| s == cap) {
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "capability_not_requested",
                "a capability the client did not request cannot be granted",
                None,
            );
        }
    }

    let held = match creator_permissions(resolver, &ctx.org_id, &ctx.user_id).await {
        Ok(Some(h)) => h,
        Ok(None) => {
            return OpResult::error(
                StatusCode::FORBIDDEN,
                "membership_required",
                "an agent client acts for a member of this organization",
                None,
            );
        }
        Err(_) => return OpResult::internal_error(),
    };

    let name = request.client_name.trim().to_owned();
    if name.is_empty() || name.chars().count() > 120 {
        return input_err(
            "invalid_name",
            "name",
            "name is required and must be at most 120 characters",
            None,
        );
    }
    let capabilities = match parse_capabilities(&requested_caps) {
        Ok(c) => c,
        Err(_) => {
            return input_err(
                "invalid_capabilities",
                "capabilities",
                "capabilities may contain only read, propose, test, publish, operate and report",
                None,
            );
        }
    };
    let missing = missing_permissions(&capabilities, Some(&held));
    if !missing.is_empty() {
        let mut extra = Map::new();
        extra.insert("missingPermissions".to_owned(), json!(missing));
        return input_err(
            "capability_exceeds_grant",
            "capabilities",
            "you cannot grant an agent permissions you do not hold",
            Some(extra),
        );
    }
    let scope = parsed.scope.unwrap_or_default();
    let scope_workflow_ids = match sanitize_scope_values(
        &scope.workflow_ids.unwrap_or_default(),
        MAX_SCOPE_WORKFLOW_IDS,
        256,
        "scope.workflowIds",
    ) {
        Ok(v) => v,
        Err(err) => return err,
    };
    let scope_tags = match sanitize_scope_values(
        &scope.tags.unwrap_or_default(),
        MAX_SCOPE_TAGS,
        60,
        "scope.tags",
    ) {
        Ok(v) => v,
        Err(err) => return err,
    };
    let expires_at = match compute_expiry(now, parsed.expires_in_days.unwrap_or(0)) {
        Ok(t) => t,
        Err(err) => return err,
    };

    let cap_strings: Vec<String> = capabilities
        .iter()
        .map(|c| c.as_str().to_owned())
        .collect();
    let generated = generate_token();
    let agent_client_id = Uuid::new_v4().to_string();
    let Ok(issued_client) = create_agent_client_tx(
        &mut tx,
        NewAgentClient {
            id: &agent_client_id,
            org_id: &ctx.org_id,
            name: &name,
            capabilities: &cap_strings,
            scope_workflow_ids: &scope_workflow_ids,
            scope_tags: &scope_tags,
            token_digest: &generated.digest,
            token_last4: &generated.last4,
            rate_limit_per_minute: DEFAULT_RATE_PER_MINUTE,
            created_by: &ctx.user_id,
            token_issued_at: now,
            expires_at,
            gate_tools: &[],
            capture_content: false,
            gate_assignee: None,
            gate_escalate_to: None,
            gate_escalate_after_seconds: None,
        },
    )
    .await
    else {
        return OpResult::internal_error();
    };

    if db_oauth::mark_agent_client_oauth_tx(
        &mut tx,
        &ctx.org_id,
        &issued_client.id,
        Some(&request.oauth_client_id),
    )
    .await
    .is_err()
    {
        return OpResult::internal_error();
    }

    let (code, code_digest) = oauth::new_secret(CODE_PREFIX);
    if db_oauth::touch_oauth_client_tx(&mut tx, &request.oauth_client_id)
        .await
        .is_err()
    {
        return OpResult::internal_error();
    }
    let code_expires = now + ChronoDuration::seconds(CODE_TTL_SECS);
    match db_oauth::approve_oauth_request_tx(
        &mut tx,
        &id,
        Some(&ctx.org_id),
        decided_by,
        Some(&issued_client.id),
        &code_digest,
        code_expires,
        now,
    )
    .await
    {
        Ok(Some(_)) => {}
        _ => return request_not_found(),
    }
    if tx.commit().await.is_err() {
        return OpResult::internal_error();
    }

    let redirect_host = Url::parse(&request.redirect_uri)
        .ok()
        .and_then(|u| oauth::url_host_with_port(&u))
        .unwrap_or_default();
    let audit_id = Uuid::new_v4().to_string();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let meta = json!({
        "origin": "oauth",
        "oauthClientId": request.oauth_client_id,
        "redirectHost": redirect_host,
        "capabilities": issued_client.capabilities,
        "scope": {
            "workflowIds": issued_client.scope_workflow_ids,
            "tags": issued_client.scope_tags,
        },
        "expiresAt": issued_client.expires_at.to_rfc3339_opts(SecondsFormat::Secs, true),
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "agent_client.created",
            target_type: Some("agent_client"),
            target_id: Some(&issued_client.id),
            metadata: &meta,
        },
    )
    .await;

    let redirect_to = oauth::redirect_with(
        &request.redirect_uri,
        &[("code", &code), ("iss", &issuer), ("state", &request.state)],
    );
    OpResult::ok(&json!({ "redirectTo": redirect_to }))
}
