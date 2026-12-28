use axum::body::{to_bytes, Body};
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, Method, Request, Response, StatusCode, Uri};
use janusly_core::rbac::Role;
use janusly_core::wire::format_millis_utc;
use janusly_db::auth as db_auth;
use janusly_db::credentials::{insert_audit_log_row, insert_audit_log_row_tx, NewAuditLog};
use janusly_db::org_admin as db_org;
use serde::Serialize;
use serde_json::{Map, Value};
use sqlx::PgPool;
use url::Url;
use uuid::Uuid;

use crate::auth::{AuthContext, RouteGate};
use crate::response::{write_unversioned, OpResult};
use crate::routes::{authenticate_and_gate, query_first, query_pairs};
use crate::{AppState, RequestId};

const MAX_BODY_BYTES: usize = 1024 * 1024;

const MEMBERS_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("members.read"),
};
const INVITATIONS_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Admin),
    permission: Some("members.read"),
};
const MEMBERS_WRITE_GATE: RouteGate = RouteGate {
    role: Some(Role::Admin),
    permission: Some("members.write"),
};
const MEMBERS_ROLE_SET_GATE: RouteGate = RouteGate {
    role: Some(Role::Admin),
    permission: Some("members.role_set"),
};

#[derive(Serialize)]
struct MemberView {
    #[serde(rename = "createdAt")]
    created_at: Option<String>,
    email: Option<String>,
    id: String,
    #[serde(rename = "invitedBy")]
    invited_by: Option<String>,
    #[serde(rename = "isOwner")]
    is_owner: bool,
    #[serde(rename = "orgId")]
    org_id: String,
    role: String,
    #[serde(rename = "userId")]
    user_id: String,
}

#[derive(Serialize)]
struct InvitationView {
    #[serde(rename = "acceptedAt")]
    accepted_at: Option<String>,
    #[serde(rename = "createdAt")]
    created_at: Option<String>,
    email: String,
    id: String,
    #[serde(rename = "invitedBy")]
    invited_by: Option<String>,
    #[serde(rename = "orgId")]
    org_id: String,
    role: String,
    status: String,
}

/// Length-prefixed lock key shared verbatim with Go's `invitationLifecycleLockKey`.
pub fn invitation_lifecycle_lock_key(org_id: &str, email: &str) -> String {
    format!("{}:{}:{}", org_id.len(), org_id, email.trim().to_ascii_lowercase())
}

pub async fn list_members(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, MEMBERS_READ_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    let rows = match db_org::list_org_members(resolver.pool(), &ctx.org_id).await {
        Ok(r) => r,
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };

    let items: Vec<MemberView> = rows
        .into_iter()
        .map(|row| MemberView {
            created_at: row.created_at.map(format_millis_utc),
            email: row.email,
            id: row.id,
            invited_by: row.invited_by,
            is_owner: row.is_owner,
            org_id: row.org_id,
            role: row.role,
            user_id: row.user_id,
        })
        .collect();

    write_unversioned(OpResult::ok(&items))
}

pub async fn list_invitations(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &req_id,
        INVITATIONS_READ_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    let rows = match db_org::list_org_invitations(resolver.pool(), &ctx.org_id).await {
        Ok(r) => r,
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };

    let items: Vec<InvitationView> = rows
        .into_iter()
        .map(|row| InvitationView {
            accepted_at: row.accepted_at.map(format_millis_utc),
            created_at: row.created_at.map(format_millis_utc),
            email: row.email,
            id: row.id,
            invited_by: row.invited_by,
            org_id: row.org_id,
            role: row.role,
            status: row.status,
        })
        .collect();

    write_unversioned(OpResult::ok(&serde_json::json!({ "invitations": items })))
}

