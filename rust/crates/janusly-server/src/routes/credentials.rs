use std::collections::{HashMap, HashSet};

use axum::body::{Body, to_bytes};
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use chrono::{DateTime, Duration, Utc};
use janusly_core::rbac::Role;
use janusly_core::secretstore::{
    CredentialMasterKeyRing, MAX_SECRET_BYTES, SecretStoreError, StoredEnvelope,
    credential_secret_ref, env_ref_allowed, is_managed_credential_secret_ref,
    parse_credential_secret_ref,
};
use janusly_core::wire::{format_millis_utc, format_rfc3339_nano, raw_or_null};
use janusly_db::credentials::{self as db_cred, NewAuditLog, NewSecretVersion};
use serde::Serialize;
use serde_json::value::RawValue;
use serde_json::{Map, Value};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::auth::{AuthContext, RouteGate};
use crate::response::{OpResult, write_unversioned};
use crate::routes::authenticate_and_gate;
use crate::{AppState, RequestId};

const CREDENTIAL_NAME_MAX: usize = 200;
const CREDENTIAL_KIND_MAX: usize = 100;
const ENV_VAR_NAME_MAX: usize = 256;
const USAGE_LOOKBACK_DAYS: i64 = 30;
const MAX_BODY_BYTES: usize = 1024 * 1024;
const MAX_ENV_REFS_JSON_BYTES: usize = 16 * 1024;
const MAX_ENV_REFS: usize = 32;

const CREDENTIALS_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("credentials.read"),
};
const CREDENTIALS_WRITE_GATE: RouteGate = RouteGate {
    role: Some(Role::Admin),
    permission: Some("credentials.write"),
};

#[derive(Serialize)]
struct CredentialListItem {
    #[serde(rename = "createdAt")]
    created_at: Option<String>,
    #[serde(rename = "createdBy")]
    created_by: Option<String>,
    #[serde(rename = "expiresAt")]
    expires_at: Option<String>,
    id: String,
    kind: String,
    metadata: Box<RawValue>,
    name: String,
    #[serde(rename = "orgId")]
    org_id: String,
    storage: &'static str,
}

#[derive(Serialize)]
struct CredentialHealthEntry {
    #[serde(rename = "expiresAt")]
    expires_at: Option<String>,
    id: String,
    kind: String,
    #[serde(rename = "lastErrorAt")]
    last_error_at: Option<String>,
    #[serde(rename = "lastErrorMessage")]
    last_error_message: Option<String>,
    #[serde(rename = "lastUsedAt")]
    last_used_at: Option<String>,
    name: String,
    #[serde(rename = "referencingWorkflowIds")]
    referencing_workflow_ids: Vec<String>,
    #[serde(rename = "secretRefPresent")]
    secret_ref_present: bool,
    #[serde(rename = "usageCount30d")]
    usage_count_30d: usize,
}

#[derive(Serialize)]
struct McpConnectionHealthEntry {
    alias: String,
    enabled: bool,
    id: String,
    #[serde(rename = "secretRefsPresent")]
    secret_refs_present: bool,
    status: String,
    transport: String,
}

#[derive(Serialize)]
struct CredentialHealthResponse {
    credentials: Vec<CredentialHealthEntry>,
    #[serde(rename = "managedStorageAvailable")]
    managed_storage_available: bool,
    #[serde(rename = "mcpConnections")]
    mcp_connections: Vec<McpConnectionHealthEntry>,
}

struct SecretInput {
    managed: bool,
    value: String,
}

pub async fn list_credentials(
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
        CREDENTIALS_READ_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    let rows = match db_cred::list_credentials(resolver.pool(), &ctx.org_id).await {
        Ok(r) => r,
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };

    let items: Vec<CredentialListItem> = rows
        .into_iter()
        .map(|row| {
            let storage = if is_managed_credential_secret_ref(&row.secret_ref) {
                "managed"
            } else {
                "environment"
            };
            CredentialListItem {
                created_at: row.created_at.map(format_millis_utc),
                created_by: row.created_by,
                expires_at: row.expires_at.map(format_millis_utc),
                id: row.id,
                kind: row.kind,
                metadata: raw_or_null(row.metadata.map(|j| j.0)),
                name: row.name,
                org_id: row.org_id,
                storage,
            }
        })
        .collect();

    write_unversioned(OpResult::ok(&items))
}

