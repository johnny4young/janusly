use std::collections::HashMap;

use axum::body::{to_bytes, Body};
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use janusly_core::hookwire::{
    env_ref_allowed, mcp_allowed_commands_set, parse_mcp_env_refs, validate_mcp_transport_url,
};
use janusly_core::rbac::Role;
use janusly_core::wire::{format_rfc3339_nano_go_local, raw_or_null};
use janusly_db::credentials::{insert_audit_log_row, insert_audit_log_row_tx, NewAuditLog};
use janusly_db::mcp::{
    self as db_mcp, McpToolDescriptorRow, NewMcpConnection, UpdateMcpToolFlagsParams,
};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::{json, Map, Value};
use uuid::Uuid;

use crate::auth::{AuthContext, RouteGate};
use crate::mcp_client::{allow_private_mcp_urls, load_mcp_org_string, run_discovery};
use crate::response::{write_unversioned, OpResult};
use crate::routes::authenticate_and_gate;
use crate::{AppState, RequestId};

const MAX_BODY_BYTES: usize = 1 << 20;

const MCP_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("mcp.connections.read"),
};

const MCP_WRITE_GATE: RouteGate = RouteGate {
    role: Some(Role::Admin),
    permission: Some("mcp.connections.write"),
};

pub async fn create_connection(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, MCP_WRITE_GATE).await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_unversioned(create_connection_core(&state, &ctx, body).await)
}

pub async fn rediscover_connection(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(alias): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, MCP_WRITE_GATE).await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_unversioned(rediscover_connection_core(&state, &ctx, &alias).await)
}

pub async fn list_connections(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, MCP_READ_GATE).await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_unversioned(list_connections_core(&state, &ctx).await)
}

pub async fn list_tools(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(alias): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, MCP_READ_GATE).await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_unversioned(list_tools_core(&state, &ctx, &alias).await)
}

pub async fn set_connection_enabled(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(alias): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, MCP_WRITE_GATE).await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_unversioned(set_connection_enabled_core(&state, &ctx, &alias, body).await)
}

pub async fn delete_connection(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(alias): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, MCP_WRITE_GATE).await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_unversioned(delete_connection_core(&state, &ctx, &alias).await)
}

pub async fn set_tool_flags(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path((alias, tool_name)): Path<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, MCP_WRITE_GATE).await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_unversioned(set_tool_flags_core(&state, &ctx, &alias, &tool_name, body).await)
}

async fn list_connections_core(state: &AppState, ctx: &AuthContext) -> OpResult {
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    let rows = match db_mcp::list_mcp_connections(pool, &ctx.org_id).await {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    };
    let ids: Vec<String> = rows.iter().map(|r| r.id.clone()).collect();
    let counts: HashMap<String, db_mcp::McpToolCountRow> =
        match db_mcp::count_mcp_tool_descriptors_by_connection(pool, &ids).await {
            Ok(c) => c.into_iter().map(|r| (r.connection_id.clone(), r)).collect(),
            Err(_) => return OpResult::internal_error(),
        };

    let connections: Vec<Value> = rows
        .iter()
        .map(|row| {
            let c = counts.get(&row.id);
            let total = c.map_or(0, |r| r.total);
            let enabled_count = c.map_or(0, |r| r.enabled);
            let shown_to_ai = if row.enabled && row.expose_to_ai {
                c.map_or(0, |r| r.shown_to_ai)
            } else {
                0
            };
            let write_side = c.map_or(0, |r| r.write_side);
            let review_required = c.map_or(0, |r| r.review_required);
            let last_discovery = row
                .last_discovery_at
                .map(|t| Value::String(format_rfc3339_nano_go_local(t)))
                .unwrap_or(Value::Null);
            let created_at = row
                .created_at
                .map(|t| Value::String(format_rfc3339_nano_go_local(t)))
                .unwrap_or(Value::Null);
            serde_json::json!({
                "alias": row.alias,
                "createdAt": created_at,
                "enabled": row.enabled,
                "enabledToolCount": enabled_count,
                "exposeToAi": row.expose_to_ai,
                "id": row.id,
                "lastDiscoveryAt": last_discovery,
                "reviewRequiredCount": review_required,
                "shownToAiCount": shown_to_ai,
                "status": row.status,
                "statusReason": row.status_reason,
                "toolCount": total,
                "transport": row.transport,
                "writeSideCount": write_side,
            })
        })
        .collect();

    OpResult::ok(&serde_json::json!({ "connections": connections }))
}

