use std::collections::HashMap;

use axum::body::{to_bytes, Body};
use axum::extract::{Extension, State};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use chrono::Utc;
use janusly_core::orgconfig::{
    get_definition, is_builtin_tool, json_number, normalize, objectstore_configured,
    parse_tool_approval_policy, resolve_all, resolve_one, validate_model_for_save, Definition,
    RETENTION_ARCHIVE_RUN_EVENTS_KEY, TOOL_APPROVAL_POLICY_KEY,
};
use janusly_core::rbac::Role;
use janusly_core::wire::{format_millis_utc, format_rfc3339_nano_go};
use janusly_db::credentials::{insert_audit_log_row, NewAuditLog};
use janusly_db::wave3_extra as db_extra;
use janusly_db::workflow_meta::{self as db_meta, UpsertOrgConfig};
use serde::Deserialize;
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::auth::{AuthContext, RouteGate};
use crate::response::{write_unversioned, OpResult};
use crate::routes::authenticate_and_gate;
use crate::{AppState, RequestId};

const MAX_BODY_BYTES: usize = 1024 * 1024;

const ORG_CONFIG_READ_GATE: RouteGate = RouteGate {
    role: None,
    permission: None,
};
const ORG_CONFIG_WRITE_GATE: RouteGate = RouteGate {
    role: Some(Role::Admin),
    permission: Some("org.config.write"),
};

pub async fn list_org_config(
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
        ORG_CONFIG_READ_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    let rows = match db_meta::list_org_config_rows(resolver.pool(), &ctx.org_id).await {
        Ok(r) => r,
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };

    let mut tenant_rows: HashMap<String, Value> = HashMap::with_capacity(rows.len());
    let mut updated_at_map: HashMap<String, Value> = HashMap::with_capacity(rows.len());
    for row in rows {
        tenant_rows.insert(row.key.clone(), row.value_json.0);
        let ts = row
            .updated_at
            .map(|t| Value::String(format_millis_utc(t)))
            .unwrap_or(Value::Null);
        updated_at_map.insert(row.key, ts);
    }

    let lookup_env = |k: &str| std::env::var(k).ok();
    let resolved = resolve_all(&tenant_rows, &lookup_env);
    let entries: Vec<Value> = resolved
        .into_iter()
        .map(|entry| {
            let updated_at = if entry.source == "tenant" {
                updated_at_map
                    .get(entry.def.key)
                    .cloned()
                    .unwrap_or(Value::Null)
            } else {
                Value::Null
            };
            org_config_entry_view(
                entry.def,
                &ctx.org_id,
                entry.value,
                entry.source,
                updated_at,
            )
        })
        .collect();

    write_unversioned(OpResult::ok(&serde_json::json!({ "config": entries })))
}

pub async fn update_org_config(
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
        ORG_CONFIG_WRITE_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(update_org_config_core(&state, &ctx, body).await)
}