pub async fn credential_health(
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
        CREDENTIALS_READ_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(credential_health_core(&state, &ctx).await)
}

pub async fn create_credential(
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
        CREDENTIALS_WRITE_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(create_credential_core(&state, &ctx, body).await)
}

pub async fn bulk_update_credential(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(name): Path<String>,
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
        CREDENTIALS_WRITE_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(bulk_update_credential_core(&state, &ctx, &name, body).await)
}

pub async fn delete_credential(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(name): Path<String>,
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
        CREDENTIALS_WRITE_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(delete_credential_core(&state, &ctx, &name).await)
}

pub async fn set_credential_expiry(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(name): Path<String>,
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
        CREDENTIALS_WRITE_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(set_credential_expiry_core(&state, &ctx, &name, body).await)
}

async fn credential_health_core(state: &AppState, ctx: &AuthContext) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let pool = resolver.pool();

    let rows = match db_cred::list_credentials(pool, &ctx.org_id).await {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    };

    let since = Utc::now() - Duration::days(USAGE_LOOKBACK_DAYS);
    let usage_rows = match db_cred::list_credential_usage_rows(pool, &ctx.org_id, since).await {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    };

    struct UsageAgg {
        last_used_at: Option<DateTime<Utc>>,
        last_error_at: Option<DateTime<Utc>>,
        last_error: Option<String>,
        usage_count: usize,
    }

    let mut usage: HashMap<String, UsageAgg> = HashMap::new();
    for row in usage_rows {
        let Some(name) = row.credential_name.filter(|s| !s.is_empty()) else {
            continue;
        };
        let entry = usage.entry(name).or_insert(UsageAgg {
            last_used_at: None,
            last_error_at: None,
            last_error: None,
            usage_count: 0,
        });
        entry.usage_count += 1;
        if entry.last_used_at.is_none() {
            entry.last_used_at = row.created_at;
        }
        if !row.ok && entry.last_error_at.is_none() {
            entry.last_error_at = row.created_at;
            entry.last_error = row.error_message;
        }
    }

    let dags = match db_cred::list_latest_workflow_version_dags(pool, &ctx.org_id).await {
        Ok(d) => d,
        Err(_) => return OpResult::internal_error(),
    };
    let mut references: HashMap<String, Vec<String>> = HashMap::new();
    for dag_row in dags {
        let Ok(parsed) = serde_json::from_str::<Value>(dag_row.dag_json.0.get()) else {
            return OpResult::internal_error();
        };
        let mut seen = HashSet::new();
        if let Some(nodes) = parsed.get("nodes").and_then(Value::as_array) {
            for node in nodes {
                if let Some(cfg) = node.get("config").and_then(Value::as_object)
                    && let Some(cred_name) = credential_name_from_config(cfg)
                    && seen.insert(cred_name.to_owned())
                {
                    references
                        .entry(cred_name.to_owned())
                        .or_default()
                        .push(dag_row.workflow_id.clone());
                }
            }
        }
    }

    let mut entries = Vec::with_capacity(rows.len());
    for row in rows {
        let present = has_credential_secret_ref(
            pool,
            state.master_keys.as_ref(),
            &ctx.org_id,
            &row.secret_ref,
        )
        .await;
        let agg = usage.get(&row.name);
        let referencing = references.get(&row.name).cloned().unwrap_or_default();
        entries.push(CredentialHealthEntry {
            id: row.id,
            name: row.name,
            kind: row.kind,
            secret_ref_present: present,
            last_used_at: agg.and_then(|a| a.last_used_at).map(format_millis_utc),
            last_error_at: agg.and_then(|a| a.last_error_at).map(format_millis_utc),
            last_error_message: agg.and_then(|a| a.last_error.clone()),
            usage_count_30d: agg.map(|a| a.usage_count).unwrap_or(0),
            referencing_workflow_ids: referencing,
            expires_at: row.expires_at.map(format_millis_utc),
        });
    }

    let mcp_rows = match db_cred::list_mcp_connections_for_health(pool, &ctx.org_id).await {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    };
    let mut mcp_entries = Vec::with_capacity(mcp_rows.len());
    for conn in mcp_rows {
        let raw_refs = conn.env_refs.as_ref().map(|j| j.0.get()).unwrap_or("");
        let refs_present = match parse_mcp_env_refs(raw_refs) {
            Ok(env_names) => {
                let mut ok = true;
                for name in env_names {
                    if !has_credential_secret_ref(
                        pool,
                        state.master_keys.as_ref(),
                        &ctx.org_id,
                        &name,
                    )
                    .await
                    {
                        ok = false;
                        break;
                    }
                }
                ok
            }
            Err(()) => false,
        };
        mcp_entries.push(McpConnectionHealthEntry {
            id: conn.id,
            alias: conn.alias,
            transport: conn.transport,
            enabled: conn.enabled,
            status: conn.status,
            secret_refs_present: refs_present,
        });
    }

    OpResult::ok(&CredentialHealthResponse {
        credentials: entries,
        mcp_connections: mcp_entries,
        managed_storage_available: state.master_keys.is_some(),
    })
}

