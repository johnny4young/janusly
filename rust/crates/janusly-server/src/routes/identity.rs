use axum::body::{to_bytes, Body};
use axum::extract::{Extension, State};
use axum::http::header::{self, HeaderValue};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use chrono::Utc;
use janusly_core::browsersession;
use janusly_core::rbac::{Mode, Role};
use janusly_db::auth as db_auth;
use janusly_db::credentials::{insert_audit_log_row, insert_audit_log_row_tx, NewAuditLog};
use janusly_db::identity as db_id;
use janusly_db::org_admin as db_org;
use serde::Deserialize;
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::auth::{check_session_csrf, AuthContext, AuthResolver, Identity, RouteGate};
use crate::response::{write_identity_unauthorized, write_unversioned, OpResult};
use crate::routes::auth_context::build_auth_context;
use crate::routes::members::invitation_lifecycle_lock_key;
use crate::routes::authenticate_and_gate;
use crate::{AppState, RequestId};

const MAX_BODY_BYTES: usize = 1 << 20;

const AUTH_ONLY_GATE: RouteGate = RouteGate {
    role: None,
    permission: None,
};
const PLUGINS_WRITE_GATE: RouteGate = RouteGate {
    role: Some(Role::Admin),
    permission: Some("workflows.write"),
};
const PLUGINS_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("workflows.read"),
};

/* ---------------------------- browser sessions --------------------------- */

pub async fn get_browser_session(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response<Body> {
    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    let identity = match resolver.resolve_identity(&headers).await {
        Ok(id) => id,
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };
    let Some(id) = identity else {
        return write_unversioned(OpResult::ok(&serde_json::json!({ "authenticated": false })));
    };
    if id.mode != Mode::JanuslySession {
        return write_unversioned(OpResult::ok(&serde_json::json!({ "authenticated": false })));
    }
    let email = (!id.email.is_empty()).then_some(id.email);
    write_unversioned(OpResult::ok(&serde_json::json!({
        "authenticated": true,
        "email": email,
        "organizationId": id.org_hint,
        "userId": id.user_id,
    })))
}

pub async fn post_browser_session_logout(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response<Body> {
    if let Err(msg) = browsersession::require_csrf(&headers, &state.headers_policy) {
        return write_unversioned(OpResult::error(
            StatusCode::FORBIDDEN,
            "server_request_failed",
            msg,
            None,
        ));
    }
    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    if let Some(session_id) = browsersession::read_session_id(resolver.signing_keys(), &headers)
        && db_id::revoke_auth_session(resolver.pool(), &session_id)
            .await
            .is_err()
    {
        return write_unversioned(OpResult::internal_error());
    }
    let mut res = write_unversioned(OpResult::ok(&serde_json::json!({ "signedOut": true })));
    if let Ok(cookie) = HeaderValue::from_str(&browsersession::clear_cookie()) {
        res.headers_mut().insert(header::SET_COOKIE, cookie);
    }
    res
}

pub async fn post_browser_session_organization(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let (resolver, identity) = match resolve_identity_checked(&state, &method, &headers).await {
        Ok(v) => v,
        Err(res) => return res,
    };
    if identity.mode != Mode::JanuslySession || identity.browser_session_id.is_empty() {
        return write_unversioned(OpResult::error(
            StatusCode::UNAUTHORIZED,
            "browser_session_required",
            "No active browser session",
            None,
        ));
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct SwitchOrgBody {
        #[serde(default)]
        organization_id: Option<String>,
    }
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        ));
    };
    let Ok(parsed) = serde_json::from_slice::<SwitchOrgBody>(&bytes) else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        ));
    };
    let org_id = parsed.organization_id.unwrap_or_default().trim().to_owned();
    if org_id.is_empty() {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "organization_id_required",
            "Organization id is required",
            None,
        ));
    }

    let pool = resolver.pool();
    match db_auth::get_org_membership(pool, &org_id, &identity.user_id).await {
        Ok(Some(_)) => {}
        Ok(None) => {
            return write_unversioned(OpResult::error(
                StatusCode::FORBIDDEN,
                "organization_access_denied",
                "You do not belong to this organization",
                None,
            ));
        }
        Err(_) => return write_unversioned(OpResult::internal_error()),
    }

    let Some(updated) = (match db_id::update_auth_session_organization(
        pool,
        &identity.browser_session_id,
        &identity.user_id,
        &org_id,
    )
    .await
    {
        Ok(u) => u,
        Err(_) => return write_unversioned(OpResult::internal_error()),
    }) else {
        return write_unversioned(OpResult::error(
            StatusCode::CONFLICT,
            "browser_session_update_failed",
            "Browser session could not be updated",
            None,
        ));
    };

    let ttl_seconds = (updated.expires_at - Utc::now()).num_seconds().max(1);
    let Ok(token) =
        browsersession::create_token(resolver.signing_keys(), &updated.id, ttl_seconds)
    else {
        return write_unversioned(OpResult::internal_error());
    };
    let mut res = write_unversioned(OpResult::ok(&serde_json::json!({
        "organizationId": org_id,
    })));
    if let Ok(cookie) = HeaderValue::from_str(&browsersession::session_cookie(&token, ttl_seconds)) {
        res.headers_mut().insert(header::SET_COOKIE, cookie);
    }
    res
}