pub async fn invite_member(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    req: Request<Body>,
) -> Response<Body> {
    let (parts, body) = req.into_parts();
    let ctx = match authenticate_and_gate(
        &state,
        &parts.method,
        &parts.uri,
        &parts.headers,
        &req_id,
        MEMBERS_WRITE_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };

    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    let pool = resolver.pool();

    // Fail-closed fast-path fallback BEFORE opening any write transaction:
    // if this org has a live outbound email provider and a valid web base URL,
    // delegate to Go so its integration mailer sends the invitation link.
    if should_fallback_for_mailer(pool, &ctx.org_id).await
        && let Some(proxy) = state.proxy.as_ref()
    {
        let reconstructed = Request::from_parts(parts, body);
        return proxy.forward(reconstructed, &req_id).await;
    }

    write_unversioned(invite_member_core(pool, &ctx, body).await)
}

pub async fn revoke_invitation(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, MEMBERS_WRITE_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_unversioned(revoke_invitation_core(&state, &ctx, &id).await)
}

pub async fn set_member_role(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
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
        MEMBERS_ROLE_SET_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(set_member_role_core(&state, &ctx, body).await)
}

pub async fn remove_member(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, MEMBERS_WRITE_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_unversioned(remove_member_core(&state, &uri, &ctx).await)
}

pub async fn transfer_owner(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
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
        MEMBERS_ROLE_SET_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(transfer_owner_core(&state, &ctx, body).await)
}

async fn invite_member_core(pool: &PgPool, ctx: &AuthContext, body: Body) -> OpResult {
    let Some(map) = decode_json_object(body).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "email_required",
            "email is required",
            None,
        );
    };

    let email = map
        .get("email")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let role_name = map
        .get("role")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("viewer");

    match role_defined_for_org(pool, &ctx.org_id, role_name).await {
        Ok(true) => {}
        Ok(false) => {
            let mut params = Map::new();
            params.insert("role".to_owned(), Value::String(role_name.to_owned()));
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "members_role_not_defined",
                r#"role "{{role}}" is not defined for this org"#,
                Some(params),
            );
        }
        Err(_) => return OpResult::internal_error(),
    }

    if email.is_empty() {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "email_required",
            "email is required",
            None,
        );
    }
    if !is_valid_email(&email) || email.len() > 254 {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "email_invalid",
            "email format is invalid",
            None,
        );
    }

    let invite_id = Uuid::new_v4().to_string();
    let lock_key = invitation_lifecycle_lock_key(&ctx.org_id, &email);

    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return OpResult::internal_error(),
    };
    if db_org::lock_invitation_lifecycle_tx(&mut tx, &lock_key)
        .await
        .is_err()
    {
        return OpResult::internal_error();
    }
    match db_org::find_org_member_row_by_email_tx(&mut tx, &ctx.org_id, &email).await {
        Ok(Some(_)) => {
            let mut params = Map::new();
            params.insert("email".to_owned(), Value::String(email));
            return OpResult::error(
                StatusCode::CONFLICT,
                "member_exists",
                "Member already exists for this org",
                Some(params),
            );
        }
        Ok(None) => {}
        Err(_) => return OpResult::internal_error(),
    }

    let affected = match db_org::create_or_reactivate_invitation_tx(
        &mut tx,
        &invite_id,
        &ctx.org_id,
        &email,
        role_name,
        &ctx.user_id,
    )
    .await
    {
        Ok(n) => n,
        Err(_) => return OpResult::internal_error(),
    };
    if affected != 1 {
        let mut params = Map::new();
        params.insert("email".to_owned(), Value::String(email));
        return OpResult::error(
            StatusCode::CONFLICT,
            "invitation_pending_exists",
            "Invitation already pending for this email",
            Some(params),
        );
    }

    let audit_id = Uuid::new_v4().to_string();
    let meta = serde_json::json!({ "email": email, "role": role_name });
    let user_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    if insert_audit_log_row_tx(
        &mut tx,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id,
            action: "invitation.created",
            target_type: Some("invitation"),
            target_id: Some(&invite_id),
            metadata: &meta,
        },
    )
    .await
    .is_err()
    {
        return OpResult::internal_error();
    }
    if tx.commit().await.is_err() {
        return OpResult::internal_error();
    }

    OpResult::ok(&serde_json::json!({
        "emailSent": false,
        "id": invite_id,
        "status": "pending",
    }))
}