#[derive(Serialize)]
struct McpToolsListPayload {
    connection: Value,
    tools: Vec<McpToolView>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct McpToolView {
    connection_id: String,
    definition_sha256: Option<String>,
    description: Option<String>,
    enabled: bool,
    expose_to_ai: bool,
    id: String,
    input_schema: Box<RawValue>,
    name: String,
    rate_limit_per_min: Option<i32>,
    review_required: bool,
    write_side: bool,
}

async fn list_tools_core(state: &AppState, ctx: &AuthContext, alias: &str) -> OpResult {
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    let Some(conn) = (match db_mcp::get_mcp_connection_by_alias(pool, &ctx.org_id, alias).await {
        Ok(c) => c,
        Err(_) => return OpResult::internal_error(),
    }) else {
        return connection_not_found();
    };
    let rows = match db_mcp::list_mcp_tool_descriptors_by_connection(pool, &conn.id).await {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    };

    let tools: Vec<McpToolView> = rows
        .into_iter()
        .map(|row| McpToolView {
            connection_id: row.connection_id,
            definition_sha256: row.definition_sha256,
            description: row.description,
            enabled: row.enabled,
            expose_to_ai: row.expose_to_ai,
            id: row.id,
            input_schema: raw_or_null(row.input_schema.map(|j| j.0)),
            name: row.name,
            rate_limit_per_min: row.rate_limit_per_min,
            review_required: row.review_required,
            write_side: row.write_side,
        })
        .collect();

    OpResult::ok(&McpToolsListPayload {
        connection: serde_json::json!({
            "alias": conn.alias,
            "enabled": conn.enabled,
            "id": conn.id,
            "status": conn.status,
            "transport": conn.transport,
        }),
        tools,
    })
}

async fn set_connection_enabled_core(
    state: &AppState,
    ctx: &AuthContext,
    alias: &str,
    body: Body,
) -> OpResult {
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "mcp_body_invalid",
            "enabled must be a boolean",
            None,
        );
    };
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct EnabledBody {
        enabled: Option<bool>,
    }
    let enabled = match serde_json::from_slice::<EnabledBody>(&bytes) {
        Ok(EnabledBody { enabled: Some(val) }) => val,
        _ => {
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "mcp_body_invalid",
                "enabled must be a boolean",
                None,
            );
        }
    };

    let Some(id) = (match db_mcp::set_mcp_connection_enabled(pool, &ctx.org_id, alias, enabled).await
    {
        Ok(id) => id,
        Err(_) => return OpResult::internal_error(),
    }) else {
        return connection_not_found();
    };

    let audit_id = Uuid::new_v4().to_string();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let meta = serde_json::json!({
        "alias": alias,
        "enabled": enabled,
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "mcp.connection.updated",
            target_type: Some("mcp_connection"),
            target_id: Some(&id),
            metadata: &meta,
        },
    )
    .await;

    OpResult::ok(&serde_json::json!({
        "alias": alias,
        "enabled": enabled,
    }))
}