/* ------------------ organizations, profile, invitations ------------------ */

pub async fn list_organizations(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
) -> Response<Body> {
    let (resolver, identity) = match resolve_identity_checked(&state, &method, &headers).await {
        Ok(v) => v,
        Err(res) => return res,
    };
    let rows = match db_id::list_user_memberships(resolver.pool(), &identity.user_id).await {
        Ok(r) => r,
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };
    let organizations: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            let plan = row.plan.filter(|p| !p.is_empty());
            serde_json::json!({
                "id": row.org_id,
                "isOwner": row.is_owner,
                "name": row.organization_name,
                "plan": plan,
                "role": row.role,
            })
        })
        .collect();
    write_unversioned(OpResult::ok(&serde_json::json!({
        "organizations": organizations,
    })))
}

pub async fn create_organization(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let (resolver, identity) = match resolve_identity_checked(&state, &method, &headers).await {
        Ok(v) => v,
        Err(res) => return res,
    };
    if matches!(identity.mode, Mode::ServiceToken | Mode::JanuslySession) {
        return write_unversioned(OpResult::error(
            StatusCode::FORBIDDEN,
            "identity_human_required",
            "Use a personal account to create an organization",
            None,
        ));
    }

    let record = match decode_json_record(body).await {
        Ok(r) => r,
        Err(res) => return write_unversioned(res),
    };
    let raw_name = record.get("name").and_then(Value::as_str).unwrap_or("");
    let Some(org_name) = normalized_identity_name(raw_name, 80) else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "organization_name_invalid",
            "Organization name must contain 2 to 80 characters",
            None,
        ));
    };

    let mut profile_name: Option<String> = None;
    if let Some(raw) = record.get("profileName")
        && !raw.is_null()
        && raw.as_str() != Some("")
    {
        let Some(s) = raw.as_str() else {
            return write_unversioned(OpResult::error(
                StatusCode::BAD_REQUEST,
                "profile_name_invalid",
                "Profile name must contain 2 to 100 characters",
                None,
            ));
        };
        let Some(norm) = normalized_identity_name(s, 100) else {
            return write_unversioned(OpResult::error(
                StatusCode::BAD_REQUEST,
                "profile_name_invalid",
                "Profile name must contain 2 to 100 characters",
                None,
            ));
        };
        profile_name = Some(norm);
    }

    let org_id = format!("org_{}", Uuid::new_v4());
    let member_id = Uuid::new_v4().to_string();
    let email_opt = (!identity.email.is_empty()).then_some(identity.email.as_str());
    let pool = resolver.pool();
    let tx_res: Result<(), sqlx::Error> = async {
        let mut tx = pool.begin().await?;
        db_id::upsert_identity_profile_tx(
            &mut tx,
            &identity.user_id,
            profile_name.as_deref(),
            email_opt,
        )
        .await?;
        db_id::insert_identity_organization_tx(&mut tx, &org_id, &identity.user_id, &org_name)
            .await?;
        db_id::insert_founder_membership_tx(
            &mut tx,
            &member_id,
            &org_id,
            &identity.user_id,
            email_opt,
        )
        .await?;
        let audit_id = Uuid::new_v4().to_string();
        let meta = serde_json::json!({
            "founderRole": "admin",
            "name": org_name,
            "ownerUserId": identity.user_id,
            "plan": "free",
        });
        insert_audit_log_row_tx(
            &mut tx,
            NewAuditLog {
                id: &audit_id,
                org_id: &org_id,
                user_id: (!identity.user_id.is_empty()).then_some(identity.user_id.as_str()),
                action: "org.created",
                target_type: Some("organization"),
                target_id: Some(&org_id),
                metadata: &meta,
            },
        )
        .await?;
        tx.commit().await
    }
    .await;

    if tx_res.is_err() {
        return write_unversioned(OpResult::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "organization_create_failed",
            "Organization could not be created",
            None,
        ));
    }

    let mut selected = identity;
    selected.org_hint = org_id;
    write_unversioned(build_auth_context(resolver, selected, StatusCode::CREATED).await)
}

