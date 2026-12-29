use std::collections::HashSet;

use axum::body::{to_bytes, Body};
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use janusly_core::rbac::{
    coerce_admin_floor, default_permissions_sorted, is_permission, Role,
    MANDATORY_ADMIN_PERMISSIONS, PERMISSION_CATALOG,
};
use janusly_db::auth::{self as db_auth, OrgRoleRow};
use janusly_db::credentials::{insert_audit_log_row_tx, NewAuditLog};
use janusly_db::org_admin as db_org;
use serde::Serialize;
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::auth::{AuthContext, RouteGate};
use crate::response::{write_unversioned, OpResult};
use crate::routes::authenticate_and_gate;
use crate::{AppState, RequestId};

const MAX_BODY_BYTES: usize = 1024 * 1024;
const MAX_DESCRIPTION_BYTES: usize = 240;

const ROLES_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("members.read"),
};
const ROLES_WRITE_GATE: RouteGate = RouteGate {
    role: Some(Role::Admin),
    permission: Some("org.permissions.write"),
};

#[derive(Serialize)]
struct CatalogEntryView {
    category: &'static str,
    #[serde(rename = "defaultRoles")]
    default_roles: Vec<&'static str>,
    description: &'static str,
    key: &'static str,
}

#[derive(Serialize)]
struct CatalogResponse {
    catalog: Vec<CatalogEntryView>,
    #[serde(rename = "mandatoryAdminPermissions")]
    mandatory_admin_permissions: &'static [&'static str],
}

pub async fn get_permissions_catalog(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    if let Err(res) =
        authenticate_and_gate(&state, &method, &uri, &headers, &req_id, ROLES_READ_GATE).await
    {
        return res;
    }

    let catalog: Vec<CatalogEntryView> = PERMISSION_CATALOG
        .iter()
        .map(|entry| {
            let mut roles = Vec::with_capacity(3);
            for role in [Role::Viewer, Role::Editor, Role::Admin] {
                if entry.granted_by_default(role) {
                    roles.push(role.as_str());
                }
            }
            CatalogEntryView {
                category: entry.category,
                default_roles: roles,
                description: entry.description,
                key: entry.key,
            }
        })
        .collect();

    write_unversioned(OpResult::ok(&CatalogResponse {
        catalog,
        mandatory_admin_permissions: MANDATORY_ADMIN_PERMISSIONS,
    }))
}

pub async fn list_roles(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, ROLES_READ_GATE)
        .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    let rows = match db_org::list_org_roles(resolver.pool(), &ctx.org_id).await {
        Ok(r) => r,
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };

    let mut by_name = HashSet::new();
    let mut roles: Vec<Value> = Vec::with_capacity(rows.len() + 3);
    for row in rows {
        by_name.insert(row.name.clone());
        roles.push(role_view_from(&row));
    }

    for builtin in [Role::Viewer, Role::Editor, Role::Admin] {
        let name = builtin.as_str();
        if !by_name.contains(name) {
            roles.push(serde_json::json!({
                "description": Value::Null,
                "grantedPermissions": default_permissions_sorted(builtin),
                "inheritsFrom": name,
                "isBuiltin": true,
                "name": name,
            }));
        }
    }

    write_unversioned(OpResult::ok(&serde_json::json!({ "roles": roles })))
}

pub async fn create_role(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, ROLES_WRITE_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_unversioned(create_role_core(&state, &ctx, body).await)
}

pub async fn update_role(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(raw_name): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, ROLES_WRITE_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_unversioned(update_role_core(&state, &ctx, &raw_name, body).await)
}

pub async fn delete_role(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(raw_name): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, ROLES_WRITE_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_unversioned(delete_role_core(&state, &ctx, &raw_name).await)
}