async fn delete_connection_core(state: &AppState, ctx: &AuthContext, alias: &str) -> OpResult {
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    let Ok(mut tx) = pool.begin().await else {
        return OpResult::internal_error();
    };
    let Some(conn) =
        (match db_mcp::get_mcp_connection_by_alias_for_update_tx(&mut tx, &ctx.org_id, alias).await
        {
            Ok(c) => c,
            Err(_) => return OpResult::internal_error(),
        })
    else {
        return connection_not_found();
    };

    if db_mcp::delete_mcp_tool_descriptors_for_connection_tx(&mut tx, &conn.id)
        .await
        .is_err()
    {
        return OpResult::internal_error();
    }
    let Some(id) = (match db_mcp::delete_mcp_connection_tx(&mut tx, &ctx.org_id, alias).await {
        Ok(id) => id,
        Err(_) => return OpResult::internal_error(),
    }) else {
        return connection_not_found();
    };

    let audit_id = Uuid::new_v4().to_string();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let meta = serde_json::json!({ "alias": alias });
    if insert_audit_log_row_tx(
        &mut tx,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "mcp.connection.deleted",
            target_type: Some("mcp_connection"),
            target_id: Some(&id),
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
        "alias": alias,
        "deleted": true,
    }))
}

async fn set_tool_flags_core(
    state: &AppState,
    ctx: &AuthContext,
    alias: &str,
    tool_name: &str,
    body: Body,
) -> OpResult {
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "mcp_body_invalid",
            "invalid JSON body",
            None,
        );
    };
    let Ok(map) = serde_json::from_slice::<Map<String, Value>>(&bytes) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "mcp_body_invalid",
            "invalid JSON body",
            None,
        );
    };

    let seen = match map.get("definitionSha256") {
        None => None,
        Some(Value::String(s)) => Some(s.as_str()),
        Some(_) => {
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "mcp_field_invalid",
                "definitionSha256 must be a string",
                None,
            );
        }
    };

    let enabled = match read_optional_bool(&map, "enabled") {
        Ok(v) => v,
        Err(err) => return err,
    };
    let write_side = match read_optional_bool(&map, "writeSide") {
        Ok(v) => v,
        Err(err) => return err,
    };
    let expose_to_ai = match read_optional_bool(&map, "exposeToAi") {
        Ok(v) => v,
        Err(err) => return err,
    };
    let rate_limit = match read_optional_rate_limit(&map) {
        Ok(v) => v,
        Err(err) => return err,
    };

    if enabled.is_none() && write_side.is_none() && expose_to_ai.is_none() && rate_limit.is_none() {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "mcp_no_updatable_fields",
            "no updatable fields provided",
            None,
        );
    }

    // Snapshot definition digest before locking so concurrent rediscovery conflicts cleanly.
    let Some(pre_conn) =
        (match db_mcp::get_mcp_connection_by_alias(pool, &ctx.org_id, alias).await {
            Ok(c) => c,
            Err(_) => return OpResult::internal_error(),
        })
    else {
        return connection_not_found();
    };
    let Some(started) = (match db_mcp::get_mcp_tool_descriptor(pool, &pre_conn.id, tool_name).await
    {
        Ok(t) => t,
        Err(_) => return OpResult::internal_error(),
    }) else {
        return tool_not_found();
    };

    let Ok(mut tx) = pool.begin().await else {
        return OpResult::internal_error();
    };
    let Some(conn) =
        (match db_mcp::get_mcp_connection_by_alias_for_update_tx(&mut tx, &ctx.org_id, alias).await
        {
            Ok(c) => c,
            Err(_) => return OpResult::internal_error(),
        })
    else {
        return connection_not_found();
    };
    let Some(before) =
        (match db_mcp::get_mcp_tool_descriptor_tx(&mut tx, &conn.id, tool_name).await {
            Ok(t) => t,
            Err(_) => return OpResult::internal_error(),
        })
    else {
        return tool_not_found();
    };

    if let Some(expected) = seen
        && expected != before.definition_sha256.as_deref().unwrap_or("")
    {
        return definition_changed();
    }

    let next_enabled = enabled.unwrap_or(before.enabled);
    let next_write_side = write_side.unwrap_or(before.write_side);
    let next_expose = expose_to_ai.unwrap_or(before.expose_to_ai);
    let next_rate_limit = rate_limit.unwrap_or(before.rate_limit_per_min);

    let Some(after) = (match db_mcp::update_mcp_tool_flags_tx(
        &mut tx,
        UpdateMcpToolFlagsParams {
            connection_id: &conn.id,
            name: tool_name,
            enabled: next_enabled,
            write_side: next_write_side,
            rate_limit_per_min: next_rate_limit,
            expose_to_ai: next_expose,
            definition_sha256: started.definition_sha256.as_deref(),
        },
    )
    .await
    {
        Ok(row) => row,
        Err(_) => return OpResult::internal_error(),
    }) else {
        return definition_changed();
    };

    if write_flag_change_audits(
        &mut tx,
        ctx,
        alias,
        tool_name,
        &before,
        &after,
        enabled.is_some(),
        write_side.is_some(),
        expose_to_ai.is_some(),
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
        "tool": {
            "definitionSha256": after.definition_sha256,
            "enabled": after.enabled,
            "exposeToAi": after.expose_to_ai,
            "name": after.name,
            "rateLimitPerMin": after.rate_limit_per_min,
            "reviewRequired": after.review_required,
            "writeSide": after.write_side,
        }
    }))
}

