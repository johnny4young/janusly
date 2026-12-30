use std::net::SocketAddr;
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::extract::{ConnectInfo, Extension, Path, State};
use axum::http::header::{self, HeaderValue};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use chrono::{Duration as ChronoDuration, Utc};
use janusly_core::browsersession;
use janusly_core::rbac::Role;
use janusly_core::ssostate::{
    self, WORKOS_API_VERSION, WORKOS_DEFAULT_AUTHORIZE_URL, WORKOS_DEFAULT_TOKEN_URL,
    build_workos_authorize_url,
};
use janusly_core::wire::{format_millis_utc, raw_or_null};
use janusly_db::credentials::{NewAuditLog, insert_audit_log_row, insert_audit_log_row_tx};
use janusly_db::sso::{self as db_sso, SsoConnectionRow};
use rand::RngCore;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::RouteGate;
use crate::outbound_http::{FetchOptions, fetch_http_target};
use crate::ratelimit::RateLimitOptions;
use crate::response::{OpResult, write_unversioned};
use crate::routes::status_page::client_address;
use crate::routes::{authenticate_and_gate, query_first, query_pairs};
use crate::{AppState, RequestId};

const MAX_BODY_BYTES: usize = 1 << 20;
const WORKOS_EXCHANGE_TIMEOUT_MS: u64 = 30_000;
const WORKOS_EXCHANGE_MAX_BYTES: usize = 64 * 1024;
const DEFAULT_SESSION_TTL_SECONDS: i64 = 28_800;

const SSO_ADMIN_GATE: RouteGate = RouteGate {
    role: Some(Role::Admin),
    permission: Some("org.config.write"),
};

const SSO_START_LIMIT: RateLimitOptions<'static> = RateLimitOptions {
    name: "auth:sso-start",
    max: 60,
    window: Duration::from_secs(60),
};

fn sso_connection_view(row: &SsoConnectionRow) -> Value {
    json!({
        "id": row.id,
        "orgId": row.org_id,
        "provider": row.provider,
        "providerConnectionId": row.provider_connection_id,
        "status": row.status,
        "enforcedSso": row.enforced_sso,
        "configJson": raw_or_null(row.config_json.as_ref().map(|j| j.0.clone())),
        "createdAt": row.created_at.map(format_millis_utc),
        "updatedAt": row.updated_at.map(format_millis_utc),
    })
}

async fn decode_json_record(body: Body) -> Result<Map<String, Value>, OpResult> {
    let bytes = match to_bytes(body, MAX_BODY_BYTES + 1).await {
        Ok(b) => b,
        Err(_) => {
            return Err(OpResult::error(
                StatusCode::BAD_REQUEST,
                "server_request_failed",
                "Invalid JSON body",
                None,
            ));
        }
    };
    if bytes.len() > MAX_BODY_BYTES {
        return Err(OpResult::error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "server_request_failed",
            format!("Request body too large. Limit is {MAX_BODY_BYTES} bytes"),
            None,
        ));
    }
    if bytes.is_empty() {
        return Ok(Map::new());
    }
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| {
        OpResult::error(
            StatusCode::BAD_REQUEST,
            "server_request_failed",
            "Invalid JSON body",
            None,
        )
    })?;
    Ok(value.as_object().cloned().unwrap_or_default())
}

fn is_unique_violation(err: &sqlx::Error) -> bool {
    matches!(
        err,
        sqlx::Error::Database(db_err) if db_err.code().as_deref() == Some("23505")
    )
}

pub async fn list_sso_connections(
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
        SSO_ADMIN_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    let Ok(rows) = db_sso::list_sso_connections(pool, &ctx.org_id).await else {
        return write_unversioned(OpResult::internal_error());
    };
    let views: Vec<Value> = rows.iter().map(sso_connection_view).collect();
    write_unversioned(OpResult::ok(&views))
}