async fn create_role_core(state: &AppState, ctx: &AuthContext, body: Body) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let Some(map) = decode_json_object(body).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "roles_name_invalid",
            "name must match /^[a-z0-9_-]{1,32}$/",
            None,
        );
    };

    let name = map
        .get("name")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if !is_valid_role_name(&name) {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "roles_name_invalid",
            "name must match /^[a-z0-9_-]{1,32}$/",
            None,
        );
    }
    if Role::parse(&name).is_some() {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "roles_builtin_name",
            "cannot create a custom role with a built-in name; use POST /org/roles/:name to override a built-in",
            None,
        );
    }

    let inherits_from = map
        .get("inheritsFrom")
        .and_then(Value::as_str)
        .and_then(Role::parse)
        .unwrap_or(Role::Viewer)
        .as_str();

    let permissions = match parse_permissions(map.get("grantedPermissions")) {
        Ok(p) => p,
        Err(msg) => {
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "roles_permissions_invalid",
                msg,
                None,
            );
        }
    };

    let pool = resolver.pool();
    match db_auth::get_org_role(pool, &ctx.org_id, &name).await {
        Ok(Some(_)) => {
            let mut params = Map::new();
            params.insert("name".to_owned(), Value::String(name));
            return OpResult::error(
                StatusCode::CONFLICT,
                "role_already_exists",
                "role with this name already exists",
                Some(params),
            );
        }
        Ok(None) => {}
        Err(_) => return OpResult::internal_error(),
    }

    let role_id = Uuid::new_v4().to_string();
    let grants_val = permissions.as_ref().map(|p| serde_json::json!(p));
    let description = map
        .get("description")
        .and_then(Value::as_str)
        .map(|s| truncate_bytes(s, MAX_DESCRIPTION_BYTES))
        .filter(|s| !s.is_empty());

    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return OpResult::internal_error(),
    };
    if db_org::insert_org_role_tx(
        &mut tx,
        &role_id,
        &ctx.org_id,
        &name,
        inherits_from,
        description.as_deref(),
        false,
        grants_val.as_ref(),
    )
    .await
    .is_err()
    {
        return OpResult::internal_error();
    }

    let audit_id = Uuid::new_v4().to_string();
    let audit_meta = serde_json::json!({
        "name": name,
        "inheritsFrom": inherits_from,
        "grantedPermissions": permissions,
    });
    let user_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    if insert_audit_log_row_tx(
        &mut tx,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id,
            action: "org.role.created",
            target_type: Some("org_role"),
            target_id: Some(&role_id),
            metadata: &audit_meta,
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

    match db_auth::get_org_role(pool, &ctx.org_id, &name).await {
        Ok(Some(row)) => OpResult::ok(&role_view_from(&row)),
        _ => OpResult::internal_error(),
    }
}