#[allow(clippy::too_many_arguments)]
async fn write_flag_change_audits(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ctx: &AuthContext,
    alias: &str,
    tool_name: &str,
    before: &McpToolDescriptorRow,
    after: &McpToolDescriptorRow,
    has_enabled: bool,
    has_write_side: bool,
    has_expose: bool,
) -> Result<(), sqlx::Error> {
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    if has_enabled && before.enabled != after.enabled {
        let action = if after.enabled {
            "mcp.tool.enabled"
        } else {
            "mcp.tool.disabled"
        };
        let id = Uuid::new_v4().to_string();
        let meta = serde_json::json!({
            "alias": alias,
            "toolName": tool_name,
            "writeSide": after.write_side,
        });
        insert_audit_log_row_tx(
            tx,
            NewAuditLog {
                id: &id,
                org_id: &ctx.org_id,
                user_id: actor_id,
                action,
                target_type: Some("mcp_tool"),
                target_id: Some(&before.id),
                metadata: &meta,
            },
        )
        .await?;
    }
    if has_write_side && before.write_side != after.write_side {
        let id = Uuid::new_v4().to_string();
        let meta = serde_json::json!({
            "after": after.write_side,
            "alias": alias,
            "before": before.write_side,
            "toolName": tool_name,
        });
        insert_audit_log_row_tx(
            tx,
            NewAuditLog {
                id: &id,
                org_id: &ctx.org_id,
                user_id: actor_id,
                action: "mcp.tool.write_side_set",
                target_type: Some("mcp_tool"),
                target_id: Some(&before.id),
                metadata: &meta,
            },
        )
        .await?;
    }
    if before.rate_limit_per_min != after.rate_limit_per_min {
        let id = Uuid::new_v4().to_string();
        let meta = serde_json::json!({
            "after": after.rate_limit_per_min,
            "alias": alias,
            "before": before.rate_limit_per_min,
            "toolName": tool_name,
        });
        insert_audit_log_row_tx(
            tx,
            NewAuditLog {
                id: &id,
                org_id: &ctx.org_id,
                user_id: actor_id,
                action: "mcp.tool.rate_limit_set",
                target_type: Some("mcp_tool"),
                target_id: Some(&before.id),
                metadata: &meta,
            },
        )
        .await?;
    }
    if has_expose && before.expose_to_ai != after.expose_to_ai {
        let id = Uuid::new_v4().to_string();
        let meta = serde_json::json!({
            "alias": alias,
            "exposeToAi": after.expose_to_ai,
            "toolName": tool_name,
        });
        insert_audit_log_row_tx(
            tx,
            NewAuditLog {
                id: &id,
                org_id: &ctx.org_id,
                user_id: actor_id,
                action: "mcp.tool.expose_to_ai_set",
                target_type: Some("mcp_tool"),
                target_id: Some(&before.id),
                metadata: &meta,
            },
        )
        .await?;
    }
    Ok(())
}