pub async fn create_sso_connection(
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
        SSO_ADMIN_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    let record = match decode_json_record(body).await {
        Ok(r) => r,
        Err(err) => return write_unversioned(err),
    };
    let provider = record.get("provider").and_then(Value::as_str).unwrap_or("");
    if provider != "workos" {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "sso_provider_invalid",
            "provider must be 'workos'",
            None,
        ));
    }
    let provider_connection_id = record
        .get("providerConnectionId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    if provider_connection_id.is_empty() {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "sso_provider_connection_id_required",
            "providerConnectionId is required (e.g. conn_…)",
            None,
        ));
    }

    match db_sso::find_sso_connection_for_org(pool, &ctx.org_id).await {
        Ok(Some(_)) => {
            return write_unversioned(OpResult::error(
                StatusCode::CONFLICT,
                "sso_connection_exists",
                "SSO connection already exists for this org and provider",
                None,
            ));
        }
        Ok(None) => {}
        Err(_) => return write_unversioned(OpResult::internal_error()),
    }

    let enforced = record
        .get("enforcedSso")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let id = Uuid::new_v4().to_string();
    let row = match db_sso::create_sso_connection(
        pool,
        &id,
        &ctx.org_id,
        "workos",
        &provider_connection_id,
        enforced,
    )
    .await
    {
        Ok(r) => r,
        Err(err) if is_unique_violation(&err) => {
            return write_unversioned(OpResult::error(
                StatusCode::CONFLICT,
                "sso_connection_exists",
                "SSO connection already exists for this org and provider",
                None,
            ));
        }
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };

    let audit_id = Uuid::new_v4().to_string();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let meta = json!({
        "provider": row.provider,
        "providerConnectionId": row.provider_connection_id,
        "enforcedSso": row.enforced_sso,
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "org.sso.connection_added",
            target_type: Some("sso_connection"),
            target_id: Some(&row.id),
            metadata: &meta,
        },
    )
    .await;

    write_unversioned(OpResult::ok(&sso_connection_view(&row)))
}

pub async fn update_sso_connection(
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
        SSO_ADMIN_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    let record = match decode_json_record(body).await {
        Ok(r) => r,
        Err(err) => return write_unversioned(err),
    };

    let mut status_param: Option<String> = None;
    let mut enforced_param: Option<bool> = None;
    let mut conn_id_param: Option<String> = None;
    let mut metadata = Map::new();

    if let Some(status) = record.get("status").and_then(Value::as_str)
        && (status == "active" || status == "revoked")
    {
        status_param = Some(status.to_owned());
        metadata.insert("status".to_owned(), Value::String(status.to_owned()));
    }
    if let Some(enforced) = record.get("enforcedSso").and_then(Value::as_bool) {
        enforced_param = Some(enforced);
        metadata.insert("enforcedSso".to_owned(), Value::Bool(enforced));
    }
    if let Some(raw) = record.get("providerConnectionId") {
        let trimmed = raw.as_str().unwrap_or("").trim().to_owned();
        if trimmed.is_empty() {
            return write_unversioned(OpResult::error(
                StatusCode::BAD_REQUEST,
                "sso_provider_connection_id_invalid",
                "providerConnectionId must be a non-empty string",
                None,
            ));
        }
        metadata.insert(
            "providerConnectionId".to_owned(),
            Value::String(trimmed.clone()),
        );
        conn_id_param = Some(trimmed);
    }

    if metadata.is_empty() {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "sso_no_updatable_fields",
            "no updatable fields provided",
            None,
        ));
    }

    match db_sso::get_sso_connection_by_id(pool, &id, &ctx.org_id).await {
        Ok(Some(_)) => {}
        Ok(None) => {
            return write_unversioned(OpResult::error(
                StatusCode::NOT_FOUND,
                "sso_connection_not_found",
                "SSO connection not found",
                None,
            ));
        }
        Err(_) => return write_unversioned(OpResult::internal_error()),
    }

    let updated = match db_sso::update_sso_connection(
        pool,
        &id,
        &ctx.org_id,
        status_param.as_deref(),
        enforced_param,
        conn_id_param.as_deref(),
    )
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => {
            return write_unversioned(OpResult::error(
                StatusCode::NOT_FOUND,
                "sso_connection_not_found",
                "SSO connection not found",
                None,
            ));
        }
        Err(err) if is_unique_violation(&err) => {
            return write_unversioned(OpResult::error(
                StatusCode::CONFLICT,
                "sso_connection_exists",
                "SSO providerConnectionId is already registered",
                None,
            ));
        }
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };

    let audit_id = Uuid::new_v4().to_string();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let meta = Value::Object(metadata);
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "org.sso.connection_updated",
            target_type: Some("sso_connection"),
            target_id: Some(&id),
            metadata: &meta,
        },
    )
    .await;

    write_unversioned(OpResult::ok(&sso_connection_view(&updated)))
}