async fn update_role_core(
    state: &AppState,
    ctx: &AuthContext,
    raw_name: &str,
    body: Body,
) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let name = raw_name.trim().to_ascii_lowercase();
    if name.is_empty() {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "roles_name_required",
            "role name is required",
            None,
        );
    }

    let Some(map) = decode_json_object(body).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "roles_no_updatable_fields",
            "no updatable fields provided",
            None,
        );
    };

    let inherits_from_in = map
        .get("inheritsFrom")
        .map(|v| v.as_str().unwrap_or("").to_owned());
    let description_in = map
        .get("description")
        .map(|v| v.as_str().unwrap_or("").to_owned());
    let has_grants = map.contains_key("grantedPermissions");

    let is_builtin_target = Role::parse(&name).is_some();
    let pool = resolver.pool();
    let existing = match db_auth::get_org_role(pool, &ctx.org_id, &name).await {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    };
    if !is_builtin_target && existing.is_none() {
        return OpResult::error(
            StatusCode::NOT_FOUND,
            "role_not_found",
            "role not found",
            None,
        );
    }
    if inherits_from_in.is_some() && is_builtin_target {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "roles_inherits_immutable",
            "inheritsFrom is immutable on built-in roles",
            None,
        );
    }
    if let Some(ref inh) = inherits_from_in
        && Role::parse(inh).is_none()
    {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "roles_inherits_invalid",
            "inheritsFrom must be one of viewer | editor | admin",
            None,
        );
    }

    let mut permissions: Option<Vec<String>> = None;
    let mut coerced: Vec<String> = Vec::new();
    if has_grants {
        let parsed = match parse_permissions(map.get("grantedPermissions")) {
            Ok(p) => p,
            Err(msg) => {
                return OpResult::error(
                    StatusCode::BAD_REQUEST,
                    "roles_permissions_invalid",
                    msg,
                    None,
                );
            }
        };
        if let Some(list) = parsed {
            let (m, c) = coerce_admin_floor(&name, &list);
            permissions = Some(m);
            coerced = c;
        }
    }

    if !has_grants && inherits_from_in.is_none() && description_in.is_none() {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "roles_no_updatable_fields",
            "no updatable fields provided",
            None,
        );
    }

    let action = if is_builtin_target {
        "org.permissions.override_set"
    } else {
        "org.role.updated"
    };

    let grants_val = permissions.as_ref().map(|p| serde_json::json!(p));
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return OpResult::internal_error(),
    };

    let saved_id = if existing.is_none() {
        let id = Uuid::new_v4().to_string();
        let desc = description_in
            .as_deref()
            .map(|s| truncate_bytes(s, MAX_DESCRIPTION_BYTES))
            .filter(|s| !s.is_empty());
        if db_org::insert_org_role_tx(
            &mut tx,
            &id,
            &ctx.org_id,
            &name,
            &name,
            desc.as_deref(),
            true,
            grants_val.as_ref(),
        )
        .await
        .is_err()
        {
            return OpResult::internal_error();
        }
        id
    } else {
        let desc = description_in
            .as_deref()
            .map(|s| truncate_bytes(s, MAX_DESCRIPTION_BYTES));
        match db_org::update_org_role_tx(
            &mut tx,
            &ctx.org_id,
            &name,
            grants_val.as_ref(),
            desc.as_deref(),
            inherits_from_in.as_deref(),
        )
        .await
        {
            Ok(updated) => updated.id,
            Err(_) => return OpResult::internal_error(),
        }
    };

    let mut meta = Map::new();
    meta.insert("name".to_owned(), Value::String(name.clone()));
    if let Some(ref p) = permissions {
        meta.insert("grantedPermissions".to_owned(), serde_json::json!(p));
    }
    if let Some(ref inh) = inherits_from_in {
        meta.insert("inheritsFrom".to_owned(), Value::String(inh.clone()));
        if let Some(ref ex) = existing
            && &ex.inherits_from != inh
        {
            meta.insert(
                "previousInheritsFrom".to_owned(),
                Value::String(ex.inherits_from.clone()),
            );
        }
    }
    if !coerced.is_empty() {
        meta.insert("coerced".to_owned(), serde_json::json!(coerced));
    }

    let audit_id = Uuid::new_v4().to_string();
    let user_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    if insert_audit_log_row_tx(
        &mut tx,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id,
            action,
            target_type: Some("org_role"),
            target_id: Some(&saved_id),
            metadata: &Value::Object(meta),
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

    match db_auth::get_org_role(pool, &ctx.org_id, &name).await {
        Ok(Some(row)) => OpResult::ok(&role_view_from(&row)),
        _ => OpResult::internal_error(),
    }
}