pub async fn post_users_me(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, AUTH_ONLY_GATE).await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_unversioned(users_me_core(&state, &ctx, body).await)
}

async fn users_me_core(state: &AppState, ctx: &AuthContext, body: Body) -> OpResult {
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ProfileBody {
        #[serde(default)]
        name: Option<String>,
    }
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        );
    };
    let Ok(parsed) = serde_json::from_slice::<ProfileBody>(&bytes) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        );
    };
    let name = match parsed.name.as_deref() {
        Some(raw) if !raw.is_empty() => match normalized_identity_name(raw, 100) {
            Some(norm) => Some(norm),
            None => {
                return OpResult::error(
                    StatusCode::BAD_REQUEST,
                    "profile_name_invalid",
                    "Profile name must contain 2 to 100 characters",
                    None,
                );
            }
        },
        _ => None,
    };
    let email = (!ctx.email.is_empty()).then_some(ctx.email.as_str());
    let row = match db_id::upsert_user_profile(pool, &ctx.user_id, name.as_deref(), email).await {
        Ok(r) => r,
        Err(_) => {
            return OpResult::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "profile_update_failed",
                "Profile could not be updated",
                None,
            );
        }
    };
    OpResult::ok(&serde_json::json!({
        "email": row.email,
        "name": row.name,
        "userId": row.id,
    }))
}

pub async fn post_accept_invitation(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let (resolver, identity) = match resolve_identity_checked(&state, &method, &headers).await {
        Ok(v) => v,
        Err(res) => return res,
    };
    if identity.email.is_empty()
        || !matches!(identity.mode, Mode::Supabase | Mode::JanuslySession)
    {
        return write_unversioned(OpResult::error(
            StatusCode::FORBIDDEN,
            "identity_email_required",
            "A verified account email is required",
            None,
        ));
    }

    let record = match decode_json_record(body).await {
        Ok(r) => r,
        Err(res) => return write_unversioned(res),
    };
    let inv_id = record
        .get("invitationId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    if inv_id.is_empty() {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invitation_id_required",
            "Invitation id is required",
            None,
        ));
    }

    let normalized_email = identity.email.trim().to_ascii_lowercase();
    let pool = resolver.pool();
    enum AcceptErr {
        Unavailable,
        Internal,
    }
    let accepted_org = async {
        let mut tx = pool.begin().await.map_err(|_| AcceptErr::Internal)?;
        let Some(target) =
            db_id::get_identity_invitation_lock_target_tx(&mut tx, &inv_id, &normalized_email)
                .await
                .map_err(|_| AcceptErr::Internal)?
        else {
            return Err(AcceptErr::Unavailable);
        };
        let lock_key = invitation_lifecycle_lock_key(&target.org_id, &target.email);
        db_org::lock_invitation_lifecycle_tx(&mut tx, &lock_key)
            .await
            .map_err(|_| AcceptErr::Internal)?;
        let Some(invitation) =
            db_id::lock_pending_identity_invitation_tx(&mut tx, &inv_id, &normalized_email)
                .await
                .map_err(|_| AcceptErr::Internal)?
        else {
            return Err(AcceptErr::Unavailable);
        };
        let updated = db_id::mark_identity_invitation_accepted_tx(&mut tx, &invitation.id)
            .await
            .map_err(|_| AcceptErr::Internal)?;
        if updated != 1 {
            return Err(AcceptErr::Unavailable);
        }
        db_id::upsert_identity_profile_tx(
            &mut tx,
            &identity.user_id,
            None,
            Some(&normalized_email),
        )
        .await
        .map_err(|_| AcceptErr::Internal)?;
        let member_id = Uuid::new_v4().to_string();
        db_id::upsert_invited_identity_membership_tx(
            &mut tx,
            &member_id,
            &invitation.org_id,
            &identity.user_id,
            Some(&normalized_email),
            &invitation.role,
            invitation.invited_by.as_deref(),
        )
        .await
        .map_err(|_| AcceptErr::Internal)?;
        let audit_id = Uuid::new_v4().to_string();
        let meta = serde_json::json!({
            "invitationId": invitation.id,
            "role": invitation.role,
            "via": "invitation",
        });
        insert_audit_log_row_tx(
            &mut tx,
            NewAuditLog {
                id: &audit_id,
                org_id: &invitation.org_id,
                user_id: (!identity.user_id.is_empty()).then_some(identity.user_id.as_str()),
                action: "member.joined",
                target_type: Some("member"),
                target_id: Some(&identity.user_id),
                metadata: &meta,
            },
        )
        .await
        .map_err(|_| AcceptErr::Internal)?;
        tx.commit().await.map_err(|_| AcceptErr::Internal)?;
        Ok(invitation.org_id)
    }
    .await;

    let org_id = match accepted_org {
        Ok(o) => o,
        Err(AcceptErr::Unavailable) => {
            return write_unversioned(OpResult::error(
                StatusCode::NOT_FOUND,
                "identity_invitation_not_found",
                "Invitation is no longer available",
                None,
            ));
        }
        Err(AcceptErr::Internal) => {
            return write_unversioned(OpResult::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "identity_invitation_accept_failed",
                "Invitation could not be accepted",
                None,
            ));
        }
    };

    let mut selected = identity;
    selected.org_hint = org_id;
    write_unversioned(build_auth_context(resolver, selected, StatusCode::OK).await)
}