async fn create_credential_core(state: &AppState, ctx: &AuthContext, body: Body) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let Some(map) = decode_json_object(body).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "credentials_fields_required",
            "name, kind, and one secret source are required",
            None,
        );
    };

    let name = map
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let kind = map
        .get("kind")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if name.is_empty()
        || name.len() > CREDENTIAL_NAME_MAX
        || kind.is_empty()
        || kind.len() > CREDENTIAL_KIND_MAX
    {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "credentials_fields_required",
            "name, kind, and one secret source are required",
            None,
        );
    }

    let secret = match parse_secret_input(&map, "secretValue", "secretRef") {
        Ok(s) => s,
        Err("required") => {
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "credentials_fields_required",
                "Provide exactly one of secretValue or secretRef",
                None,
            );
        }
        Err("reserved") => {
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "credentials_reserved_secret_ref",
                "secretRef names a reserved platform variable; use the managed store or a JANUSLY_CRED_ name",
                None,
            );
        }
        Err(_) => {
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "credentials_invalid_secret_ref",
                "Provide exactly one of secretValue or secretRef",
                None,
            );
        }
    };

    let expires_at = match parse_future_expiry(map.get("expiresAt")) {
        Ok(dt) => dt,
        Err(()) => {
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "credentials_invalid_expiry",
                "expiresAt must be a valid future ISO date or null",
                None,
            );
        }
    };

    let id = Uuid::new_v4().to_string();
    let pool = resolver.pool();
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => {
            return OpResult::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "credentials_create_failed",
                "Creating credential failed",
                None,
            );
        }
    };

    let secret_ref = if secret.managed {
        match create_secret_version_tx(
            &mut tx,
            state.master_keys.as_ref(),
            &ctx.org_id,
            &id,
            &secret.value,
            &ctx.user_id,
        )
        .await
        {
            Ok(managed_ref) => managed_ref,
            Err(SecretStoreError::RootKeyMissing | SecretStoreError::RootKeyInvalid) => {
                return OpResult::error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "credentials_secret_store_unavailable",
                    "Managed secret storage is not configured",
                    None,
                );
            }
            Err(_) => {
                return OpResult::error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "credentials_create_failed",
                    "Creating credential failed",
                    None,
                );
            }
        }
    } else {
        secret.value
    };

    let metadata = match map.get("metadata").and_then(Value::as_object) {
        Some(obj) => Value::Object(obj.clone()),
        None => Value::Object(Map::new()),
    };

    let created_by = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    if let Err(err) = db_cred::insert_credential_full_tx(
        &mut tx,
        &id,
        &ctx.org_id,
        name,
        kind,
        &secret_ref,
        &metadata,
        expires_at,
        created_by,
    )
    .await
    {
        if err.to_string().contains("credentials_org_name_idx") {
            return OpResult::error(
                StatusCode::CONFLICT,
                "credentials_conflict",
                "Credential name already exists",
                None,
            );
        }
        return OpResult::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "credentials_create_failed",
            "Creating credential failed",
            None,
        );
    }

    let audit_meta = serde_json::json!({
        "kind": kind,
        "storage": if secret.managed { "managed" } else { "legacy" },
        "hasExpiry": expires_at.is_some(),
    });
    let audit_id = Uuid::new_v4().to_string();
    if db_cred::insert_audit_log_row_tx(
        &mut tx,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: created_by,
            action: "credential.created",
            target_type: Some("credential"),
            target_id: Some(&id),
            metadata: &audit_meta,
        },
    )
    .await
    .is_err()
    {
        return OpResult::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "credentials_create_failed",
            "Creating credential failed",
            None,
        );
    }

    if tx.commit().await.is_err() {
        return OpResult::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "credentials_create_failed",
            "Creating credential failed",
            None,
        );
    }

    OpResult::ok(&serde_json::json!({ "id": id }))
}