async fn revoke_invitation_core(state: &AppState, ctx: &AuthContext, id: &str) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    if id.is_empty() {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "members_invitation_id_required",
            "invitation id is required",
            None,
        );
    }

    let mut tx = match resolver.pool().begin().await {
        Ok(tx) => tx,
        Err(_) => return OpResult::internal_error(),
    };
    let Some(target) = (match db_org::get_org_invitation_lock_target_tx(&mut tx, id, &ctx.org_id)
        .await
    {
        Ok(t) => t,
        Err(_) => return OpResult::internal_error(),
    }) else {
        return OpResult::error(
            StatusCode::NOT_FOUND,
            "members_invitation_not_found",
            "invitation not found or not pending",
            None,
        );
    };

    let lock_key = invitation_lifecycle_lock_key(&target.org_id, &target.email);
    if db_org::lock_invitation_lifecycle_tx(&mut tx, &lock_key)
        .await
        .is_err()
    {
        return OpResult::internal_error();
    }

    let revoked = match db_org::revoke_pending_invitation_tx(&mut tx, id, &ctx.org_id).await {
        Ok(n) => n,
        Err(_) => return OpResult::internal_error(),
    };
    if revoked == 0 {
        return OpResult::error(
            StatusCode::NOT_FOUND,
            "members_invitation_not_found",
            "invitation not found or not pending",
            None,
        );
    }

    let audit_id = Uuid::new_v4().to_string();
    let user_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let empty_meta = serde_json::json!({});
    if insert_audit_log_row_tx(
        &mut tx,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id,
            action: "invitation.revoked",
            target_type: Some("invitation"),
            target_id: Some(id),
            metadata: &empty_meta,
        },
    )
    .await
    .is_err()
    {
        return OpResult::internal_error();
    }
    if tx.commit().await.is_err() {
        return OpResult::internal_error();
    }

    OpResult::ok(&serde_json::json!({ "ok": true }))
}

async fn set_member_role_core(state: &AppState, ctx: &AuthContext, body: Body) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let Some(map) = decode_json_object(body).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "members_user_id_required",
            "userId is required",
            None,
        );
    };
    let target_user_id = map.get("userId").and_then(Value::as_str).unwrap_or("");
    if target_user_id.is_empty() {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "members_user_id_required",
            "userId is required",
            None,
        );
    }
    let raw_role = map.get("role").and_then(Value::as_str).unwrap_or("");
    let role_name = raw_role.trim();
    let pool = resolver.pool();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());

    if target_user_id == ctx.user_id {
        let audit_id = Uuid::new_v4().to_string();
        let meta = serde_json::json!({ "action": "role_set", "attemptedRole": raw_role });
        let _ = insert_audit_log_row(
            pool,
            NewAuditLog {
                id: &audit_id,
                org_id: &ctx.org_id,
                user_id: actor_id,
                action: "member.self_modification_blocked",
                target_type: Some("member"),
                target_id: Some(target_user_id),
                metadata: &meta,
            },
        )
        .await;
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "self_membership_modification",
            "Cannot modify your own membership",
            None,
        );
    }

    match role_defined_for_org(pool, &ctx.org_id, role_name).await {
        Ok(true) => {}
        Ok(false) => {
            let mut params = Map::new();
            params.insert("role".to_owned(), Value::String(role_name.to_owned()));
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "members_role_not_defined",
                r#"role "{{role}}" is not defined for this org"#,
                Some(params),
            );
        }
        Err(_) => return OpResult::internal_error(),
    }

    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return OpResult::internal_error(),
    };
    let owner_user_id = match db_org::lock_organization_owner_tx(&mut tx, &ctx.org_id).await {
        Ok(o) => o,
        Err(_) => return OpResult::internal_error(),
    };
    if !owner_user_id.is_empty() && owner_user_id == target_user_id {
        return OpResult::error(
            StatusCode::CONFLICT,
            "organization_owner_protected",
            "The organization owner cannot be demoted",
            None,
        );
    }

    let updated =
        match db_org::update_org_member_role_tx(&mut tx, &ctx.org_id, target_user_id, role_name)
            .await
        {
            Ok(n) => n,
            Err(_) => return OpResult::internal_error(),
        };
    if updated == 0 {
        return OpResult::error(
            StatusCode::NOT_FOUND,
            "member_not_found",
            "member not found",
            None,
        );
    }

    let audit_id = Uuid::new_v4().to_string();
    let meta = serde_json::json!({ "role": role_name });
    if insert_audit_log_row_tx(
        &mut tx,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "member.role.updated",
            target_type: Some("member"),
            target_id: Some(target_user_id),
            metadata: &meta,
        },
    )
    .await
    .is_err()
    {
        return OpResult::internal_error();
    }
    if tx.commit().await.is_err() {
        return OpResult::internal_error();
    }

    OpResult::ok(&serde_json::json!({ "ok": true }))
}