pub async fn revoke_sso_connection(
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
        SSO_ADMIN_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    match db_sso::get_sso_connection_by_id(pool, &id, &ctx.org_id).await {
        Ok(Some(_)) => {}
        Ok(None) => {
            return write_unversioned(OpResult::error(
                StatusCode::NOT_FOUND,
                "sso_connection_not_found",
                "SSO connection not found",
                None,
            ));
        }
        Err(_) => return write_unversioned(OpResult::internal_error()),
    }

    match db_sso::revoke_sso_connection(pool, &id, &ctx.org_id).await {
        Ok(Some(_)) => {}
        Ok(None) => {
            return write_unversioned(OpResult::error(
                StatusCode::NOT_FOUND,
                "sso_connection_not_found",
                "SSO connection not found",
                None,
            ));
        }
        Err(_) => return write_unversioned(OpResult::internal_error()),
    }

    let audit_id = Uuid::new_v4().to_string();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let meta = json!({});
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "org.sso.connection_revoked",
            target_type: Some("sso_connection"),
            target_id: Some(&id),
            metadata: &meta,
        },
    )
    .await;

    write_unversioned(OpResult::ok(&json!({ "ok": true })))
}

fn redirect_no_store(target: &str) -> Response<Body> {
    let escaped = target.replace('"', "&quot;");
    let html = format!(r#"<html><body><a href="{escaped}">Continue</a></body></html>"#);
    let mut resp = Response::new(Body::from(html));
    *resp.status_mut() = StatusCode::FOUND;
    if let Ok(loc) = HeaderValue::from_str(target) {
        resp.headers_mut().insert(header::LOCATION, loc);
    }
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

pub async fn start_sso(
    State(state): State<AppState>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    let pool = resolver.pool();

    if let Some(limiter) = state.limiter.as_ref() {
        let key = format!(
            "ip:{}",
            client_address(&headers, peer.map(|Extension(c)| c.0))
        );
        if let Err(limit) = limiter.enforce(&key, SSO_START_LIMIT).await {
            let mut resp = write_unversioned(OpResult::error(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                limit.to_string(),
                None,
            ));
            if let Ok(val) = HeaderValue::from_str(&limit.retry_after_sec.to_string()) {
                resp.headers_mut().insert(header::RETRY_AFTER, val);
            }
            return resp;
        }
    }

    let pairs = query_pairs(&uri);
    let org_id = query_first(&pairs, "orgId").unwrap_or("");
    if org_id.is_empty() {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "sso_org_id_required",
            "orgId is required",
            None,
        ));
    }

    let callback_url = std::env::var("JANUSLY_SSO_CALLBACK_URL").unwrap_or_default();
    if callback_url.is_empty() {
        return write_unversioned(OpResult::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "sso_callback_not_configured",
            "SSO is not configured (missing JANUSLY_SSO_CALLBACK_URL)",
            None,
        ));
    }

    let connection = match db_sso::find_sso_connection_for_org(pool, org_id).await {
        Ok(Some(conn)) if conn.status == "active" => conn,
        Ok(_) => {
            return write_unversioned(OpResult::error(
                StatusCode::NOT_FOUND,
                "sso_no_active_connection",
                "no active SSO connection for this org",
                None,
            ));
        }
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };

    let mut nonce_bytes = [0_u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut nonce_bytes);
    let nonce = hex::encode(nonce_bytes);

    let oauth_request_id = query_first(&pairs, "oauth_request")
        .map(str::trim)
        .and_then(|raw| Uuid::parse_str(raw).ok())
        .map(|u| u.to_string())
        .unwrap_or_default();

    let Ok(state_token) = ssostate::create(
        resolver.signing_keys(),
        org_id,
        &nonce,
        &callback_url,
        &oauth_request_id,
    ) else {
        return write_unversioned(OpResult::internal_error());
    };

    let nonce_id = Uuid::new_v4().to_string();
    if db_sso::record_sso_nonce(pool, &nonce_id, org_id, &nonce, state_token.expires_at)
        .await
        .is_err()
    {
        return write_unversioned(OpResult::internal_error());
    }

    let client_id = std::env::var("WORKOS_CLIENT_ID").unwrap_or_default();
    let Ok(authorize_url) = build_workos_authorize_url(
        WORKOS_DEFAULT_AUTHORIZE_URL,
        &client_id,
        &connection.provider_connection_id,
        &callback_url,
        &state_token.value,
    ) else {
        return write_unversioned(OpResult::internal_error());
    };

    let audit_id = Uuid::new_v4().to_string();
    let meta = json!({
        "provider": connection.provider,
        "connectionId": connection.provider_connection_id,
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id,
            user_id: Some("sso"),
            action: "auth.sso.start",
            target_type: Some("sso_connection"),
            target_id: Some(&connection.id),
            metadata: &meta,
        },
    )
    .await;

    let mut resp = redirect_no_store(&authorize_url);
    let cookie = ssostate::browser_cookie(&nonce, browsersession::secure_cookie());
    if let Ok(val) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().append(header::SET_COOKIE, val);
    }
    resp
}

