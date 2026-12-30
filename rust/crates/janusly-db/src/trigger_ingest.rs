use chrono::{DateTime, Utc};
use serde_json::value::RawValue;
use sqlx::types::Json;
use sqlx::{FromRow, PgConnection, PgPool};

use crate::slack_interactions::SlackInteractionConnectionRow;

#[derive(Debug, Clone, FromRow)]
pub struct WorkflowIngestStateRow {
    pub status: String,
    pub deleted_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct LatestWorkflowDagRow {
    pub workflow_id: String,
    pub dag_json: Json<Box<RawValue>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct TriggerEventRow {
    pub id: String,
    pub org_id: String,
    pub trigger_type: String,
    pub workflow_id: Option<String>,
    pub workflow_version_id: String,
    pub node_id: String,
    pub status: String,
    pub run_id: Option<String>,
    pub dedupe_key: Option<String>,
    pub payload_json: Json<Box<RawValue>>,
    pub skipped_reason: Option<String>,
    pub created_at: DateTime<Utc>,
    pub workflow_rollout_id: Option<String>,
    pub workflow_rollout_variant: Option<String>,
}

#[derive(Debug, Clone, FromRow)]
pub struct TriggerEventRateAdmissionRow {
    pub status: String,
    pub rate_admitted_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct TriggerResourceDedupeRow {
    pub org_id: String,
    pub workflow_id: String,
    pub node_id: String,
    pub resource_key_hash: String,
    pub trigger_event_id: String,
    pub run_id: Option<String>,
    pub claimed_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct RecoveryItemTxRow {
    pub id: String,
    pub status: String,
    pub owner: Option<String>,
}

#[derive(Debug, Clone, FromRow)]
pub struct WebhookCredentialRow {
    pub id: String,
    pub secret_ref: String,
    pub expires_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
}

pub async fn get_webhook_credential_by_name_and_kind(
    pool: &PgPool,
    org_id: &str,
    kind: &str,
    name: &str,
) -> Result<Option<WebhookCredentialRow>, sqlx::Error> {
    sqlx::query_as::<_, WebhookCredentialRow>(
        "SELECT id, secret_ref, expires_at, updated_at FROM credentials WHERE org_id = $1 AND kind = $2 AND name = $3",
    )
    .bind(org_id)
    .bind(kind)
    .bind(name)
    .fetch_optional(pool)
    .await
}

/// Two rows mean that the name is ambiguous.
pub async fn list_template_secret_credentials(
    pool: &PgPool,
    org_id: &str,
    upper_name: &str,
) -> Result<Vec<WebhookCredentialRow>, sqlx::Error> {
    sqlx::query_as::<_, WebhookCredentialRow>(
        "SELECT id, secret_ref, expires_at, updated_at FROM credentials \
         WHERE org_id = $1 AND kind = 'template_secret' AND upper(name) = $2 \
         ORDER BY id LIMIT 2",
    )
    .bind(org_id)
    .bind(upper_name)
    .fetch_all(pool)
    .await
}

pub async fn get_workflow_version_with_workflow_id(
    pool: &PgPool,
    version_id: &str,
    org_id: &str,
) -> Result<Option<LatestWorkflowDagRow>, sqlx::Error> {
    sqlx::query_as::<_, LatestWorkflowDagRow>(
        "SELECT workflow_id, dag_json FROM workflow_versions WHERE id = $1 AND org_id = $2",
    )
    .bind(version_id)
    .bind(org_id)
    .fetch_optional(pool)
    .await
}

pub async fn get_workflow_ingest_state(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
) -> Result<Option<WorkflowIngestStateRow>, sqlx::Error> {
    sqlx::query_as::<_, WorkflowIngestStateRow>(
        "SELECT status, deleted_at FROM workflows WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_optional(pool)
    .await
}

pub async fn resolve_public_callback_workflow_org(
    pool: &PgPool,
    workflow_id: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        "SELECT org_id FROM workflows WHERE id = $1 AND deleted_at IS NULL",
    )
    .bind(workflow_id)
    .fetch_optional(pool)
    .await
}

pub async fn list_latest_workflow_version_dags(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<LatestWorkflowDagRow>, sqlx::Error> {
    sqlx::query_as::<_, LatestWorkflowDagRow>(
        r#"
        SELECT DISTINCT ON (wv.workflow_id) wv.workflow_id, wv.dag_json
        FROM workflow_versions wv
        JOIN workflows w ON w.id = wv.workflow_id AND w.org_id = wv.org_id
        WHERE wv.org_id = $1 AND w.deleted_at IS NULL
        ORDER BY wv.workflow_id, wv.version DESC
        LIMIT 1000
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn insert_trigger_event(
    pool: &PgPool,
    id: &str,
    org_id: &str,
    trigger_type: &str,
    workflow_id: &str,
    workflow_version_id: &str,
    node_id: &str,
    dedupe_key: Option<&str>,
    payload_json: &str,
    workflow_rollout_id: Option<&str>,
    workflow_rollout_variant: Option<&str>,
    submitted_by: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        INSERT INTO trigger_events (id, org_id, trigger_type, workflow_id,
                                    workflow_version_id, node_id, status, dedupe_key, payload_json,
                                    workflow_rollout_id, workflow_rollout_variant, submitted_by)
        VALUES ($1, $2, $3, $4, $5, $6, 'received', $7, $8::jsonb, $9, $10, $11)
        ON CONFLICT DO NOTHING
        "#,
    )
    .bind(id)
    .bind(org_id)
    .bind(trigger_type)
    .bind(workflow_id)
    .bind(workflow_version_id)
    .bind(node_id)
    .bind(dedupe_key)
    .bind(payload_json)
    .bind(workflow_rollout_id)
    .bind(workflow_rollout_variant)
    .bind(submitted_by)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

pub async fn find_trigger_event_by_dedupe(
    pool: &PgPool,
    org_id: &str,
    dedupe_key: &str,
) -> Result<Option<TriggerEventRow>, sqlx::Error> {
    sqlx::query_as::<_, TriggerEventRow>(
        r#"
        SELECT id, org_id, trigger_type, workflow_id, workflow_version_id, node_id,
               status, run_id, dedupe_key, payload_json, skipped_reason, created_at,
               workflow_rollout_id, workflow_rollout_variant
        FROM trigger_events
        WHERE org_id = $1 AND dedupe_key = $2
        "#,
    )
    .bind(org_id)
    .bind(dedupe_key)
    .fetch_optional(pool)
    .await
}

pub async fn get_trigger_event(
    pool: &PgPool,
    org_id: &str,
    id: &str,
) -> Result<Option<TriggerEventRow>, sqlx::Error> {
    sqlx::query_as::<_, TriggerEventRow>(
        r#"
        SELECT id, org_id, trigger_type, workflow_id, workflow_version_id, node_id,
               status, run_id, dedupe_key, payload_json, skipped_reason, created_at,
               workflow_rollout_id, workflow_rollout_variant
        FROM trigger_events
        WHERE org_id = $1 AND id = $2
        "#,
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(pool)
    .await
}

pub async fn mark_trigger_event_outcome(
    pool: &PgPool,
    org_id: &str,
    id: &str,
    status: &str,
    skipped_reason: Option<&str>,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "UPDATE trigger_events SET status = $3, skipped_reason = $4 WHERE org_id = $1 AND id = $2 AND status = 'received'",
    )
    .bind(org_id)
    .bind(id)
    .bind(status)
    .bind(skipped_reason)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

/* --------------------- Trigger Storm-Guard Admission ---------------------- */

pub async fn get_trigger_event_rate_admission_for_update_tx(
    tx: &mut PgConnection,
    org_id: &str,
    id: &str,
) -> Result<Option<TriggerEventRateAdmissionRow>, sqlx::Error> {
    sqlx::query_as::<_, TriggerEventRateAdmissionRow>(
        "SELECT status, rate_admitted_at FROM trigger_events WHERE org_id = $1 AND id = $2 FOR UPDATE",
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(tx)
    .await
}

pub async fn mark_trigger_event_rate_admitted_tx(
    tx: &mut PgConnection,
    org_id: &str,
    id: &str,
    admitted_at: DateTime<Utc>,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "UPDATE trigger_events SET rate_admitted_at = $3 WHERE org_id = $1 AND id = $2 AND status = 'received' AND rate_admitted_at IS NULL",
    )
    .bind(org_id)
    .bind(id)
    .bind(admitted_at)
    .execute(tx)
    .await?;
    Ok(res.rows_affected())
}

pub async fn mark_trigger_event_rate_limited_tx(
    tx: &mut PgConnection,
    org_id: &str,
    id: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "UPDATE trigger_events SET status = 'skipped', skipped_reason = 'rate_limited' WHERE org_id = $1 AND id = $2 AND status = 'received' AND rate_admitted_at IS NULL",
    )
    .bind(org_id)
    .bind(id)
    .execute(tx)
    .await?;
    Ok(res.rows_affected())
}

pub async fn bump_rate_window_tx(
    tx: &mut PgConnection,
    name: &str,
    key: &str,
    window_start: DateTime<Utc>,
    expires_at: DateTime<Utc>,
) -> Result<i32, sqlx::Error> {
    sqlx::query_scalar::<_, i32>(
        r#"
        INSERT INTO rate_limit_windows (name, key, window_start, count, expires_at)
        VALUES ($1, $2, $3, 1, $4)
        ON CONFLICT (name, key, window_start)
        DO UPDATE SET count = rate_limit_windows.count + 1
        RETURNING count
        "#,
    )
    .bind(name)
    .bind(key)
    .bind(window_start)
    .bind(expires_at)
    .fetch_one(tx)
    .await
}

/* --------------------- Trigger Resource Dedupe ---------------------------- */

#[allow(clippy::too_many_arguments)]
pub async fn claim_trigger_resource_dedupe(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
    node_id: &str,
    resource_key_hash: &str,
    trigger_event_id: &str,
    window_seconds: i32,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        r#"
        INSERT INTO trigger_resource_dedupes (
          org_id, workflow_id, node_id, resource_key_hash, trigger_event_id, claimed_at, expires_at
        )
        VALUES ($1, $2, $3, $4, $5, now(), now() + make_interval(secs => $6::int))
        ON CONFLICT (org_id, workflow_id, node_id, resource_key_hash) DO UPDATE
        SET trigger_event_id = EXCLUDED.trigger_event_id,
            run_id = NULL,
            claimed_at = EXCLUDED.claimed_at,
            expires_at = EXCLUDED.expires_at
        WHERE trigger_resource_dedupes.expires_at <= EXCLUDED.claimed_at
           OR trigger_resource_dedupes.trigger_event_id = EXCLUDED.trigger_event_id
           OR EXISTS (
             SELECT 1 FROM runs r
             WHERE r.org_id = trigger_resource_dedupes.org_id
               AND r.id = COALESCE(trigger_resource_dedupes.run_id, (
                 SELECT te.run_id FROM trigger_events te
                 WHERE te.org_id = trigger_resource_dedupes.org_id
                   AND te.id = trigger_resource_dedupes.trigger_event_id))
               AND r.status IN ('failed', 'cancelled', 'timed_out'))
        RETURNING trigger_event_id
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .bind(node_id)
    .bind(resource_key_hash)
    .bind(trigger_event_id)
    .bind(window_seconds)
    .fetch_optional(pool)
    .await
}

pub async fn get_trigger_resource_dedupe(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
    node_id: &str,
    resource_key_hash: &str,
) -> Result<Option<TriggerResourceDedupeRow>, sqlx::Error> {
    sqlx::query_as::<_, TriggerResourceDedupeRow>(
        r#"
        SELECT org_id, workflow_id, node_id, resource_key_hash, trigger_event_id, run_id, claimed_at, expires_at
        FROM trigger_resource_dedupes
        WHERE org_id = $1 AND workflow_id = $2 AND node_id = $3 AND resource_key_hash = $4
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .bind(node_id)
    .bind(resource_key_hash)
    .fetch_optional(pool)
    .await
}

pub async fn set_trigger_resource_dedupe_run_id(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
    node_id: &str,
    resource_key_hash: &str,
    run_id: &str,
    trigger_event_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        UPDATE trigger_resource_dedupes
        SET run_id = $5
        WHERE org_id = $1 AND workflow_id = $2 AND node_id = $3
          AND resource_key_hash = $4 AND trigger_event_id = $6
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .bind(node_id)
    .bind(resource_key_hash)
    .bind(run_id)
    .bind(trigger_event_id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn release_trigger_resource_dedupe(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
    node_id: &str,
    resource_key_hash: &str,
    trigger_event_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        DELETE FROM trigger_resource_dedupes
        WHERE org_id = $1 AND workflow_id = $2 AND node_id = $3
          AND resource_key_hash = $4 AND trigger_event_id = $5 AND run_id IS NULL
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .bind(node_id)
    .bind(resource_key_hash)
    .bind(trigger_event_id)
    .execute(pool)
    .await?;
    Ok(())
}

/* --------------------- Stored Objects (Email Attachments) ----------------- */

#[allow(clippy::too_many_arguments)]
pub async fn insert_stored_object(
    pool: &PgPool,
    id: &str,
    org_id: &str,
    run_id: Option<&str>,
    trigger_event_id: Option<&str>,
    provider: &str,
    location: &str,
    object_key: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        WITH RECURSIVE up AS (
          SELECT r.id, r.parent_run_id FROM runs r
          WHERE r.org_id = $2::text AND r.id = $3::text
          UNION
          SELECT r.id, r.parent_run_id FROM runs r
          JOIN up ON r.id = up.parent_run_id
          WHERE r.org_id = $2::text
        )
        INSERT INTO stored_objects (id, org_id, root_run_id, trigger_event_id, provider, location, object_key)
        VALUES (
          $1, $2::text,
          (SELECT up.id FROM up WHERE NOT EXISTS (SELECT 1 FROM up p WHERE p.id = up.parent_run_id)),
          $4, $5, $6, $7
        )
        "#,
    )
    .bind(id)
    .bind(org_id)
    .bind(run_id)
    .bind(trigger_event_id)
    .bind(provider)
    .bind(location)
    .bind(object_key)
    .execute(pool)
    .await?;
    Ok(())
}

/* --------------------- Slack Interactions Callback ------------------------ */

pub async fn get_slack_interaction_connection_for_callback(
    pool: &PgPool,
    id: &str,
) -> Result<Option<SlackInteractionConnectionRow>, sqlx::Error> {
    sqlx::query_as::<_, SlackInteractionConnectionRow>(
        r#"
        SELECT id, org_id, name, team_id, signing_credential_name,
               user_mappings, enabled, created_by, created_at, updated_at
        FROM slack_interaction_connections
        WHERE id = $1
        "#,
    )
    .bind(id)
    .fetch_optional(pool)
    .await
}

pub async fn has_slack_interaction_receipt(
    pool: &PgPool,
    id: &str,
    org_id: &str,
    connection_id: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM slack_interaction_receipts WHERE id = $1 AND org_id = $2 AND connection_id = $3)",
    )
    .bind(id)
    .bind(org_id)
    .bind(connection_id)
    .fetch_one(pool)
    .await
}

pub async fn purge_expired_slack_receipts(
    pool: &PgPool,
    org_id: &str,
    connection_id: &str,
    cutoff: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "DELETE FROM slack_interaction_receipts WHERE org_id = $1 AND connection_id = $2 AND created_at < $3",
    )
    .bind(org_id)
    .bind(connection_id)
    .bind(cutoff)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn purge_expired_slack_receipts_tx(
    tx: &mut PgConnection,
    org_id: &str,
    connection_id: &str,
    cutoff: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "DELETE FROM slack_interaction_receipts WHERE org_id = $1 AND connection_id = $2 AND created_at < $3",
    )
    .bind(org_id)
    .bind(connection_id)
    .bind(cutoff)
    .execute(tx)
    .await?;
    Ok(())
}

pub async fn insert_slack_interaction_receipt(
    pool: &PgPool,
    id: &str,
    org_id: &str,
    connection_id: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "INSERT INTO slack_interaction_receipts (id, org_id, connection_id) VALUES ($1, $2, $3) ON CONFLICT (id) DO NOTHING",
    )
    .bind(id)
    .bind(org_id)
    .bind(connection_id)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

pub async fn insert_slack_interaction_receipt_tx(
    tx: &mut PgConnection,
    id: &str,
    org_id: &str,
    connection_id: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "INSERT INTO slack_interaction_receipts (id, org_id, connection_id) VALUES ($1, $2, $3) ON CONFLICT (id) DO NOTHING",
    )
    .bind(id)
    .bind(org_id)
    .bind(connection_id)
    .execute(tx)
    .await?;
    Ok(res.rows_affected())
}

pub async fn get_recovery_item_by_id_tx(
    tx: &mut PgConnection,
    org_id: &str,
    id: &str,
) -> Result<Option<RecoveryItemTxRow>, sqlx::Error> {
    sqlx::query_as::<_, RecoveryItemTxRow>(
        "SELECT id, status, owner FROM recovery_items WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(tx)
    .await
}

pub async fn transition_recovery_item_tx(
    tx: &mut PgConnection,
    org_id: &str,
    id: &str,
    to_status: &str,
    new_owner: &str,
    actor: &str,
    from_statuses: &[&str],
) -> Result<u64, sqlx::Error> {
    let from_vec: Vec<String> = from_statuses.iter().map(|s| (*s).to_owned()).collect();
    let res = sqlx::query(
        r#"
        UPDATE recovery_items
        SET status = $3,
            owner = COALESCE($4, owner),
            first_action_at = COALESCE(first_action_at, now()),
            updated_at = now()
        WHERE org_id = $1 AND id = $2 AND status = ANY($5::text[])
        "#,
    )
    .bind(org_id)
    .bind(id)
    .bind(to_status)
    .bind(new_owner)
    .bind(&from_vec)
    .execute(tx)
    .await?;
    let _ = actor;
    Ok(res.rows_affected())
}