async fn remove_member_core(state: &AppState, uri: &Uri, ctx: &AuthContext) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let pairs = query_pairs(uri);
    let target_user_id = query_first(&pairs, "userId").unwrap_or("");
    if target_user_id.is_empty() {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "members_user_id_required",
            "userId is required",
            None,
        );
    }

    let pool = resolver.pool();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());

    if target_user_id == ctx.user_id {
        let audit_id = Uuid::new_v4().to_string();
        let meta = serde_json::json!({ "action": "remove" });
        let _ = insert_audit_log_row(
            pool,
            NewAuditLog {
                id: &audit_id,
                org_id: &ctx.org_id,
                user_id: actor_id,
                action: "member.self_modification_blocked",
                target_type: Some("member"),
                target_id: Some(target_user_id),
                metadata: &meta,
            },
        )
        .await;
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "self_membership_modification",
            "Cannot modify your own membership",
            None,
        );
    }

    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return OpResult::internal_error(),
    };
    let owner_user_id = match db_org::lock_organization_owner_tx(&mut tx, &ctx.org_id).await {
        Ok(o) => o,
        Err(_) => return OpResult::internal_error(),
    };
    if !owner_user_id.is_empty() && owner_user_id == target_user_id {
        return OpResult::error(
            StatusCode::CONFLICT,
            "organization_owner_protected",
            "The organization owner cannot be removed",
            None,
        );
    }

    let removed = match db_org::delete_org_member_tx(&mut tx, &ctx.org_id, target_user_id).await {
        Ok(n) => n,
        Err(_) => return OpResult::internal_error(),
    };
    if removed == 0 {
        return OpResult::error(
            StatusCode::NOT_FOUND,
            "member_not_found",
            "Member not found",
            None,
        );
    }

    let audit_id = Uuid::new_v4().to_string();
    let empty_meta = serde_json::json!({});
    if insert_audit_log_row_tx(
        &mut tx,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "member.removed",
            target_type: Some("member"),
            target_id: Some(target_user_id),
            metadata: &empty_meta,
        },
    )
    .await
    .is_err()
    {
        return OpResult::internal_error();
    }
    if tx.commit().await.is_err() {
        return OpResult::internal_error();
    }

    OpResult::ok(&serde_json::json!({ "ok": true }))
}