async fn audit_sso_state_invalid(pool: &PgPool, org_id: &str, reason: &str) {
    let audit_id = Uuid::new_v4().to_string();
    let meta = json!({ "reason": reason });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id,
            user_id: Some("sso"),
            action: "auth.sso.state_invalid",
            target_type: Some("sso_state"),
            target_id: None,
            metadata: &meta,
        },
    )
    .await;
}

async fn audit_sso_callback_failed(
    pool: &PgPool,
    org_id: &str,
    user_id: &str,
    connection_id: &str,
    reason: &str,
    mut metadata: Map<String, Value>,
) {
    metadata.insert("reason".to_owned(), Value::String(reason.to_owned()));
    let audit_id = Uuid::new_v4().to_string();
    let meta = Value::Object(metadata);
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id,
            user_id: Some(user_id),
            action: "auth.sso.callback_failed",
            target_type: Some("sso_connection"),
            target_id: (!connection_id.is_empty()).then_some(connection_id),
            metadata: &meta,
        },
    )
    .await;
}

struct WorkOsProfile {
    id: String,
    email: String,
    connection_id: String,
}

enum ExchangeError {
    Status(u16),
    Other,
}

async fn exchange_workos_code(
    code: &str,
    redirect_uri: &str,
) -> Result<WorkOsProfile, ExchangeError> {
    let client_id = std::env::var("WORKOS_CLIENT_ID").unwrap_or_default();
    let api_key = std::env::var("WORKOS_API_KEY").unwrap_or_default();
    if client_id.is_empty() || api_key.is_empty() {
        return Err(ExchangeError::Other);
    }
    let body = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("client_id", &client_id)
        .append_pair("client_secret", &api_key)
        .append_pair("code", code)
        .append_pair("grant_type", "authorization_code")
        .append_pair("redirect_uri", redirect_uri)
        .finish();
    let result = fetch_http_target(
        WORKOS_DEFAULT_TOKEN_URL,
        FetchOptions {
            method: Method::POST,
            headers: vec![
                (
                    "Content-Type".to_owned(),
                    "application/x-www-form-urlencoded".to_owned(),
                ),
                ("WorkOS-Version".to_owned(), WORKOS_API_VERSION.to_owned()),
                ("Accept".to_owned(), "application/json".to_owned()),
            ],
            body: Some(body.into_bytes()),
            timeout_ms: Some(WORKOS_EXCHANGE_TIMEOUT_MS),
            max_response_bytes: Some(WORKOS_EXCHANGE_MAX_BYTES),
            disable_redirects: true,
            ..FetchOptions::default()
        },
    )
    .await
    .map_err(|_| ExchangeError::Other)?;

    if !result.ok {
        return Err(ExchangeError::Status(result.status_code));
    }

    #[derive(Deserialize)]
    struct TokenResp {
        profile: Option<ProfileResp>,
    }
    #[derive(Deserialize)]
    struct ProfileResp {
        #[serde(default)]
        id: String,
        #[serde(default)]
        email: String,
        #[serde(default)]
        connection_id: String,
    }
    let parsed: TokenResp = serde_json::from_str(&result.body)
        .map_err(|_| ExchangeError::Status(result.status_code))?;
    let Some(profile) = parsed.profile else {
        return Err(ExchangeError::Status(result.status_code));
    };
    if profile.id.is_empty() || profile.email.is_empty() || profile.connection_id.is_empty() {
        return Err(ExchangeError::Status(result.status_code));
    }
    Ok(WorkOsProfile {
        id: profile.id,
        email: profile.email.to_lowercase(),
        connection_id: profile.connection_id,
    })
}