async fn bulk_update_credential_core(
    state: &AppState,
    ctx: &AuthContext,
    name: &str,
    body: Body,
) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let Some(map) = decode_json_object(body).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        );
    };

    let pool = resolver.pool();
    let Some(credential) = (match db_cred::get_credential_by_org_name(pool, &ctx.org_id, name).await
    {
        Ok(c) => c,
        Err(_) => return OpResult::internal_error(),
    }) else {
        return OpResult::error(
            StatusCode::NOT_FOUND,
            "credentials_not_found",
            "credential not found",
            None,
        );
    };

    if map.get("dryRun").and_then(Value::as_bool) == Some(true) {
        let affected = resolve_credential_references(pool, &ctx.org_id, name).await;
        return OpResult::ok(&serde_json::json!({
            "credentialName": name,
            "kind": credential.kind,
            "updatedAt": credential.updated_at.map(format_rfc3339_nano),
            "affected": affected,
            "affectedCount": affected.len(),
        }));
    }

    let secret = match parse_secret_input(&map, "newSecretValue", "newSecretRef") {
        Ok(s) => s,
        Err("reserved") => {
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "credentials_reserved_secret_ref",
                "newSecretRef names a reserved platform variable; use the managed store or a JANUSLY_CRED_ name",
                None,
            );
        }
        Err(_) => {
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "credentials_invalid_secret_ref",
                "Provide exactly one of newSecretValue or newSecretRef",
                None,
            );
        }
    };

    let if_match_raw = map.get("ifMatch").and_then(Value::as_str).unwrap_or("");
    if if_match_raw.is_empty() {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "credentials_if_match_required",
            "ifMatch is required — send the updatedAt token from the dry-run preview response",
            None,
        );
    }
    let Ok(if_match) = DateTime::parse_from_rfc3339(if_match_raw).map(|dt| dt.with_timezone(&Utc))
    else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "credentials_if_match_invalid",
            "ifMatch must be a valid ISO updatedAt token from the dry-run preview",
            None,
        );
    };

    let affected = resolve_credential_references(pool, &ctx.org_id, name).await;

    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => {
            return OpResult::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "credentials_rotation_failed",
                "Credential rotation failed",
                None,
            );
        }
    };

    let Some(locked) = (match db_cred::lock_credential_by_name_tx(&mut tx, &ctx.org_id, name).await
    {
        Ok(r) => r,
        Err(_) => {
            return OpResult::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "credentials_rotation_failed",
                "Credential rotation failed",
                None,
            );
        }
    }) else {
        return OpResult::error(
            StatusCode::NOT_FOUND,
            "credentials_not_found",
            "credential not found",
            None,
        );
    };

    if locked.updated_at != Some(if_match) {
        return OpResult::error(
            StatusCode::CONFLICT,
            "credential_rotation_conflict",
            "Credential changed since preview; re-preview before rotating",
            None,
        );
    }

    let new_secret_ref = if secret.managed {
        match create_secret_version_tx(
            &mut tx,
            state.master_keys.as_ref(),
            &ctx.org_id,
            &locked.id,
            &secret.value,
            &ctx.user_id,
        )
        .await
        {
            Ok(managed_ref) => managed_ref,
            Err(SecretStoreError::RootKeyMissing | SecretStoreError::RootKeyInvalid) => {
                return OpResult::error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "credentials_secret_store_unavailable",
                    "Managed secret storage is not configured",
                    None,
                );
            }
            Err(_) => {
                return OpResult::error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "credentials_rotation_failed",
                    "Credential rotation failed",
                    None,
                );
            }
        }
    } else {
        secret.value
    };

    let rotated_at = match db_cred::rotate_credential_secret_ref_cas_tx(
        &mut tx,
        &ctx.org_id,
        name,
        &new_secret_ref,
        if_match,
    )
    .await
    {
        Ok(Some(at)) => at,
        Ok(None) => {
            return OpResult::error(
                StatusCode::CONFLICT,
                "credential_rotation_conflict",
                "Credential changed since preview; re-preview before rotating",
                None,
            );
        }
        Err(_) => {
            return OpResult::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "credentials_rotation_failed",
                "Credential rotation failed",
                None,
            );
        }
    };

    if let Some(old_id) = parse_credential_secret_ref(&locked.secret_ref)
        && db_cred::revoke_credential_secret_version_tx(&mut tx, old_id, &ctx.org_id)
            .await
            .is_err()
    {
        return OpResult::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "credentials_rotation_failed",
            "Credential rotation failed",
            None,
        );
    }

    let created_by = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let audit_meta = serde_json::json!({
        "kind": locked.kind,
        "storage": if secret.managed { "managed" } else { "legacy" },
        "affectedWorkflowIds": affected,
        "affectedWorkflowCount": affected.len(),
    });
    let audit_id = Uuid::new_v4().to_string();
    if db_cred::insert_audit_log_row_tx(
        &mut tx,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: created_by,
            action: "credential.bulk_updated",
            target_type: Some("credential"),
            target_id: Some(name),
            metadata: &audit_meta,
        },
    )
    .await
    .is_err()
    {
        return OpResult::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "credentials_rotation_failed",
            "Credential rotation failed",
            None,
        );
    }

    if tx.commit().await.is_err() {
        return OpResult::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "credentials_rotation_failed",
            "Credential rotation failed",
            None,
        );
    }

    OpResult::ok(&serde_json::json!({
        "ok": true,
        "credentialName": name,
        "affected": affected,
        "affectedCount": affected.len(),
        "updatedAt": format_rfc3339_nano(rotated_at),
    }))
}

