use crate::credentials::{NewAuditLog, insert_audit_log_row_tx};
use chrono::{DateTime, Utc};
use serde_json::json;
use serde_json::value::RawValue;
use sqlx::types::Json;
use sqlx::{FromRow, PgPool, Postgres, Transaction};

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

/* --------------------- Restore, Rollback & Write Keys --------------------- */

#[derive(Debug, Clone)]
pub struct ScheduleSyncEntry {
    pub id: String,
    pub node_id: String,
    pub cron_expression: String,
    pub next_fire_at: DateTime<Utc>,
}

async fn sync_workflow_schedules_tx(
    tx: &mut Transaction<'_, Postgres>,
    org_id: &str,
    workflow_id: &str,
    version_id: &str,
    created_by: Option<&str>,
    entries: &[ScheduleSyncEntry],
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM schedule_entries WHERE org_id = $1 AND workflow_id = $2")
        .bind(org_id)
        .bind(workflow_id)
        .execute(&mut **tx)
        .await?;

    for entry in entries {
        sqlx::query(
            r#"
            INSERT INTO schedule_entries
              (id, org_id, workflow_id, workflow_version_id, node_id, cron_expression, enabled, next_fire_at, created_by)
            VALUES ($1, $2, $3, $4, $5, $6, true, $7, $8)
            ON CONFLICT (org_id, workflow_version_id, node_id) DO UPDATE SET
              cron_expression = excluded.cron_expression,
              next_fire_at = excluded.next_fire_at,
              claimed_due_at = NULL,
              enabled = true,
              updated_at = now()
            "#,
        )
        .bind(&entry.id)
        .bind(org_id)
        .bind(workflow_id)
        .bind(version_id)
        .bind(&entry.node_id)
        .bind(&entry.cron_expression)
        .bind(entry.next_fire_at)
        .bind(created_by)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

#[derive(Debug)]
pub enum ReactivateWorkflowError {
    NotFound,
    VersionMalformed,
    ScheduleError(String),
    Db(sqlx::Error),
}

pub async fn reactivate_workflow<F>(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
    created_by: Option<&str>,
    extract_schedules: F,
) -> Result<(), ReactivateWorkflowError>
where
    F: FnOnce(&str) -> Result<Vec<ScheduleSyncEntry>, ReactivateWorkflowError>,
{
    let mut tx = pool.begin().await.map_err(ReactivateWorkflowError::Db)?;
    let restored = sqlx::query(
        r#"
        UPDATE workflows SET deleted_at = NULL
        WHERE id = $1 AND org_id = $2 AND deleted_at IS NOT NULL
        "#,
    )
    .bind(workflow_id)
    .bind(org_id)
    .execute(&mut *tx)
    .await
    .map_err(ReactivateWorkflowError::Db)?
    .rows_affected();
    if restored == 0 {
        return Err(ReactivateWorkflowError::NotFound);
    }

    let latest = sqlx::query_as::<_, (String, Json<Box<RawValue>>)>(
        r#"
        SELECT id, dag_json FROM workflow_versions
        WHERE org_id = $1 AND workflow_id = $2
        ORDER BY version DESC LIMIT 1
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(ReactivateWorkflowError::Db)?;

    if let Some((version_id, dag_json)) = latest {
        let entries = extract_schedules(dag_json.0.get())?;
        sync_workflow_schedules_tx(
            &mut tx,
            org_id,
            workflow_id,
            &version_id,
            created_by,
            &entries,
        )
        .await
        .map_err(ReactivateWorkflowError::Db)?;
    }

    tx.commit().await.map_err(ReactivateWorkflowError::Db)?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct RollbackWorkflowOutcome {
    pub version_id: String,
    pub version: i32,
    pub source_version: i32,
    pub attempts: i32,
}

#[derive(Debug)]
pub enum RollbackWorkflowError {
    WorkflowNotFound,
    RolloutActive,
    SourceVersionNotFound,
    VersionMalformed,
    Conflict,
    Other(String),
}

pub struct PreparedRollback {
    pub canonical_dag_json: Vec<u8>,
    pub schedules: Vec<ScheduleSyncEntry>,
}

pub const WORKFLOW_VERSION_WRITE_ATTEMPTS: i32 = 3;

fn is_retryable_version_conflict(err: &sqlx::Error) -> bool {
    if let sqlx::Error::Database(db_err) = err
        && db_err.code().as_deref() == Some("23505")
    {
        return matches!(
            db_err.constraint(),
            Some("workflow_versions_org_workflow_version_idx") | Some("workflows_pkey")
        );
    }
    false
}

pub async fn rollback_workflow_version<F, G>(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
    source_version_id: &str,
    created_by: Option<&str>,
    mut new_version_id: G,
    mut prepare: F,
) -> Result<RollbackWorkflowOutcome, RollbackWorkflowError>
where
    G: FnMut() -> String,
    F: FnMut(&str) -> Result<PreparedRollback, RollbackWorkflowError>,
{
    for attempt in 1..=WORKFLOW_VERSION_WRITE_ATTEMPTS {
        let res = rollback_attempt(
            pool,
            org_id,
            workflow_id,
            source_version_id,
            created_by,
            new_version_id(),
            &mut prepare,
        )
        .await;
        match res {
            Ok((version_id, version, source_version)) => {
                return Ok(RollbackWorkflowOutcome {
                    version_id,
                    version,
                    source_version,
                    attempts: attempt,
                });
            }
            Err(AttemptErr::Retryable) if attempt < WORKFLOW_VERSION_WRITE_ATTEMPTS => continue,
            Err(AttemptErr::Retryable) => return Err(RollbackWorkflowError::Conflict),
            Err(AttemptErr::Final(e)) => return Err(e),
        }
    }
    Err(RollbackWorkflowError::Conflict)
}

enum AttemptErr {
    Retryable,
    Final(RollbackWorkflowError),
}

async fn rollback_attempt<F>(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
    source_version_id: &str,
    created_by: Option<&str>,
    version_id: String,
    prepare: &mut F,
) -> Result<(String, i32, i32), AttemptErr>
where
    F: FnMut(&str) -> Result<PreparedRollback, RollbackWorkflowError>,
{
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| AttemptErr::Final(RollbackWorkflowError::Other(e.to_string())))?;

    let locked = sqlx::query_scalar::<_, String>(
        "SELECT id FROM workflows WHERE org_id = $1 AND id = $2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| AttemptErr::Final(RollbackWorkflowError::Other(e.to_string())))?;
    if locked.is_none() {
        return Err(AttemptErr::Final(RollbackWorkflowError::WorkflowNotFound));
    }

    let active_rollout = sqlx::query_scalar::<_, String>(
        "SELECT id FROM workflow_rollouts WHERE org_id = $1 AND workflow_id = $2 AND status = 'active' LIMIT 1",
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| AttemptErr::Final(RollbackWorkflowError::Other(e.to_string())))?;
    if active_rollout.is_some() {
        return Err(AttemptErr::Final(RollbackWorkflowError::RolloutActive));
    }

    let source = sqlx::query_as::<_, (i32, Json<Box<RawValue>>)>(
        "SELECT version, dag_json FROM workflow_versions WHERE id = $1 AND org_id = $2 AND workflow_id = $3",
    )
    .bind(source_version_id)
    .bind(org_id)
    .bind(workflow_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| AttemptErr::Final(RollbackWorkflowError::Other(e.to_string())))?;
    let Some((source_version, source_dag)) = source else {
        return Err(AttemptErr::Final(
            RollbackWorkflowError::SourceVersionNotFound,
        ));
    };

    let prepared = prepare(source_dag.0.get()).map_err(AttemptErr::Final)?;
    let canonical_raw = String::from_utf8(prepared.canonical_dag_json)
        .map_err(|e| AttemptErr::Final(RollbackWorkflowError::Other(e.to_string())))?;

    let latest = sqlx::query_as::<
        _,
        (
            i32,
            Option<Json<Box<RawValue>>>,
            Option<Json<Box<RawValue>>>,
        ),
    >(
        r#"
        SELECT version, slo_json, upstream_health_sources
        FROM workflow_versions
        WHERE workflow_id = $1 AND org_id = $2
        ORDER BY version DESC LIMIT 1
        "#,
    )
    .bind(workflow_id)
    .bind(org_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| AttemptErr::Final(RollbackWorkflowError::Other(e.to_string())))?;

    let next_version = latest.0 + 1;
    let slo_str = latest.1.as_ref().map(|j| j.0.get());
    let up_str = latest.2.as_ref().map(|j| j.0.get());

    let insert_res = sqlx::query(
        r#"
        INSERT INTO workflow_versions
          (id, org_id, workflow_id, version, dag_json, created_by, upstream_health_sources, slo_json, source)
        VALUES ($1, $2, $3, $4, $5::jsonb, $6, $7::jsonb, $8::jsonb, 'rollback')
        "#,
    )
    .bind(&version_id)
    .bind(org_id)
    .bind(workflow_id)
    .bind(next_version)
    .bind(&canonical_raw)
    .bind(created_by)
    .bind(up_str)
    .bind(slo_str)
    .execute(&mut *tx)
    .await;

    if let Err(err) = insert_res {
        if is_retryable_version_conflict(&err) {
            return Err(AttemptErr::Retryable);
        }
        return Err(AttemptErr::Final(RollbackWorkflowError::Other(
            err.to_string(),
        )));
    }

    sync_workflow_schedules_tx(
        &mut tx,
        org_id,
        workflow_id,
        &version_id,
        created_by,
        &prepared.schedules,
    )
    .await
    .map_err(|e| AttemptErr::Final(RollbackWorkflowError::Other(e.to_string())))?;

    tx.commit()
        .await
        .map_err(|e| AttemptErr::Final(RollbackWorkflowError::Other(e.to_string())))?;

    Ok((version_id, next_version, source_version))
}

#[derive(Debug, Clone, FromRow)]
pub struct LiveAgentClientCeilingRow {
    pub id: String,
    pub name: String,
    pub capabilities: Vec<String>,
    pub created_by: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct LatestAgentWriteWorkflowRow {
    pub workflow_id: String,
    pub name: String,
    pub dag_json: Json<Box<RawValue>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct CallableWriteSideMcpToolRow {
    pub alias: String,
    pub name: String,
}

pub async fn list_live_agent_client_ceilings(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<LiveAgentClientCeilingRow>, sqlx::Error> {
    sqlx::query_as::<_, LiveAgentClientCeilingRow>(
        r#"
        SELECT id, name, capabilities, created_by FROM agent_clients
        WHERE org_id = $1 AND revoked_at IS NULL AND expires_at > now()
        ORDER BY created_at DESC, id DESC
        LIMIT 200
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

pub async fn list_latest_agent_write_workflows(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<LatestAgentWriteWorkflowRow>, sqlx::Error> {
    sqlx::query_as::<_, LatestAgentWriteWorkflowRow>(
        r#"
        SELECT w.id AS workflow_id, w.name, latest.dag_json
        FROM workflows w
        CROSS JOIN LATERAL (
          SELECT wv.dag_json FROM workflow_versions wv
          WHERE wv.org_id = w.org_id AND wv.workflow_id = w.id
          ORDER BY wv.version DESC
          LIMIT 1
        ) latest
        WHERE w.org_id = $1 AND w.deleted_at IS NULL
          AND latest.dag_json @> '{"nodes":[{"config":{"allowWriteTools":true}}]}'
        ORDER BY w.name, w.id
        LIMIT 200
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

pub async fn list_callable_write_side_mcp_tools(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<CallableWriteSideMcpToolRow>, sqlx::Error> {
    sqlx::query_as::<_, CallableWriteSideMcpToolRow>(
        r#"
        SELECT c.alias, d.name
        FROM mcp_tool_descriptors d
        JOIN mcp_connections c ON c.id = d.connection_id
        WHERE c.org_id = $1 AND c.enabled AND c.status = 'active' AND d.enabled AND d.write_side
        ORDER BY c.alias, d.name
        LIMIT 200
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

/* --------------------- Workflow Version Save ------------------------------ */

pub struct SaveWorkflowVersionParams<'a> {
    pub org_id: &'a str,
    pub user_id: &'a str,
    pub workflow_id: &'a str,
    pub workflow_name: &'a str,
    pub canonical_dag_json: &'a str,
    pub upstream_health_sources: Option<&'a str>,
    pub upstream_health_sources_provided: bool,
    pub expected_base_version_id: Option<&'a str>,
    pub source: &'a str,
    pub schedules: &'a [ScheduleSyncEntry],
}

#[derive(Debug, Clone)]
pub struct SaveWorkflowVersionResult {
    pub version_id: String,
    pub version: i32,
    pub attempts: i32,
}

#[derive(Debug)]
pub enum SaveWorkflowVersionError {
    NotFound,
    IdTaken,
    RolloutActive,
    BaseMoved,
    Conflict,
    Other(String),
}

enum SaveAttemptErr {
    Retryable,
    Final(SaveWorkflowVersionError),
}

fn is_retryable_save_pg_error(err: &sqlx::Error) -> bool {
    if let sqlx::Error::Database(db_err) = err
        && db_err.code().as_deref() == Some("23505")
    {
        return matches!(
            db_err.constraint(),
            Some("workflow_versions_org_workflow_version_idx") | Some("workflows_pkey")
        );
    }
    false
}

pub async fn save_workflow_version<F>(
    pool: &PgPool,
    params: &SaveWorkflowVersionParams<'_>,
    mut new_id: F,
) -> Result<SaveWorkflowVersionResult, SaveWorkflowVersionError>
where
    F: FnMut() -> String,
{
    for attempt in 1..=WORKFLOW_VERSION_WRITE_ATTEMPTS {
        match save_workflow_version_attempt(pool, params, &mut new_id).await {
            Ok((version_id, version)) => {
                return Ok(SaveWorkflowVersionResult {
                    version_id,
                    version,
                    attempts: attempt,
                });
            }
            Err(SaveAttemptErr::Retryable) if attempt < WORKFLOW_VERSION_WRITE_ATTEMPTS => {
                continue;
            }
            Err(SaveAttemptErr::Retryable) => return Err(SaveWorkflowVersionError::Conflict),
            Err(SaveAttemptErr::Final(err)) => return Err(err),
        }
    }
    Err(SaveWorkflowVersionError::Conflict)
}

async fn save_workflow_version_attempt<F>(
    pool: &PgPool,
    params: &SaveWorkflowVersionParams<'_>,
    new_id: &mut F,
) -> Result<(String, i32), SaveAttemptErr>
where
    F: FnMut() -> String,
{
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| SaveAttemptErr::Final(SaveWorkflowVersionError::Other(e.to_string())))?;

    let created_by = (!params.user_id.is_empty()).then_some(params.user_id);

    let existing = sqlx::query_scalar::<_, String>(
        "SELECT id FROM workflows WHERE id = $1 AND org_id = $2 AND deleted_at IS NULL",
    )
    .bind(params.workflow_id)
    .bind(params.org_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| SaveAttemptErr::Final(SaveWorkflowVersionError::Other(e.to_string())))?;

    if existing.is_some() {
        let locked = sqlx::query_scalar::<_, String>(
            "SELECT id FROM workflows WHERE org_id = $1 AND id = $2 AND deleted_at IS NULL FOR UPDATE",
        )
        .bind(params.org_id)
        .bind(params.workflow_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| SaveAttemptErr::Final(SaveWorkflowVersionError::Other(e.to_string())))?;
        if locked.is_none() {
            return Err(SaveAttemptErr::Final(SaveWorkflowVersionError::NotFound));
        }
        sqlx::query(
            "UPDATE workflows SET name = $3 WHERE id = $1 AND org_id = $2 AND deleted_at IS NULL",
        )
        .bind(params.workflow_id)
        .bind(params.org_id)
        .bind(params.workflow_name)
        .execute(&mut *tx)
        .await
        .map_err(|e| SaveAttemptErr::Final(SaveWorkflowVersionError::Other(e.to_string())))?;
    } else {
        let inserted = sqlx::query(
            r#"
            INSERT INTO workflows (id, org_id, name, created_by)
            VALUES ($1, $2, $3, $4)
            ON CONFLICT DO NOTHING
            "#,
        )
        .bind(params.workflow_id)
        .bind(params.org_id)
        .bind(params.workflow_name)
        .bind(created_by)
        .execute(&mut *tx)
        .await
        .map_err(|e| {
            if is_retryable_save_pg_error(&e) {
                SaveAttemptErr::Retryable
            } else {
                SaveAttemptErr::Final(SaveWorkflowVersionError::Other(e.to_string()))
            }
        })?
        .rows_affected();

        if inserted == 0 {
            let owner_state = sqlx::query_scalar::<_, Option<DateTime<Utc>>>(
                "SELECT deleted_at FROM workflows WHERE org_id = $1 AND id = $2",
            )
            .bind(params.org_id)
            .bind(params.workflow_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| SaveAttemptErr::Final(SaveWorkflowVersionError::Other(e.to_string())))?;
            return match owner_state {
                None => Err(SaveAttemptErr::Final(SaveWorkflowVersionError::IdTaken)),
                Some(Some(_)) => Err(SaveAttemptErr::Final(SaveWorkflowVersionError::NotFound)),
                Some(None) => Err(SaveAttemptErr::Retryable),
            };
        }
    }

    if let Some(expected_base) = params.expected_base_version_id {
        let current = sqlx::query_scalar::<_, String>(
            r#"
            SELECT id FROM workflow_versions
            WHERE workflow_id = $1 AND org_id = $2
            ORDER BY version DESC LIMIT 1
            "#,
        )
        .bind(params.workflow_id)
        .bind(params.org_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| SaveAttemptErr::Final(SaveWorkflowVersionError::Other(e.to_string())))?
        .unwrap_or_default();
        if current != expected_base {
            return Err(SaveAttemptErr::Final(SaveWorkflowVersionError::BaseMoved));
        }
    }

    let active_rollout = sqlx::query_scalar::<_, String>(
        "SELECT id FROM workflow_rollouts WHERE org_id = $1 AND workflow_id = $2 AND status = 'active' LIMIT 1",
    )
    .bind(params.org_id)
    .bind(params.workflow_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| SaveAttemptErr::Final(SaveWorkflowVersionError::Other(e.to_string())))?;
    if active_rollout.is_some() {
        return Err(SaveAttemptErr::Final(
            SaveWorkflowVersionError::RolloutActive,
        ));
    }

    let latest = sqlx::query_as::<
        _,
        (
            i32,
            Option<Json<Box<RawValue>>>,
            Option<Json<Box<RawValue>>>,
        ),
    >(
        r#"
        SELECT version, slo_json, upstream_health_sources
        FROM workflow_versions
        WHERE workflow_id = $1 AND org_id = $2
        ORDER BY version DESC
        LIMIT 1
        "#,
    )
    .bind(params.workflow_id)
    .bind(params.org_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| SaveAttemptErr::Final(SaveWorkflowVersionError::Other(e.to_string())))?;

    let mut version = 0_i32;
    let mut resolved_slo: Option<String> = None;
    let mut resolved_upstream: Option<String> = params.upstream_health_sources.map(str::to_owned);
    if let Some((latest_ver, latest_slo, latest_up)) = latest {
        version = latest_ver;
        resolved_slo = latest_slo.map(|j| j.0.get().to_owned());
        if !params.upstream_health_sources_provided {
            resolved_upstream = latest_up.map(|j| j.0.get().to_owned());
        }
    }

    let version_id = new_id();
    let next_version = version + 1;
    let insert_res = sqlx::query(
        r#"
        INSERT INTO workflow_versions
          (id, org_id, workflow_id, version, dag_json, created_by, upstream_health_sources, slo_json, source)
        VALUES ($1, $2, $3, $4, $5::jsonb, $6, $7::jsonb, $8::jsonb, $9)
        "#,
    )
    .bind(&version_id)
    .bind(params.org_id)
    .bind(params.workflow_id)
    .bind(next_version)
    .bind(params.canonical_dag_json)
    .bind(created_by)
    .bind(resolved_upstream.as_deref())
    .bind(resolved_slo.as_deref())
    .bind(params.source)
    .execute(&mut *tx)
    .await;

    if let Err(err) = insert_res {
        if is_retryable_save_pg_error(&err) {
            return Err(SaveAttemptErr::Retryable);
        }
        return Err(SaveAttemptErr::Final(SaveWorkflowVersionError::Other(
            err.to_string(),
        )));
    }

    sync_workflow_schedules_tx(
        &mut tx,
        params.org_id,
        params.workflow_id,
        &version_id,
        created_by,
        params.schedules,
    )
    .await
    .map_err(|e| SaveAttemptErr::Final(SaveWorkflowVersionError::Other(e.to_string())))?;

    if params.upstream_health_sources_provided {
        let resumed = sqlx::query_scalar::<_, String>(
            r#"
            UPDATE workflows AS w
            SET status = 'active', paused_reason = NULL
            WHERE w.org_id = $1
              AND w.id = $2
              AND w.deleted_at IS NULL
              AND w.status = 'paused_upstream_degraded'
              AND NOT EXISTS (
                SELECT 1 FROM upstream_health_sources AS s
                WHERE s.org_id = w.org_id
                  AND s.enabled = true
                  AND s.last_degraded = true
                  AND (
                    SELECT v.upstream_health_sources FROM workflow_versions AS v
                    WHERE v.org_id = w.org_id AND v.workflow_id = w.id
                    ORDER BY v.version DESC LIMIT 1
                  ) @> jsonb_build_array(s.name)
              )
            RETURNING w.id
            "#,
        )
        .bind(params.org_id)
        .bind(params.workflow_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| SaveAttemptErr::Final(SaveWorkflowVersionError::Other(e.to_string())))?;

        for wf_id in resumed {
            let audit_id = new_id();
            let meta = json!({ "via": "workflow_version_saved", "versionId": version_id });
            insert_audit_log_row_tx(
                &mut tx,
                NewAuditLog {
                    id: &audit_id,
                    org_id: params.org_id,
                    user_id: created_by,
                    action: "workflow.resumed.upstream",
                    target_type: Some("workflow"),
                    target_id: Some(&wf_id),
                    metadata: &meta,
                },
            )
            .await
            .map_err(|e| SaveAttemptErr::Final(SaveWorkflowVersionError::Other(e.to_string())))?;
        }
    }

    tx.commit()
        .await
        .map_err(|e| SaveAttemptErr::Final(SaveWorkflowVersionError::Other(e.to_string())))?;

    Ok((version_id, next_version))
}