async fn evaluate_sso_callback_policy(
    pool: &PgPool,
    org_id: &str,
    email: &str,
) -> Result<i64, &'static str> {
    let Ok(rows) = db_sso::list_auth_policy_config_rows(pool, org_id).await else {
        return Err("auth.policyUnavailable");
    };
    let mut allowed_domains: Vec<String> = Vec::new();
    let mut session_ttl = DEFAULT_SESSION_TTL_SECONDS;
    for row in rows {
        match row.key.as_str() {
            "auth.allowedEmailDomains" => {
                if let Ok(raw) = serde_json::from_str::<String>(row.value_json.0.get()) {
                    allowed_domains = raw
                        .split(',')
                        .map(|s| s.trim().to_lowercase())
                        .filter(|s| !s.is_empty())
                        .collect();
                }
            }
            "auth.sessionTtlSeconds" => {
                if let Ok(val) = serde_json::from_str::<f64>(row.value_json.0.get())
                    && (300.0..=86_400.0).contains(&val)
                {
                    session_ttl = val as i64;
                }
            }
            _ => {}
        }
    }
    if !allowed_domains.is_empty() {
        let lower = email.to_lowercase();
        let domain = lower.split_once('@').map(|(_, d)| d).unwrap_or("");
        if domain.is_empty() || !allowed_domains.iter().any(|d| d == domain) {
            return Err("auth.allowedEmailDomains");
        }
    }
    Ok(session_ttl)
}

fn attach_clear_sso_cookie(mut resp: Response<Body>) -> Response<Body> {
    let clear = ssostate::clear_browser_cookie(browsersession::secure_cookie());
    if let Ok(val) = HeaderValue::from_str(&clear) {
        resp.headers_mut().append(header::SET_COOKIE, val);
    }
    resp
}