async fn delete_credential_core(state: &AppState, ctx: &AuthContext, name: &str) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let mut tx = match resolver.pool().begin().await {
        Ok(tx) => tx,
        Err(_) => {
            return OpResult::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "credentials_revoke_failed",
                "Revoking credential failed",
                None,
            );
        }
    };

    let Some(credential) =
        (match db_cred::get_credential_by_org_name_tx(&mut tx, &ctx.org_id, name).await {
            Ok(c) => c,
            Err(_) => {
                return OpResult::error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "credentials_revoke_failed",
                    "Revoking credential failed",
                    None,
                );
            }
        })
    else {
        return OpResult::error(
            StatusCode::NOT_FOUND,
            "credentials_not_found",
            "credential not found",
            None,
        );
    };

    match db_cred::delete_credential_tx(&mut tx, &ctx.org_id, &credential.id).await {
        Ok(0) => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "credentials_not_found",
                "credential not found",
                None,
            );
        }
        Ok(_) => {}
        Err(_) => {
            return OpResult::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "credentials_revoke_failed",
                "Revoking credential failed",
                None,
            );
        }
    }

    if let Some(secret_id) = parse_credential_secret_ref(&credential.secret_ref)
        && db_cred::revoke_credential_secret_version_tx(&mut tx, secret_id, &ctx.org_id)
            .await
            .is_err()
    {
        return OpResult::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "credentials_revoke_failed",
            "Revoking credential failed",
            None,
        );
    }

    let created_by = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let audit_meta = serde_json::json!({ "kind": credential.kind });
    let audit_id = Uuid::new_v4().to_string();
    if db_cred::insert_audit_log_row_tx(
        &mut tx,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: created_by,
            action: "credential.revoked",
            target_type: Some("credential"),
            target_id: Some(&credential.id),
            metadata: &audit_meta,
        },
    )
    .await
    .is_err()
    {
        return OpResult::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "credentials_revoke_failed",
            "Revoking credential failed",
            None,
        );
    }

    if tx.commit().await.is_err() {
        return OpResult::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "credentials_revoke_failed",
            "Revoking credential failed",
            None,
        );
    }

    OpResult::ok(&serde_json::json!({ "ok": true }))
}