async fn transfer_owner_core(state: &AppState, ctx: &AuthContext, body: Body) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let Some(map) = decode_json_object(body).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "members_user_id_required",
            "userId is required",
            None,
        );
    };
    let target_user_id = map
        .get("userId")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if target_user_id.is_empty() {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "members_user_id_required",
            "userId is required",
            None,
        );
    }

    let mut tx = match resolver.pool().begin().await {
        Ok(tx) => tx,
        Err(_) => return OpResult::internal_error(),
    };
    let current_owner = match db_org::lock_organization_owner_tx(&mut tx, &ctx.org_id).await {
        Ok(o) => o,
        Err(_) => return OpResult::internal_error(),
    };
    if current_owner.is_empty() || current_owner != ctx.user_id {
        return OpResult::error(
            StatusCode::FORBIDDEN,
            "organization_owner_required",
            "Only the organization owner can transfer ownership",
            None,
        );
    }
    if target_user_id == current_owner {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "organization_owner_same",
            "This member already owns the organization",
            None,
        );
    }

    match db_org::get_org_membership_tx(&mut tx, &ctx.org_id, target_user_id).await {
        Ok(Some(_)) => {}
        Ok(None) => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "member_not_found",
                "Member not found",
                None,
            );
        }
        Err(_) => return OpResult::internal_error(),
    }

    match db_org::update_org_member_role_tx(&mut tx, &ctx.org_id, target_user_id, "admin").await {
        Ok(1) => {}
        Ok(_) => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "member_not_found",
                "Member not found",
                None,
            );
        }
        Err(_) => return OpResult::internal_error(),
    }

    match db_org::transfer_organization_owner_tx(
        &mut tx,
        &ctx.org_id,
        &current_owner,
        target_user_id,
    )
    .await
    {
        Ok(1) => {}
        Ok(_) => {
            return OpResult::error(
                StatusCode::FORBIDDEN,
                "organization_owner_required",
                "Only the organization owner can transfer ownership",
                None,
            );
        }
        Err(_) => return OpResult::internal_error(),
    }

    let audit_id = Uuid::new_v4().to_string();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let meta = serde_json::json!({
        "previousOwnerUserId": current_owner,
        "newOwnerUserId": target_user_id,
    });
    if insert_audit_log_row_tx(
        &mut tx,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "organization.owner.transferred",
            target_type: Some("organization"),
            target_id: Some(&ctx.org_id),
            metadata: &meta,
        },
    )
    .await
    .is_err()
    {
        return OpResult::internal_error();
    }
    if tx.commit().await.is_err() {
        return OpResult::internal_error();
    }

    OpResult::ok(&serde_json::json!({ "ok": true, "ownerUserId": target_user_id }))
}

async fn role_defined_for_org(
    pool: &PgPool,
    org_id: &str,
    role_name: &str,
) -> Result<bool, sqlx::Error> {
    if Role::parse(role_name).is_some() {
        return Ok(true);
    }
    Ok(db_auth::get_org_role(pool, org_id, role_name)
        .await?
        .is_some())
}

async fn should_fallback_for_mailer(pool: &PgPool, org_id: &str) -> bool {
    let Ok(raw_base) = std::env::var("JANUSLY_WEB_BASE_URL") else {
        return false;
    };
    let Ok(parsed) = Url::parse(raw_base.trim()) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return false;
    }

    let provider = db_org::get_org_config_value(pool, org_id, "email.provider")
        .await
        .ok()
        .flatten()
        .and_then(|j| serde_json::from_str::<String>(j.0.get()).ok())
        .or_else(|| std::env::var("JANUSLY_EMAIL_PROVIDER").ok())
        .unwrap_or_default();
    let trimmed = provider.trim();
    !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("noop")
}

fn is_valid_email(email: &str) -> bool {
    if email.chars().any(char::is_whitespace) {
        return false;
    }
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    if local.is_empty() || domain.is_empty() || domain.contains('@') {
        return false;
    }
    let Some((host, tld)) = domain.split_once('.') else {
        return false;
    };
    !host.is_empty() && !tld.is_empty()
}

async fn decode_json_object(body: Body) -> Option<Map<String, Value>> {
    let bytes = to_bytes(body, MAX_BODY_BYTES).await.ok()?;
    let val: Value = serde_json::from_slice(&bytes).ok()?;
    val.as_object().cloned()
}