pub async fn callback_sso(
    State(state): State<AppState>,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    let pool = resolver.pool();

    let callback_url = std::env::var("JANUSLY_SSO_CALLBACK_URL").unwrap_or_default();
    let web_base_url = std::env::var("JANUSLY_WEB_BASE_URL").unwrap_or_default();
    if callback_url.is_empty() || web_base_url.is_empty() {
        return write_unversioned(OpResult::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "sso_not_configured",
            "SSO is not configured",
            None,
        ));
    }

    let pairs = query_pairs(&uri);
    let code = query_first(&pairs, "code").unwrap_or("");
    let state_token = query_first(&pairs, "state").unwrap_or("");
    if code.is_empty() || state_token.is_empty() {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "sso_code_and_state_required",
            "code and state are required",
            None,
        ));
    }

    let Ok(envelope) = ssostate::verify(resolver.signing_keys(), state_token) else {
        audit_sso_state_invalid(pool, "default", "invalid_signature_or_expiry").await;
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "sso_invalid_state",
            "invalid state",
            None,
        ));
    };
    let sso_state = envelope.payload;
    if sso_state.callback_url != callback_url {
        audit_sso_state_invalid(pool, &sso_state.org_id, "callback_url_mismatch").await;
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "sso_invalid_state",
            "invalid state",
            None,
        ));
    }

    let binding = browsersession::extract_cookie(&headers, ssostate::BROWSER_COOKIE_NAME);
    if binding
        .as_deref()
        .is_none_or(|b| !ssostate::browser_binding_matches(b, &sso_state.nonce))
    {
        let reason = if binding.is_some() {
            "browser_binding_mismatch"
        } else {
            "browser_binding_missing"
        };
        audit_sso_state_invalid(pool, &sso_state.org_id, reason).await;
        return attach_clear_sso_cookie(write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "sso_invalid_state",
            "invalid state",
            None,
        )));
    }

    match db_sso::consume_sso_nonce(pool, &sso_state.org_id, &sso_state.nonce).await {
        Ok(Some(_)) => {}
        Ok(None) => {
            audit_sso_state_invalid(pool, &sso_state.org_id, "nonce_replayed_or_expired").await;
            return attach_clear_sso_cookie(write_unversioned(OpResult::error(
                StatusCode::BAD_REQUEST,
                "sso_invalid_state",
                "invalid state",
                None,
            )));
        }
        Err(_) => return attach_clear_sso_cookie(write_unversioned(OpResult::internal_error())),
    }

    let connection = match db_sso::find_sso_connection_for_org(pool, &sso_state.org_id).await {
        Ok(Some(conn)) if conn.status == "active" => conn,
        Ok(_) => {
            audit_sso_callback_failed(
                pool,
                &sso_state.org_id,
                "sso",
                "",
                "connection_missing",
                Map::new(),
            )
            .await;
            return attach_clear_sso_cookie(write_unversioned(OpResult::error(
                StatusCode::NOT_FOUND,
                "sso_no_active_connection",
                "no active SSO connection for this org",
                None,
            )));
        }
        Err(_) => return attach_clear_sso_cookie(write_unversioned(OpResult::internal_error())),
    };

    let profile = match exchange_workos_code(code, &callback_url).await {
        Ok(p) => p,
        Err(err) => {
            let reason = match err {
                ExchangeError::Status(code) => format!("workos_{code}"),
                ExchangeError::Other => "exchange_failed".to_owned(),
            };
            audit_sso_callback_failed(
                pool,
                &sso_state.org_id,
                "sso",
                &connection.id,
                &reason,
                Map::new(),
            )
            .await;
            return attach_clear_sso_cookie(write_unversioned(OpResult::error(
                StatusCode::BAD_REQUEST,
                "sso_exchange_failed",
                "SSO exchange failed",
                None,
            )));
        }
    };

    if profile.connection_id != connection.provider_connection_id {
        let mut meta = Map::new();
        meta.insert(
            "expectedConnectionId".to_owned(),
            Value::String(connection.provider_connection_id.clone()),
        );
        meta.insert(
            "profileConnectionId".to_owned(),
            Value::String(profile.connection_id.clone()),
        );
        audit_sso_callback_failed(
            pool,
            &sso_state.org_id,
            "sso",
            &connection.id,
            "connection_id_mismatch",
            meta,
        )
        .await;
        return attach_clear_sso_cookie(write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "sso_connection_mismatch",
            "SSO connection mismatch",
            None,
        )));
    }

    let session_ttl =
        match evaluate_sso_callback_policy(pool, &sso_state.org_id, &profile.email).await {
            Ok(ttl) => ttl,
            Err(policy_key) => {
                let mut meta = Map::new();
                meta.insert("policyKey".to_owned(), Value::String(policy_key.to_owned()));
                audit_sso_callback_failed(
                    pool,
                    &sso_state.org_id,
                    &profile.id,
                    &connection.id,
                    "policy_rejected",
                    meta,
                )
                .await;
                let mut params = Map::new();
                params.insert("policyKey".to_owned(), Value::String(policy_key.to_owned()));
                return attach_clear_sso_cookie(write_unversioned(OpResult::error(
                    StatusCode::FORBIDDEN,
                    "sso_policy_violation",
                    format!("SSO login blocked by org policy ({policy_key})"),
                    Some(params),
                )));
            }
        };

    let Ok(mut tx) = pool.begin().await else {
        return attach_clear_sso_cookie(write_unversioned(OpResult::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "sso_membership_persist_failed",
            "membership_persist_failed",
            None,
        )));
    };
    let member_id = Uuid::new_v4().to_string();
    let email_opt = (!profile.email.is_empty()).then_some(profile.email.as_str());
    let persist_res: Result<String, sqlx::Error> = async {
        db_sso::upsert_sso_membership_tx(
            &mut tx,
            &member_id,
            &sso_state.org_id,
            &profile.id,
            email_opt,
        )
        .await?;
        let audit_id = Uuid::new_v4().to_string();
        let meta = json!({
            "via": "workos",
            "connectionId": connection.provider_connection_id,
            "email": profile.email,
        });
        insert_audit_log_row_tx(
            &mut tx,
            NewAuditLog {
                id: &audit_id,
                org_id: &sso_state.org_id,
                user_id: Some(&profile.id),
                action: "auth.sso.login",
                target_type: Some("sso_connection"),
                target_id: Some(&connection.id),
                metadata: &meta,
            },
        )
        .await?;
        let session_id = Uuid::new_v4().to_string();
        let expires_at = Utc::now() + ChronoDuration::seconds(session_ttl);
        let session = db_sso::create_auth_session_tx(
            &mut tx,
            &session_id,
            &profile.id,
            &profile.email,
            &sso_state.org_id,
            expires_at,
        )
        .await?;
        tx.commit().await?;
        Ok(session.id)
    }
    .await;

    let session_id = match persist_res {
        Ok(id) => id,
        Err(err) => {
            let mut meta = Map::new();
            meta.insert("detail".to_owned(), Value::String(err.to_string()));
            audit_sso_callback_failed(
                pool,
                &sso_state.org_id,
                &profile.id,
                &connection.id,
                "membership_persist_failed",
                meta,
            )
            .await;
            return attach_clear_sso_cookie(write_unversioned(OpResult::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "sso_membership_persist_failed",
                "membership_persist_failed",
                None,
            )));
        }
    };

    let Ok(session_token) =
        browsersession::create_token(resolver.signing_keys(), &session_id, session_ttl)
    else {
        return attach_clear_sso_cookie(write_unversioned(OpResult::internal_error()));
    };

    let base = web_base_url.trim_end_matches('/');
    let target = if let Ok(parsed) = Uuid::parse_str(&sso_state.oauth_request_id) {
        let encoded: String =
            url::form_urlencoded::byte_serialize(parsed.to_string().as_bytes()).collect();
        format!("{base}/?oauth_request={encoded}#/operations/agents")
    } else {
        format!("{base}/auth/sso/complete")
    };

    let mut resp = redirect_no_store(&target);
    let cookie = browsersession::session_cookie(&session_token, session_ttl);
    if let Ok(val) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, val);
    }
    resp
}