async fn set_credential_expiry_core(
    state: &AppState,
    ctx: &AuthContext,
    name: &str,
    body: Body,
) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let Some(map) = decode_json_object(body).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        );
    };

    if !map.contains_key("expiresAt") {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "credentials_expiry_required",
            "expiresAt is required — a future ISO date to set, or null to clear",
            None,
        );
    }
    let expires_at = match parse_future_expiry(map.get("expiresAt")) {
        Ok(dt) => dt,
        Err(()) => {
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "credentials_invalid_expiry",
                "expiresAt must be a valid future ISO date or null to clear",
                None,
            );
        }
    };

    let if_match = match map.get("ifMatch").and_then(Value::as_str) {
        Some(raw) if !raw.is_empty() => {
            match DateTime::parse_from_rfc3339(raw).map(|dt| dt.with_timezone(&Utc)) {
                Ok(dt) => Some(dt),
                Err(_) => {
                    return OpResult::error(
                        StatusCode::BAD_REQUEST,
                        "credentials_if_match_invalid",
                        "ifMatch must be a valid ISO updatedAt token",
                        None,
                    );
                }
            }
        }
        _ => None,
    };

    let pool = resolver.pool();
    match db_cred::get_credential_by_org_name(pool, &ctx.org_id, name).await {
        Ok(Some(_)) => {}
        Ok(None) => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "credentials_not_found",
                "credential not found",
                None,
            );
        }
        Err(_) => return OpResult::internal_error(),
    }

    let updated_at =
        match db_cred::set_credential_expiry(pool, &ctx.org_id, name, expires_at, if_match).await {
            Ok(Some(at)) => at,
            Ok(None) => {
                return OpResult::error(
                    StatusCode::CONFLICT,
                    "credential_expiry_conflict",
                    "Credential changed since load; reload before setting expiry",
                    None,
                );
            }
            Err(_) => {
                return OpResult::error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "credentials_expiry_failed",
                    "Setting credential expiry failed",
                    None,
                );
            }
        };

    let expires_iso = expires_at.map(format_rfc3339_nano);
    let mut audit = Map::new();
    audit.insert("hasExpiry".to_owned(), Value::Bool(expires_at.is_some()));
    if let Some(ref iso) = expires_iso {
        audit.insert("expiresAt".to_owned(), Value::String(iso.clone()));
    }
    let created_by = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let audit_id = Uuid::new_v4().to_string();
    let _ = db_cred::insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: created_by,
            action: "credential.expiry_set",
            target_type: Some("credential"),
            target_id: Some(name),
            metadata: &Value::Object(audit),
        },
    )
    .await;

    OpResult::ok(&serde_json::json!({
        "ok": true,
        "credentialName": name,
        "updatedAt": format_rfc3339_nano(updated_at),
        "expiresAt": expires_iso,
    }))
}