/* -------------------------------- plugins -------------------------------- */

pub async fn post_plugin_install(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, PLUGINS_WRITE_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_unversioned(plugin_install_core(&state, &ctx, body).await)
}

pub async fn get_plugins_installed(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, PLUGINS_READ_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    let ids = match db_id::list_installed_plugin_ids(pool, &ctx.org_id).await {
        Ok(i) => i,
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };
    write_unversioned(OpResult::ok(&serde_json::json!({ "pluginIds": ids })))
}

async fn plugin_install_core(state: &AppState, ctx: &AuthContext, body: Body) -> OpResult {
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct InstallBody {
        #[serde(default)]
        plugin_id: Option<String>,
        #[serde(default)]
        config: Option<Value>,
    }
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "plugins_plugin_id_required",
            "pluginId is required",
            None,
        );
    };
    let Ok(parsed) = serde_json::from_slice::<InstallBody>(&bytes) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "plugins_plugin_id_required",
            "pluginId is required",
            None,
        );
    };
    let plugin_id = parsed.plugin_id.unwrap_or_default();
    if plugin_id.is_empty() {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "plugins_plugin_id_required",
            "pluginId is required",
            None,
        );
    }
    let config = match parsed.config {
        Some(v) if !v.is_null() => v,
        _ => Value::Object(Map::new()),
    };
    let id = Uuid::new_v4().to_string();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    if db_id::insert_installed_plugin(pool, &id, &ctx.org_id, &plugin_id, &config, actor_id)
        .await
        .is_err()
    {
        return OpResult::internal_error();
    }
    let meta = if config.is_object() {
        config
    } else {
        Value::Object(Map::new())
    };
    let audit_id = Uuid::new_v4().to_string();
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "plugin.installed",
            target_type: Some("plugin"),
            target_id: Some(&plugin_id),
            metadata: &meta,
        },
    )
    .await;

    OpResult::ok(&serde_json::json!({ "id": id }))
}

/* -------------------------------- helpers -------------------------------- */

async fn resolve_identity_checked<'a>(
    state: &'a AppState,
    method: &Method,
    headers: &HeaderMap,
) -> Result<(&'a AuthResolver, Identity), Response<Body>> {
    let Some(resolver) = state.auth.as_ref() else {
        return Err(write_unversioned(OpResult::internal_error()));
    };
    let identity = match resolver.resolve_identity(headers).await {
        Ok(Some(id)) => id,
        Ok(None) => return Err(write_identity_unauthorized()),
        Err(_) => return Err(write_unversioned(OpResult::internal_error())),
    };
    if let Some(csrf_err) =
        check_session_csrf(method, headers, identity.mode, &state.headers_policy)
    {
        return Err(write_unversioned(csrf_err));
    }
    Ok((resolver, identity))
}

async fn decode_json_record(body: Body) -> Result<Map<String, Value>, OpResult> {
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return Err(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        ));
    };
    let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(&bytes) else {
        return Err(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        ));
    };
    Ok(map)
}

fn normalized_identity_name(value: &str, max_utf16_len: usize) -> Option<String> {
    let normalized = value.split_whitespace().collect::<Vec<_>>().join(" ");
    let utf16_len: usize = normalized.encode_utf16().count();
    if utf16_len < 2 || utf16_len > max_utf16_len {
        return None;
    }
    Some(normalized)
}
