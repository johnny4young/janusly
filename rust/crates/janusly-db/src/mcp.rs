use chrono::{DateTime, Utc};
use sqlx::types::Json;
use sqlx::{PgPool, Postgres, Transaction};

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct McpConnectionRow {
    pub id: String,
    pub org_id: String,
    pub alias: String,
    pub transport: String,
    pub command: Option<String>,
    pub args: Option<Json<serde_json::Value>>,
    pub url: Option<String>,
    pub env_refs: Option<Json<serde_json::Value>>,
    pub enabled: bool,
    pub status: String,
    pub status_reason: Option<String>,
    pub expose_to_ai: bool,
    pub last_discovery_at: Option<DateTime<Utc>>,
    pub created_by: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct McpToolCountRow {
    pub connection_id: String,
    pub total: i32,
    pub enabled: i32,
    pub shown_to_ai: i32,
    pub write_side: i32,
    pub review_required: i32,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct McpToolDescriptorRow {
    pub id: String,
    pub connection_id: String,
    pub name: String,
    pub description: Option<String>,
    pub input_schema: Option<Json<Box<serde_json::value::RawValue>>>,
    pub definition_sha256: Option<String>,
    pub review_required: bool,
    pub write_side: bool,
    pub enabled: bool,
    pub rate_limit_per_min: Option<i32>,
    pub expose_to_ai: bool,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

pub async fn list_mcp_connections(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<McpConnectionRow>, sqlx::Error> {
    sqlx::query_as::<_, McpConnectionRow>(
        "SELECT id, org_id, alias, transport, command, args, url, env_refs, enabled, status, \
                status_reason, expose_to_ai, last_discovery_at, created_by, created_at, updated_at \
         FROM mcp_connections \
         WHERE org_id = $1 \
         ORDER BY alias ASC \
         LIMIT 200",
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

pub async fn count_mcp_tool_descriptors_by_connection(
    pool: &PgPool,
    connection_ids: &[String],
) -> Result<Vec<McpToolCountRow>, sqlx::Error> {
    if connection_ids.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_as::<_, McpToolCountRow>(
        "SELECT d.connection_id, \
                count(*)::int AS total, \
                count(*) FILTER (WHERE d.enabled)::int AS enabled, \
                count(*) FILTER (WHERE d.enabled AND d.expose_to_ai)::int AS shown_to_ai, \
                count(*) FILTER (WHERE d.enabled AND d.write_side)::int AS write_side, \
                count(*) FILTER (WHERE d.review_required)::int AS review_required \
         FROM mcp_tool_descriptors d \
         WHERE d.connection_id = ANY($1) \
         GROUP BY d.connection_id",
    )
    .bind(connection_ids)
    .fetch_all(pool)
    .await
}

pub async fn get_mcp_connection_by_alias(
    pool: &PgPool,
    org_id: &str,
    alias: &str,
) -> Result<Option<McpConnectionRow>, sqlx::Error> {
    sqlx::query_as::<_, McpConnectionRow>(
        "SELECT id, org_id, alias, transport, command, args, url, env_refs, enabled, status, \
                status_reason, expose_to_ai, last_discovery_at, created_by, created_at, updated_at \
         FROM mcp_connections \
         WHERE org_id = $1 AND alias = $2",
    )
    .bind(org_id)
    .bind(alias)
    .fetch_optional(pool)
    .await
}

pub async fn get_mcp_connection_by_alias_for_update_tx(
    tx: &mut Transaction<'_, Postgres>,
    org_id: &str,
    alias: &str,
) -> Result<Option<McpConnectionRow>, sqlx::Error> {
    sqlx::query_as::<_, McpConnectionRow>(
        "SELECT id, org_id, alias, transport, command, args, url, env_refs, enabled, status, \
                status_reason, expose_to_ai, last_discovery_at, created_by, created_at, updated_at \
         FROM mcp_connections \
         WHERE org_id = $1 AND alias = $2 \
         FOR UPDATE",
    )
    .bind(org_id)
    .bind(alias)
    .fetch_optional(&mut **tx)
    .await
}

pub async fn list_mcp_tool_descriptors_by_connection(
    pool: &PgPool,
    connection_id: &str,
) -> Result<Vec<McpToolDescriptorRow>, sqlx::Error> {
    sqlx::query_as::<_, McpToolDescriptorRow>(
        "SELECT id, connection_id, name, description, input_schema, definition_sha256, \
                review_required, write_side, enabled, rate_limit_per_min, expose_to_ai, \
                created_at, updated_at \
         FROM mcp_tool_descriptors \
         WHERE connection_id = $1 \
         ORDER BY name \
         LIMIT 200",
    )
    .bind(connection_id)
    .fetch_all(pool)
    .await
}

pub async fn get_mcp_tool_descriptor(
    pool: &PgPool,
    connection_id: &str,
    name: &str,
) -> Result<Option<McpToolDescriptorRow>, sqlx::Error> {
    sqlx::query_as::<_, McpToolDescriptorRow>(
        "SELECT id, connection_id, name, description, input_schema, definition_sha256, \
                review_required, write_side, enabled, rate_limit_per_min, expose_to_ai, \
                created_at, updated_at \
         FROM mcp_tool_descriptors \
         WHERE connection_id = $1 AND name = $2",
    )
    .bind(connection_id)
    .bind(name)
    .fetch_optional(pool)
    .await
}

pub async fn get_mcp_tool_descriptor_tx(
    tx: &mut Transaction<'_, Postgres>,
    connection_id: &str,
    name: &str,
) -> Result<Option<McpToolDescriptorRow>, sqlx::Error> {
    sqlx::query_as::<_, McpToolDescriptorRow>(
        "SELECT id, connection_id, name, description, input_schema, definition_sha256, \
                review_required, write_side, enabled, rate_limit_per_min, expose_to_ai, \
                created_at, updated_at \
         FROM mcp_tool_descriptors \
         WHERE connection_id = $1 AND name = $2",
    )
    .bind(connection_id)
    .bind(name)
    .fetch_optional(&mut **tx)
    .await
}

pub async fn set_mcp_connection_enabled(
    pool: &PgPool,
    org_id: &str,
    alias: &str,
    enabled: bool,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        "UPDATE mcp_connections SET enabled = $3, updated_at = now() \
         WHERE org_id = $1 AND alias = $2 \
         RETURNING id",
    )
    .bind(org_id)
    .bind(alias)
    .bind(enabled)
    .fetch_optional(pool)
    .await
}

pub async fn delete_mcp_tool_descriptors_for_connection_tx(
    tx: &mut Transaction<'_, Postgres>,
    connection_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM mcp_tool_descriptors WHERE connection_id = $1")
        .bind(connection_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub async fn delete_mcp_connection_tx(
    tx: &mut Transaction<'_, Postgres>,
    org_id: &str,
    alias: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        "DELETE FROM mcp_connections WHERE org_id = $1 AND alias = $2 RETURNING id",
    )
    .bind(org_id)
    .bind(alias)
    .fetch_optional(&mut **tx)
    .await
}

pub struct UpdateMcpToolFlagsParams<'a> {
    pub connection_id: &'a str,
    pub name: &'a str,
    pub enabled: bool,
    pub write_side: bool,
    pub rate_limit_per_min: Option<i32>,
    pub expose_to_ai: bool,
    pub definition_sha256: Option<&'a str>,
}

pub async fn update_mcp_tool_flags_tx(
    tx: &mut Transaction<'_, Postgres>,
    params: UpdateMcpToolFlagsParams<'_>,
) -> Result<Option<McpToolDescriptorRow>, sqlx::Error> {
    sqlx::query_as::<_, McpToolDescriptorRow>(
        "UPDATE mcp_tool_descriptors \
         SET enabled = $3, write_side = $4, rate_limit_per_min = $5, expose_to_ai = $6, \
             review_required = review_required AND NOT $3, updated_at = now() \
         WHERE connection_id = $1 AND name = $2 \
           AND definition_sha256 IS NOT DISTINCT FROM $7::text \
         RETURNING id, connection_id, name, description, input_schema, definition_sha256, \
                   review_required, write_side, enabled, rate_limit_per_min, expose_to_ai, \
                   created_at, updated_at",
    )
    .bind(params.connection_id)
    .bind(params.name)
    .bind(params.enabled)
    .bind(params.write_side)
    .bind(params.rate_limit_per_min)
    .bind(params.expose_to_ai)
    .bind(params.definition_sha256)
    .fetch_optional(&mut **tx)
    .await
}

pub struct NewMcpConnection<'a> {
    pub id: &'a str,
    pub org_id: &'a str,
    pub alias: &'a str,
    pub transport: &'a str,
    pub command: Option<&'a str>,
    pub args: &'a serde_json::Value,
    pub url: Option<&'a str>,
    pub env_refs: &'a serde_json::Value,
    pub created_by: Option<&'a str>,
}

pub async fn insert_mcp_connection(
    pool: &PgPool,
    p: NewMcpConnection<'_>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO mcp_connections \
         (id, org_id, alias, transport, command, args, url, env_refs, enabled, status, created_by) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, true, 'pending', $9)",
    )
    .bind(p.id)
    .bind(p.org_id)
    .bind(p.alias)
    .bind(p.transport)
    .bind(p.command)
    .bind(Json(p.args))
    .bind(p.url)
    .bind(Json(p.env_refs))
    .bind(p.created_by)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn list_mcp_tool_descriptors_by_names_for_update_tx(
    tx: &mut Transaction<'_, Postgres>,
    connection_id: &str,
    names: &[String],
) -> Result<Vec<McpToolDescriptorRow>, sqlx::Error> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_as::<_, McpToolDescriptorRow>(
        "SELECT id, connection_id, name, description, input_schema, definition_sha256, \
                review_required, write_side, enabled, rate_limit_per_min, expose_to_ai, \
                created_at, updated_at \
         FROM mcp_tool_descriptors \
         WHERE connection_id = $1 AND name = ANY($2::text[]) \
         ORDER BY name \
         FOR UPDATE",
    )
    .bind(connection_id)
    .bind(names)
    .fetch_all(&mut **tx)
    .await
}

pub struct UpsertMcpToolDescriptorParams<'a> {
    pub id: &'a str,
    pub connection_id: &'a str,
    pub name: &'a str,
    pub description: Option<&'a str>,
    pub input_schema: Option<&'a serde_json::Value>,
    pub definition_sha256: &'a str,
}

pub async fn upsert_mcp_tool_descriptor_tx(
    tx: &mut Transaction<'_, Postgres>,
    p: UpsertMcpToolDescriptorParams<'_>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "WITH locked_connection AS ( \
           SELECT mcp_connections.id FROM mcp_connections \
           WHERE mcp_connections.id = $2 FOR KEY SHARE \
         ) \
         INSERT INTO mcp_tool_descriptors \
           (id, connection_id, name, description, input_schema, definition_sha256, write_side, enabled, rate_limit_per_min) \
         SELECT $1, locked_connection.id, $3, $4, $5, $6, true, false, NULL \
         FROM locked_connection \
         ON CONFLICT (connection_id, name) DO UPDATE SET \
           description = EXCLUDED.description, \
           input_schema = EXCLUDED.input_schema, \
           definition_sha256 = EXCLUDED.definition_sha256, \
           review_required = mcp_tool_descriptors.review_required \
             OR (mcp_tool_descriptors.definition_sha256 IS DISTINCT FROM EXCLUDED.definition_sha256 \
               AND (mcp_tool_descriptors.enabled OR mcp_tool_descriptors.expose_to_ai OR NOT mcp_tool_descriptors.write_side)), \
           enabled = mcp_tool_descriptors.enabled \
             AND mcp_tool_descriptors.definition_sha256 IS NOT DISTINCT FROM EXCLUDED.definition_sha256, \
           write_side = mcp_tool_descriptors.write_side \
             OR mcp_tool_descriptors.definition_sha256 IS DISTINCT FROM EXCLUDED.definition_sha256, \
           expose_to_ai = mcp_tool_descriptors.expose_to_ai \
             AND mcp_tool_descriptors.definition_sha256 IS NOT DISTINCT FROM EXCLUDED.definition_sha256, \
           updated_at = now()",
    )
    .bind(p.id)
    .bind(p.connection_id)
    .bind(p.name)
    .bind(p.description)
    .bind(p.input_schema.map(Json))
    .bind(p.definition_sha256)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn set_mcp_connection_status(
    pool: &PgPool,
    org_id: &str,
    id: &str,
    status: &str,
    status_reason: Option<&str>,
    last_discovery_at: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE mcp_connections \
         SET status = $3, status_reason = $4, last_discovery_at = $5, updated_at = now() \
         WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(id)
    .bind(status)
    .bind(status_reason)
    .bind(last_discovery_at)
    .execute(pool)
    .await?;
    Ok(())
}