async fn create_secret_version_tx(
    conn: &mut PgConnection,
    master_keys: Option<&CredentialMasterKeyRing>,
    org_id: &str,
    credential_id: &str,
    secret_value: &str,
    created_by: &str,
) -> Result<String, SecretStoreError> {
    let ring = master_keys.ok_or(SecretStoreError::RootKeyMissing)?;
    let version = db_cred::next_credential_secret_version_tx(conn, org_id, credential_id)
        .await
        .map_err(|_| SecretStoreError::ResolutionUnavailable)?;
    let sealed = ring.seal(org_id, credential_id, version, secret_value)?;
    let id = Uuid::new_v4().to_string();
    db_cred::insert_credential_secret_version_tx(
        conn,
        NewSecretVersion {
            id: &id,
            org_id,
            credential_id,
            version,
            ciphertext: &sealed.ciphertext,
            data_nonce: &sealed.data_nonce,
            data_tag: &sealed.data_tag,
            wrapped_key: &sealed.wrapped_key,
            wrap_nonce: &sealed.wrap_nonce,
            wrap_tag: &sealed.wrap_tag,
            key_version: sealed.key_version,
            created_by: (!created_by.is_empty()).then_some(created_by),
        },
    )
    .await
    .map_err(|_| SecretStoreError::ResolutionUnavailable)?;
    Ok(credential_secret_ref(&id))
}

pub(crate) async fn resolve_credential_secret_ref_checked(
    pool: &PgPool,
    master_keys: Option<&CredentialMasterKeyRing>,
    org_id: &str,
    secret_ref: &str,
) -> Result<Option<String>, &'static str> {
    if let Some(id) = parse_credential_secret_ref(secret_ref) {
        let Some(ring) = master_keys else {
            return Err("key_unavailable");
        };
        let row = db_cred::get_credential_secret_version(pool, id, org_id)
            .await
            .map_err(|_| "db_error")?;
        let Some(row) = row else {
            return Ok(None);
        };
        let env = StoredEnvelope {
            org_id: &row.org_id,
            credential_id: &row.credential_id,
            version: row.version,
            key_version: row.key_version,
            ciphertext: &row.ciphertext,
            data_nonce: &row.data_nonce,
            data_tag: &row.data_tag,
            wrapped_key: &row.wrapped_key,
            wrap_nonce: &row.wrap_nonce,
            wrap_tag: &row.wrap_tag,
        };
        let value = ring.open(&env).map_err(|_| "decrypt_failed")?;
        return Ok((!value.is_empty()).then(|| value.to_string()));
    }
    if secret_ref.starts_with(janusly_core::secretstore::SECRET_REF_PREFIX) {
        return Ok(None);
    }
    if !env_ref_allowed(secret_ref) {
        return Ok(None);
    }
    Ok(std::env::var(secret_ref)
        .ok()
        .filter(|v| !v.trim().is_empty()))
}

pub(crate) async fn resolve_credential_secret_ref(
    pool: &PgPool,
    master_keys: Option<&CredentialMasterKeyRing>,
    org_id: &str,
    secret_ref: &str,
) -> Option<String> {
    if let Some(id) = parse_credential_secret_ref(secret_ref) {
        let ring = master_keys?;
        let row = db_cred::get_credential_secret_version(pool, id, org_id)
            .await
            .ok()??;
        let env = StoredEnvelope {
            org_id: &row.org_id,
            credential_id: &row.credential_id,
            version: row.version,
            key_version: row.key_version,
            ciphertext: &row.ciphertext,
            data_nonce: &row.data_nonce,
            data_tag: &row.data_tag,
            wrapped_key: &row.wrapped_key,
            wrap_nonce: &row.wrap_nonce,
            wrap_tag: &row.wrap_tag,
        };
        return ring
            .open(&env)
            .ok()
            .filter(|val| !val.is_empty())
            .map(|z| z.to_string());
    }
    if secret_ref.starts_with(janusly_core::secretstore::SECRET_REF_PREFIX) {
        return None;
    }
    if !env_ref_allowed(secret_ref) {
        return None;
    }
    std::env::var(secret_ref)
        .ok()
        .filter(|v| !v.trim().is_empty())
}

pub(crate) async fn has_credential_secret_ref(
    pool: &PgPool,
    master_keys: Option<&CredentialMasterKeyRing>,
    org_id: &str,
    secret_ref: &str,
) -> bool {
    resolve_credential_secret_ref(pool, master_keys, org_id, secret_ref)
        .await
        .is_some()
}