fn read_optional_bool(map: &Map<String, Value>, key: &str) -> Result<Option<bool>, OpResult> {
    match map.get(key) {
        None => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(OpResult::error(
            StatusCode::BAD_REQUEST,
            "mcp_field_invalid",
            format!("{key} must be a boolean"),
            None,
        )),
    }
}

fn read_optional_rate_limit(map: &Map<String, Value>) -> Result<Option<Option<i32>>, OpResult> {
    match map.get("rateLimitPerMin") {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(Value::Number(n)) => {
            if let Some(f) = n.as_f64()
                && f.is_finite()
                && f.fract() == 0.0
                && (1.0..=10_000.0).contains(&f)
            {
                return Ok(Some(Some(f as i32)));
            }
            Err(OpResult::error(
                StatusCode::BAD_REQUEST,
                "mcp_rate_limit_invalid",
                "rateLimitPerMin must be null or an integer in [1, 10000]",
                None,
            ))
        }
        Some(_) => Err(OpResult::error(
            StatusCode::BAD_REQUEST,
            "mcp_rate_limit_invalid",
            "rateLimitPerMin must be null or an integer in [1, 10000]",
            None,
        )),
    }
}

fn connection_not_found() -> OpResult {
    OpResult::error(
        StatusCode::NOT_FOUND,
        "mcp_connection_not_found",
        "connection not found",
        None,
    )
}

fn tool_not_found() -> OpResult {
    OpResult::error(
        StatusCode::NOT_FOUND,
        "mcp_tool_not_found",
        "tool not found",
        None,
    )
}