async fn update_org_config_core(state: &AppState, ctx: &AuthContext, body: Body) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "org_key_required",
            "key is required",
            None,
        );
    };
    let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(&bytes) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "org_key_required",
            "key is required",
            None,
        );
    };

    let key = map.get("key").and_then(Value::as_str).unwrap_or("");
    if key.is_empty() {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "org_key_required",
            "key is required",
            None,
        );
    }
    let Some(raw_value) = map.get("value") else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "org_value_required",
            "value is required",
            None,
        );
    };

    let Some(def) = get_definition(key) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "org_config_invalid",
            format!("Unknown org config key: {key}"),
            None,
        );
    };

    let normalized = match normalize(def, raw_value) {
        Ok(v) => v,
        Err(msg) => {
            return OpResult::error(StatusCode::BAD_REQUEST, "org_config_invalid", msg, None);
        }
    };

    if def.key == TOOL_APPROVAL_POLICY_KEY {
        return OpResult::error(
            StatusCode::CONFLICT,
            "tool_approval_policy_path",
            "Change tools.approvalRequired one tool at a time with POST /org/tool-approval-policy",
            None,
        );
    }

    let lookup_env = |k: &str| std::env::var(k).ok();
    if def.key == RETENTION_ARCHIVE_RUN_EVENTS_KEY
        && normalized.as_bool() == Some(true)
        && !objectstore_configured(&lookup_env)
    {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "org_config_invalid",
            "retention.archiveRunEvents requires a configured object store (set JANUSLY_OBJECT_STORE_PROVIDER=local|s3 and its settings)",
            None,
        );
    }

    if def.key == "ai.anthropic.model"
        && let Some(model) = normalized.as_str()
        && let Err(msg) = validate_model_for_save(model, &lookup_env)
    {
        return OpResult::error(StatusCode::BAD_REQUEST, "org_config_invalid", msg, None);
    }

    let pool = resolver.pool();
    let mut previous_memory: Option<(bool, &'static str)> = None;
    if def.key == "memory.enabled"
        && let Ok(rows) = db_meta::list_org_config_rows(pool, &ctx.org_id).await
    {
        let tenant_rows: HashMap<String, Value> =
            rows.into_iter().map(|r| (r.key, r.value_json.0)).collect();
        let (prev_val, prev_src) = resolve_one(def, &tenant_rows, &lookup_env);
        if let Some(prev_bool) = prev_val.as_bool() {
            previous_memory = Some((prev_bool, prev_src));
        }
    }

    let row_id = Uuid::new_v4().to_string();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    if db_meta::upsert_org_config_value(
        pool,
        UpsertOrgConfig {
            id: &row_id,
            org_id: &ctx.org_id,
            key: def.key,
            value_json: &normalized,
            category: def.category,
            description: def.description,
            value_type: def.value_type.as_str(),
            updated_by: actor_id,
        },
    )
    .await
    .is_err()
    {
        return OpResult::internal_error();
    }

    let audit_meta = if def.key == "ai.operatorGuidance" {
        let len = normalized.as_str().map(str::len).unwrap_or(0);
        serde_json::json!({ "key": def.key, "bytes": len })
    } else {
        serde_json::json!({ "key": def.key, "value": normalized })
    };
    let audit_id = Uuid::new_v4().to_string();
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "org.config.updated",
            target_type: Some("org_config"),
            target_id: Some(def.key),
            metadata: &audit_meta,
        },
    )
    .await;

    if def.key == "memory.enabled"
        && let (Some((prev_enabled, prev_source)), Some(enabled)) =
            (previous_memory, normalized.as_bool())
        && enabled != prev_enabled
    {
        let mut transition = Map::new();
        transition.insert("previousValue".to_owned(), Value::Bool(prev_enabled));
        transition.insert("newValue".to_owned(), Value::Bool(enabled));
        let action = if enabled {
            transition.insert(
                "pendingPurgeCancelled".to_owned(),
                Value::Bool(prev_source == "tenant"),
            );
            "memory.consent.granted"
        } else {
            "memory.consent.revoked"
        };
        let consent_audit_id = Uuid::new_v4().to_string();
        let _ = insert_audit_log_row(
            pool,
            NewAuditLog {
                id: &consent_audit_id,
                org_id: &ctx.org_id,
                user_id: actor_id,
                action,
                target_type: Some("org_config"),
                target_id: Some(def.key),
                metadata: &Value::Object(transition),
            },
        )
        .await;
    }

    OpResult::ok(&org_config_entry_view(
        def,
        &ctx.org_id,
        normalized,
        "tenant",
        Value::String(format_rfc3339_nano_go(Utc::now())),
    ))
}