async fn resolve_credential_references(pool: &PgPool, org_id: &str, name: &str) -> Vec<String> {
    let Ok(rows) = db_cred::list_latest_workflow_version_dags(pool, org_id).await else {
        return Vec::new();
    };
    let mut affected = Vec::new();
    for row in rows {
        let Ok(parsed) = serde_json::from_str::<Value>(row.dag_json.0.get()) else {
            continue;
        };
        if let Some(nodes) = parsed.get("nodes").and_then(Value::as_array) {
            for node in nodes {
                if let Some(cfg) = node.get("config").and_then(Value::as_object)
                    && credential_name_from_config(cfg) == Some(name)
                {
                    affected.push(row.workflow_id);
                    break;
                }
            }
        }
    }
    affected
}

fn credential_name_from_config(cfg: &Map<String, Value>) -> Option<&str> {
    for key in ["credential", "webhookCredential"] {
        if let Some(v) = cfg
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            return Some(v);
        }
    }
    if let Some(v) = cfg
        .get("auth")
        .and_then(Value::as_object)
        .and_then(|a| a.get("credential"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return Some(v);
    }
    if let Some(v) = cfg
        .get("input")
        .and_then(Value::as_object)
        .and_then(|i| i.get("credential"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return Some(v);
    }
    None
}

async fn decode_json_object(body: Body) -> Option<Map<String, Value>> {
    let bytes = to_bytes(body, MAX_BODY_BYTES).await.ok()?;
    let val: Value = serde_json::from_slice(&bytes).ok()?;
    val.as_object().cloned()
}

fn parse_secret_input(
    body: &Map<String, Value>,
    value_field: &str,
    ref_field: &str,
) -> Result<SecretInput, &'static str> {
    let raw_value = body.get(value_field).and_then(Value::as_str);
    let raw_ref = body.get(ref_field).and_then(Value::as_str);
    match (raw_value, raw_ref) {
        (Some(_), Some(_)) | (None, None) => Err("required"),
        (Some(val), None) => {
            if val.is_empty() || val.len() > MAX_SECRET_BYTES {
                return Err("invalid");
            }
            Ok(SecretInput {
                managed: true,
                value: val.to_owned(),
            })
        }
        (None, Some(r)) => {
            if !is_valid_env_var_name(r) || r.len() > ENV_VAR_NAME_MAX {
                return Err("invalid");
            }
            if !env_ref_allowed(r) {
                return Err("reserved");
            }
            Ok(SecretInput {
                managed: false,
                value: r.to_owned(),
            })
        }
    }
}

fn is_valid_env_var_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn parse_future_expiry(val: Option<&Value>) -> Result<Option<DateTime<Utc>>, ()> {
    match val {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(raw)) => {
            let parsed = DateTime::parse_from_rfc3339(raw)
                .map_err(|_| ())?
                .with_timezone(&Utc);
            if parsed > Utc::now() {
                Ok(Some(parsed))
            } else {
                Err(())
            }
        }
        _ => Err(()),
    }
}

pub(crate) fn parse_mcp_env_refs(raw: &str) -> Result<Vec<String>, ()> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "null" {
        return Ok(Vec::new());
    }
    if trimmed.len() > MAX_ENV_REFS_JSON_BYTES {
        return Err(());
    }
    let val: Value = serde_json::from_str(trimmed).map_err(|_| ())?;
    let obj = val.as_object().ok_or(())?;
    if obj.len() > MAX_ENV_REFS {
        return Err(());
    }
    let mut names = Vec::with_capacity(obj.len());
    for (k, v) in obj {
        if !is_valid_env_var_name(k) {
            return Err(());
        }
        let fields = v.as_object().ok_or(())?;
        if fields.len() != 2 {
            return Err(());
        }
        if fields.get("kind").and_then(Value::as_str) != Some("env") {
            return Err(());
        }
        let name = fields
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .ok_or(())?;
        if !is_valid_env_var_name(name) {
            return Err(());
        }
        names.push(name.to_owned());
    }
    Ok(names)
}