fn definition_changed() -> OpResult {
    OpResult::error(
        StatusCode::CONFLICT,
        "mcp_tool_definition_changed",
        "the tool's definition changed; read it again before changing its flags",
        None,
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateMcpConnectionBody {
    #[serde(default)]
    alias: String,
    #[serde(default)]
    transport: String,
    #[serde(default)]
    command: String,
    #[serde(default)]
    args: Option<Vec<String>>,
    #[serde(default)]
    url: String,
    #[serde(default)]
    env_refs: Option<Value>,
}

async fn create_connection_core(state: &AppState, ctx: &AuthContext, body: Body) -> OpResult {
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "mcp_alias_invalid",
            "alias is required (1..120 chars)",
            None,
        );
    };
    let parsed = match serde_json::from_slice::<CreateMcpConnectionBody>(&bytes) {
        Ok(b) if !b.alias.is_empty() && b.alias.len() <= 120 => b,
        _ => {
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "mcp_alias_invalid",
                "alias is required (1..120 chars)",
                None,
            );
        }
    };
    if !matches!(parsed.transport.as_str(), "stdio" | "sse" | "http") {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "mcp_transport_invalid",
            "transport must be one of stdio, sse, http",
            None,
        );
    }

    if parsed.transport == "stdio" {
        if parsed.command.is_empty() {
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "mcp_command_required",
                "stdio transport requires command",
                None,
            );
        }
        let allowlist =
            load_mcp_org_string(pool, &ctx.org_id, "mcp.clientCommandAllowlist").await;
        let allowed = mcp_allowed_commands_set(&allowlist);
        if !allowed.get(&parsed.command).copied().unwrap_or(false) {
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "mcp_command_not_allowlisted",
                "command is not in the stdio allowlist",
                None,
            );
        }
    } else if let Err(msg) = validate_mcp_transport_url(&parsed.url, allow_private_mcp_urls()) {
        return OpResult::error(StatusCode::BAD_REQUEST, "mcp_url_invalid", msg, None);
    }

    if db_mcp::get_mcp_connection_by_alias(pool, &ctx.org_id, &parsed.alias)
        .await
        .ok()
        .flatten()
        .is_some()
    {
        return OpResult::error(
            StatusCode::CONFLICT,
            "mcp_alias_duplicate",
            "a connection with this alias already exists",
            None,
        );
    }

    let args_val = Value::Array(
        parsed
            .args
            .unwrap_or_default()
            .into_iter()
            .map(Value::String)
            .collect(),
    );

    let refs_val = match parsed.env_refs {
        None | Some(Value::Null) => json!({}),
        Some(raw_val) => {
            let Ok(raw_bytes) = serde_json::to_vec(&raw_val) else {
                return OpResult::error(
                    StatusCode::BAD_REQUEST,
                    "mcp_env_refs_invalid",
                    "envRefs must use the supported closed reference shape",
                    None,
                );
            };
            let Ok(refs) = parse_mcp_env_refs(&raw_bytes) else {
                return OpResult::error(
                    StatusCode::BAD_REQUEST,
                    "mcp_env_refs_invalid",
                    "envRefs must use the supported closed reference shape",
                    None,
                );
            };
            for env_ref in refs.values() {
                if !env_ref_allowed(&env_ref.name) {
                    return OpResult::error(
                        StatusCode::BAD_REQUEST,
                        "mcp_env_ref_reserved",
                        "one or more env refs name a reserved platform variable",
                        None,
                    );
                }
            }
            match serde_json::to_value(&refs) {
                Ok(v) => v,
                Err(_) => return OpResult::internal_error(),
            }
        }
    };

    let id = Uuid::new_v4().to_string();
    let actor = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    if db_mcp::insert_mcp_connection(
        pool,
        NewMcpConnection {
            id: &id,
            org_id: &ctx.org_id,
            alias: &parsed.alias,
            transport: &parsed.transport,
            command: (!parsed.command.is_empty()).then_some(parsed.command.as_str()),
            args: &args_val,
            url: (!parsed.url.is_empty()).then_some(parsed.url.as_str()),
            env_refs: &refs_val,
            created_by: actor,
        },
    )
    .await
    .is_err()
    {
        return OpResult::internal_error();
    }

    let discovery = run_discovery(pool, &ctx.org_id, &parsed.alias).await;
    let audit_id = Uuid::new_v4().to_string();
    let audit_meta = json!({
        "alias": parsed.alias,
        "transport": parsed.transport,
        "discoveryOk": discovery.ok,
        "tools": discovery.tools,
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor,
            action: "mcp.connection.created",
            target_type: Some("mcp_connection"),
            target_id: Some(&id),
            metadata: &audit_meta,
        },
    )
    .await;

    let Some(connection) = db_mcp::get_mcp_connection_by_alias(pool, &ctx.org_id, &parsed.alias)
        .await
        .ok()
        .flatten()
    else {
        return OpResult::internal_error();
    };

    OpResult::ok_status(
        StatusCode::CREATED,
        &json!({
            "connection": {
                "id": connection.id,
                "alias": connection.alias,
                "transport": connection.transport,
                "status": connection.status,
                "statusReason": connection.status_reason,
                "discovery": {
                    "ok": discovery.ok,
                    "tools": discovery.tools,
                    "error": discovery.error,
                },
            }
        }),
    )
}

async fn rediscover_connection_core(
    state: &AppState,
    ctx: &AuthContext,
    alias: &str,
) -> OpResult {
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    if db_mcp::get_mcp_connection_by_alias(pool, &ctx.org_id, alias)
        .await
        .ok()
        .flatten()
        .is_none()
    {
        return connection_not_found();
    }

    let discovery = run_discovery(pool, &ctx.org_id, alias).await;
    let audit_id = Uuid::new_v4().to_string();
    let actor = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let audit_meta = json!({
        "alias": alias,
        "discoveryOk": discovery.ok,
        "tools": discovery.tools,
        "reviewRequired": discovery.review_required,
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor,
            action: "mcp.connection.rediscovered",
            target_type: Some("mcp_connection"),
            target_id: Some(alias),
            metadata: &audit_meta,
        },
    )
    .await;

    OpResult::ok(&json!({
        "discovery": {
            "ok": discovery.ok,
            "tools": discovery.tools,
            "error": discovery.error,
            "reviewRequired": discovery.review_required,
        }
    }))
}