async fn delete_role_core(state: &AppState, ctx: &AuthContext, raw_name: &str) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let name = raw_name.trim().to_ascii_lowercase();
    if name.is_empty() {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "roles_name_required",
            "role name is required",
            None,
        );
    }

    let pool = resolver.pool();
    let Some(existing) = (match db_auth::get_org_role(pool, &ctx.org_id, &name).await {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    }) else {
        if Role::parse(&name).is_some() {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "roles_override_not_found",
                "no override exists for this built-in role",
                None,
            );
        }
        return OpResult::error(
            StatusCode::NOT_FOUND,
            "role_not_found",
            "role not found",
            None,
        );
    };

    let user_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());

    if Role::parse(&name).is_some() {
        let mut tx = match pool.begin().await {
            Ok(tx) => tx,
            Err(_) => return OpResult::internal_error(),
        };
        if db_org::delete_org_role_tx(&mut tx, &ctx.org_id, &name)
            .await
            .is_err()
        {
            return OpResult::internal_error();
        }
        let audit_id = Uuid::new_v4().to_string();
        let meta = serde_json::json!({ "name": name });
        if insert_audit_log_row_tx(
            &mut tx,
            NewAuditLog {
                id: &audit_id,
                org_id: &ctx.org_id,
                user_id,
                action: "org.permissions.override_cleared",
                target_type: Some("org_role"),
                target_id: Some(&existing.id),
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
        return OpResult::ok(&serde_json::json!({ "ok": true, "reverted": true }));
    }

    let members_affected = match db_org::count_members_in_role(pool, &ctx.org_id, &name).await {
        Ok(c) => c,
        Err(_) => return OpResult::internal_error(),
    };
    if members_affected > 0 {
        let payload = serde_json::json!({
            "code": "role_in_use",
            "error": "cannot delete a role with active members",
            "membersAffected": members_affected,
            "params": { "membersAffected": members_affected },
        });
        return OpResult {
            status: StatusCode::CONFLICT,
            code: Some("role_in_use".to_owned()),
            message: Some("cannot delete a role with active members".to_owned()),
            params: None,
            unversioned_extras: None,
            data_raw: serde_json::value::to_raw_value(&payload).ok(),
        };
    }

    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return OpResult::internal_error(),
    };
    if db_org::delete_org_role_tx(&mut tx, &ctx.org_id, &name)
        .await
        .is_err()
    {
        return OpResult::internal_error();
    }
    let audit_id = Uuid::new_v4().to_string();
    let meta = serde_json::json!({
        "name": name,
        "inheritsFrom": existing.inherits_from,
    });
    if insert_audit_log_row_tx(
        &mut tx,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id,
            action: "org.role.deleted",
            target_type: Some("org_role"),
            target_id: Some(&existing.id),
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

fn role_view_from(row: &OrgRoleRow) -> Value {
    let grants: Value = match row.granted_permissions.as_ref() {
        Some(raw) if !raw.0.get().is_empty() && raw.0.get() != "null" => {
            let keys: Vec<String> = serde_json::from_str(raw.0.get()).unwrap_or_default();
            serde_json::json!(keys)
        }
        _ if row.is_builtin => Role::parse(&row.name)
            .map(|r| serde_json::json!(default_permissions_sorted(r)))
            .unwrap_or(Value::Null),
        _ => Value::Null,
    };

    serde_json::json!({
        "description": row.description,
        "grantedPermissions": grants,
        "id": row.id,
        "inheritsFrom": row.inherits_from,
        "isBuiltin": row.is_builtin,
        "name": row.name,
        "orgId": row.org_id,
    })
}

fn parse_permissions(raw: Option<&Value>) -> Result<Option<Vec<String>>, &'static str> {
    match raw {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(list)) => {
            let mut keys = Vec::with_capacity(list.len());
            for item in list {
                let Some(key) = item.as_str() else {
                    return Err("unknown permission key");
                };
                if !is_permission(key) {
                    return Err("unknown permission key");
                }
                keys.push(key.to_owned());
            }
            Ok(Some(keys))
        }
        Some(_) => Err("grantedPermissions must be an array"),
    }
}

fn is_valid_role_name(name: &str) -> bool {
    let len = name.len();
    (1..=32).contains(&len)
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

fn truncate_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut end = max_bytes;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

async fn decode_json_object(body: Body) -> Option<Map<String, Value>> {
    let bytes = to_bytes(body, MAX_BODY_BYTES).await.ok()?;
    let val: Value = serde_json::from_slice(&bytes).ok()?;
    val.as_object().cloned()
}