fn org_config_entry_view(
    def: &Definition,
    org_id: &str,
    value: Value,
    source: &str,
    updated_at: Value,
) -> Value {
    let mut map = Map::new();
    map.insert("key".to_owned(), Value::String(def.key.to_owned()));
    map.insert(
        "category".to_owned(),
        Value::String(def.category.to_owned()),
    );
    map.insert(
        "description".to_owned(),
        Value::String(def.description.to_owned()),
    );
    map.insert(
        "valueType".to_owned(),
        Value::String(def.value_type.as_str().to_owned()),
    );
    map.insert("defaultValue".to_owned(), def.default.to_json());
    map.insert("orgId".to_owned(), Value::String(org_id.to_owned()));
    map.insert("value".to_owned(), value);
    map.insert("source".to_owned(), Value::String(source.to_owned()));
    map.insert("updatedAt".to_owned(), updated_at);
    if !def.env_keys.is_empty() {
        map.insert("envKeys".to_owned(), serde_json::json!(def.env_keys));
    }
    if !def.allowed_values.is_empty() {
        map.insert(
            "allowedValues".to_owned(),
            serde_json::json!(def.allowed_values),
        );
    }
    if let Some(min) = def.min {
        map.insert("min".to_owned(), json_number(min));
    }
    if let Some(max) = def.max {
        map.insert("max".to_owned(), json_number(max));
    }
    if def.allow_empty {
        map.insert("allowEmpty".to_owned(), Value::Bool(true));
    }
    if def.fractional {
        map.insert("fractional".to_owned(), Value::Bool(true));
    }
    Value::Object(map)
}

pub async fn set_tool_approval_policy(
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
        ORG_CONFIG_WRITE_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(set_tool_approval_policy_core(&state, &ctx, body).await)
}

async fn set_tool_approval_policy_core(
    state: &AppState,
    ctx: &AuthContext,
    body: Body,
) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    #[derive(Deserialize)]
    struct PolicyBody {
        #[serde(default)]
        tool: Option<String>,
        required: Option<bool>,
    }
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        );
    };
    let Ok(PolicyBody {
        tool: raw_tool,
        required: Some(required),
    }) = serde_json::from_slice::<PolicyBody>(&bytes)
    else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        );
    };
    let tool = raw_tool.unwrap_or_default();
    let enforceable = !tool.is_empty()
        && parse_tool_approval_policy(&tool)
            .ok()
            .is_some_and(|set| !set.is_empty() && set.iter().all(|name| is_builtin_tool(name)));
    if !enforceable {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "tool_approval_unenforceable",
            format!(
                "Approval cannot be enforced for {tool:?} yet; only built-in tools and http requests can require it"
            ),
            None,
        );
    }
    let Some(def) = get_definition(TOOL_APPROVAL_POLICY_KEY) else {
        return OpResult::internal_error();
    };

    let pool = resolver.pool();
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return OpResult::internal_error(),
    };
    let lock_key = format!("org-config:{}:{}", ctx.org_id, def.key);
    if db_extra::acquire_advisory_lock_tx(&mut tx, &lock_key)
        .await
        .is_err()
    {
        return OpResult::internal_error();
    }
    let current = match db_extra::get_org_config_value_tx(&mut tx, &ctx.org_id, def.key).await {
        Ok(Some(v)) => v.0.as_str().unwrap_or("").to_owned(),
        Ok(None) => String::new(),
        Err(_) => return OpResult::internal_error(),
    };
    let mut names = parse_tool_approval_policy(&current).unwrap_or_default();
    if required {
        names.insert(tool.clone());
    } else {
        names.remove(&tool);
    }
    let mut listed: Vec<String> = names.into_iter().collect();
    listed.sort();
    let value = listed.join(", ");
    let normalized = match normalize(def, &Value::String(value.clone())) {
        Ok(v) => v,
        Err(msg) => {
            return OpResult::error(StatusCode::BAD_REQUEST, "org_config_invalid", msg, None);
        }
    };

    let row_id = Uuid::new_v4().to_string();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    if db_extra::upsert_org_config_value_tx(
        &mut tx,
        UpsertOrgConfig {
            id: &row_id,
            org_id: &ctx.org_id,
            key: def.key,
            value_json: &normalized,
            category: def.category,
            description: def.description,
            value_type: def.value_type.as_str(),
            updated_by: actor_id,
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

    let audit_id = Uuid::new_v4().to_string();
    let meta = serde_json::json!({
        "key": def.key,
        "value": value,
        "tool": tool,
        "required": required,
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "org.config.updated",
            target_type: Some("org_config"),
            target_id: Some(def.key),
            metadata: &meta,
        },
    )
    .await;

    OpResult::ok(&serde_json::json!({ "tools": listed }))
}
