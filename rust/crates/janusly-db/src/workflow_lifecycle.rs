use chrono::{DateTime, Utc};
use serde_json::value::RawValue;
use sqlx::types::Json;
use sqlx::{FromRow, PgPool};

#[derive(Debug, Clone, FromRow)]
pub struct ExposedMcpToolRow {
    pub alias: String,
    pub name: String,
    pub description: Option<String>,
    pub input_schema: Option<Json<Box<RawValue>>>,
    pub write_side: bool,
}

#[derive(Debug, Clone, FromRow)]
pub struct AuthoringCredentialCapabilityRow {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub configured: bool,
    pub expires_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct AuthoringSubworkflowCapabilityRow {
    pub id: String,
    pub name: String,
    pub status: String,
    pub latest_version: i32,
}

pub async fn deactivate_workflow(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
) -> Result<bool, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let deleted = sqlx::query(
        r#"
        UPDATE workflows SET deleted_at = now()
        WHERE id = $1 AND org_id = $2 AND deleted_at IS NULL
        "#,
    )
    .bind(workflow_id)
    .bind(org_id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if deleted == 0 {
        return Ok(false);
    }

    sqlx::query(
        r#"
        UPDATE workflow_rollouts
        SET status = 'cancelled',
            rolled_back_reason = NULLIF(TRIM($3::text), ''),
            decision_reason = NULLIF(TRIM($3::text), ''),
            ended_at = now(), updated_at = now()
        WHERE org_id = $1 AND workflow_id = $2 AND status = 'active'
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .bind("workflow_deleted")
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        r#"
        DELETE FROM schedule_entries WHERE org_id = $1 AND workflow_id = $2
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(true)
}

#[derive(Debug, Clone)]
pub struct PauseWorkflowRow {
    pub previous: String,
    pub status: String,
    pub reason: String,
}

pub async fn pause_workflow(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
    paused_manual_status: &str,
    paused_breaker_status: &str,
    sanitized_reason: &str,
) -> Result<Option<PauseWorkflowRow>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let current = sqlx::query_scalar::<_, String>(
        r#"
        SELECT status FROM workflows
        WHERE org_id = $1 AND id = $2 AND deleted_at IS NULL
        FOR UPDATE
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_optional(&mut *tx)
    .await?;

    let Some(status) = current else {
        return Ok(None);
    };
    if status == paused_manual_status || status == paused_breaker_status {
        return Ok(Some(PauseWorkflowRow {
            previous: status.clone(),
            status,
            reason: String::new(),
        }));
    }

    let reason_param = if sanitized_reason.is_empty() {
        None
    } else {
        Some(sanitized_reason)
    };
    sqlx::query(
        r#"
        UPDATE workflows SET status = $3, paused_reason = $4
        WHERE org_id = $1 AND id = $2 AND deleted_at IS NULL
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .bind(paused_manual_status)
    .bind(reason_param)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(Some(PauseWorkflowRow {
        previous: status,
        status: paused_manual_status.to_owned(),
        reason: sanitized_reason.to_owned(),
    }))
}

pub async fn list_exposed_mcp_tools_for_ai(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<ExposedMcpToolRow>, sqlx::Error> {
    sqlx::query_as::<_, ExposedMcpToolRow>(
        r#"
        SELECT c.alias, d.name, d.description, d.input_schema, d.write_side
        FROM mcp_connections c
        JOIN mcp_tool_descriptors d ON d.connection_id = c.id
        WHERE c.org_id = $1 AND c.enabled = true AND c.expose_to_ai = true
          AND d.enabled = true AND d.expose_to_ai = true
        ORDER BY c.alias, d.name
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

pub async fn list_authoring_credential_capabilities(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<AuthoringCredentialCapabilityRow>, sqlx::Error> {
    sqlx::query_as::<_, AuthoringCredentialCapabilityRow>(
        r#"
        SELECT id, name, kind, (secret_ref <> '')::bool AS configured, expires_at, updated_at
        FROM credentials
        WHERE org_id = $1
        ORDER BY name, id
        LIMIT 201
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

pub async fn list_authoring_subworkflow_capabilities(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<AuthoringSubworkflowCapabilityRow>, sqlx::Error> {
    sqlx::query_as::<_, AuthoringSubworkflowCapabilityRow>(
        r#"
        SELECT w.id, w.name, w.status, max(wv.version)::int AS latest_version
        FROM workflows w
        JOIN workflow_versions wv ON wv.workflow_id = w.id AND wv.org_id = w.org_id
        WHERE w.org_id = $1 AND w.deleted_at IS NULL
        GROUP BY w.id, w.name, w.status
        ORDER BY w.name, w.id
        LIMIT 201
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}
