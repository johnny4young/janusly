use chrono::{DateTime, Utc};
use serde_json::value::RawValue;
use sqlx::types::Json;
use sqlx::{FromRow, PgConnection, PgPool};

use crate::ops_rollout::{RecoveryCaseArtifactRow, RecoveryCaseDetailRow};
use crate::run_lifecycle::RunNodeRow;

#[derive(Debug, Clone, FromRow)]
pub struct RecoveryApprovalGrantRow {
    pub id: String,
    pub org_id: String,
    pub case_id: String,
    pub candidate_artifact_id: String,
    pub validation_artifact_id: String,
    pub case_revision: i64,
    pub granted_by: String,
    pub expires_at: DateTime<Utc>,
    pub consumed_at: Option<DateTime<Utc>>,
    pub consumed_by: Option<String>,
    pub revoked_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct AgentClientCreatorRow {
    pub id: String,
    pub created_by: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct SimilarCasesCountsRow {
    pub total: i32,
    pub recovered: i32,
    pub recurred: i32,
    pub accepted_loss: i32,
}

#[derive(Debug, Clone, FromRow)]
pub struct LockedSemanticRunRow {
    pub id: String,
    pub org_id: String,
    pub status: String,
    pub input_json: Option<Json<Box<RawValue>>>,
    pub replay_mode: Option<String>,
    pub semantic_violation_count: i32,
}

#[derive(Debug, Clone, FromRow)]
pub struct BlockingSemanticCasesRow {
    pub total_open: i32,
    pub open_quarantines: i32,
}

#[derive(Debug, Clone, FromRow)]
pub struct RunNodeRecoveryClaimRow {
    pub recovery_dead_letter_id: Option<String>,
    pub recovery_requested_by: Option<String>,
    pub recovery_claim_token: Option<String>,
    pub recovery_playbook_id: Option<String>,
    pub recovery_validation_run_id: Option<String>,
}

#[derive(Debug, Clone, FromRow)]
pub struct DeadLetterForImpactRow {
    pub org_id: String,
    pub created_at: Option<DateTime<Utc>>,
    pub replay_claimed_at: Option<DateTime<Utc>>,
    pub replayed_at: Option<DateTime<Utc>>,
    pub replay_mode: Option<String>,
}

#[derive(Debug, Clone, FromRow)]
pub struct RecoveryItemForDeadLetterRow {
    pub id: String,
    pub status: String,
    pub resolution_reason: Option<String>,
}

pub async fn get_recovery_case_for_update_tx(
    tx: &mut PgConnection,
    org_id: &str,
    id: &str,
) -> Result<Option<RecoveryCaseDetailRow>, sqlx::Error> {
    sqlx::query_as::<_, RecoveryCaseDetailRow>(
        r#"
        SELECT id, org_id, run_id, workflow_id, workflow_version_id, source,
               detector_id, source_node_id, detector_kind, action, message,
               details_json, state, revision, created_by, created_at, updated_at, resolved_at
        FROM recovery_cases
        WHERE org_id = $1 AND id = $2
        FOR UPDATE
        "#,
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(tx)
    .await
}

pub async fn get_recovery_case_artifact(
    pool: &PgPool,
    org_id: &str,
    case_id: &str,
    id: &str,
) -> Result<Option<RecoveryCaseArtifactRow>, sqlx::Error> {
    sqlx::query_as::<_, RecoveryCaseArtifactRow>(
        r#"
        SELECT id, case_id, kind, payload_json, payload_sha256, actor_kind, actor_id, created_at
        FROM recovery_case_artifacts
        WHERE org_id = $1 AND case_id = $2 AND id = $3
        "#,
    )
    .bind(org_id)
    .bind(case_id)
    .bind(id)
    .fetch_optional(pool)
    .await
}

pub async fn get_recovery_case_artifact_tx(
    tx: &mut PgConnection,
    org_id: &str,
    case_id: &str,
    id: &str,
) -> Result<Option<RecoveryCaseArtifactRow>, sqlx::Error> {
    sqlx::query_as::<_, RecoveryCaseArtifactRow>(
        r#"
        SELECT id, case_id, kind, payload_json, payload_sha256, actor_kind, actor_id, created_at
        FROM recovery_case_artifacts
        WHERE org_id = $1 AND case_id = $2 AND id = $3
        "#,
    )
    .bind(org_id)
    .bind(case_id)
    .bind(id)
    .fetch_optional(tx)
    .await
}

pub async fn get_latest_recovery_case_artifact_by_kind_tx(
    tx: &mut PgConnection,
    org_id: &str,
    case_id: &str,
    kind: &str,
) -> Result<Option<RecoveryCaseArtifactRow>, sqlx::Error> {
    sqlx::query_as::<_, RecoveryCaseArtifactRow>(
        r#"
        SELECT id, case_id, kind, payload_json, payload_sha256, actor_kind, actor_id, created_at
        FROM recovery_case_artifacts
        WHERE org_id = $1 AND case_id = $2 AND kind = $3
        ORDER BY created_at DESC, id DESC
        LIMIT 1
        "#,
    )
    .bind(org_id)
    .bind(case_id)
    .bind(kind)
    .fetch_optional(tx)
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn insert_recovery_case_artifact_tx(
    tx: &mut PgConnection,
    id: &str,
    org_id: &str,
    case_id: &str,
    kind: &str,
    payload_json: &str,
    payload_sha256: &str,
    actor_kind: &str,
    actor_id: Option<&str>,
    created_at: DateTime<Utc>,
) -> Result<RecoveryCaseArtifactRow, sqlx::Error> {
    sqlx::query_as::<_, RecoveryCaseArtifactRow>(
        r#"
        INSERT INTO recovery_case_artifacts
          (id, org_id, case_id, kind, payload_json, payload_sha256, actor_kind, actor_id, created_at)
        VALUES
          ($1, $2, $3, $4, $5::jsonb, $6, $7, $8, $9)
        ON CONFLICT (org_id, case_id, kind, payload_sha256)
        DO UPDATE SET id = recovery_case_artifacts.id
        RETURNING id, case_id, kind, payload_json, payload_sha256, actor_kind, actor_id, created_at
        "#,
    )
    .bind(id)
    .bind(org_id)
    .bind(case_id)
    .bind(kind)
    .bind(payload_json)
    .bind(payload_sha256)
    .bind(actor_kind)
    .bind(actor_id)
    .bind(created_at)
    .fetch_one(tx)
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn advance_recovery_case_state_at_revision_tx(
    tx: &mut PgConnection,
    org_id: &str,
    id: &str,
    from_state: &str,
    to_state: &str,
    expected_revision: i64,
    occurred_at: DateTime<Utc>,
    terminal: bool,
) -> Result<Option<RecoveryCaseDetailRow>, sqlx::Error> {
    sqlx::query_as::<_, RecoveryCaseDetailRow>(
        r#"
        UPDATE recovery_cases
        SET state = $1, revision = revision + 1,
            updated_at = $2,
            resolved_at = CASE WHEN $3 THEN $2 ELSE resolved_at END
        WHERE org_id = $4 AND id = $5
          AND state = $6 AND revision = $7
        RETURNING id, org_id, run_id, workflow_id, workflow_version_id, source,
                  detector_id, source_node_id, detector_kind, action, message,
                  details_json, state, revision, created_by, created_at, updated_at, resolved_at
        "#,
    )
    .bind(to_state)
    .bind(occurred_at)
    .bind(terminal)
    .bind(org_id)
    .bind(id)
    .bind(from_state)
    .bind(expected_revision)
    .fetch_optional(tx)
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn insert_recovery_case_transition_tx(
    tx: &mut PgConnection,
    id: &str,
    org_id: &str,
    case_id: &str,
    from_state: &str,
    to_state: &str,
    actor_kind: &str,
    actor_id: Option<&str>,
    evidence_json: &str,
    reason: Option<&str>,
    occurred_at: DateTime<Utc>,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        INSERT INTO recovery_case_transitions
          (id, org_id, case_id, from_state, to_state, actor_kind, actor_id, evidence_json, reason, occurred_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8::jsonb, $9, $10)
        ON CONFLICT (id) DO NOTHING
        "#,
    )
    .bind(id)
    .bind(org_id)
    .bind(case_id)
    .bind(from_state)
    .bind(to_state)
    .bind(actor_kind)
    .bind(actor_id)
    .bind(evidence_json)
    .bind(reason)
    .bind(occurred_at)
    .execute(tx)
    .await?;
    Ok(res.rows_affected())
}

pub async fn revoke_recovery_approval_grants_tx(
    tx: &mut PgConnection,
    org_id: &str,
    case_id: &str,
    revoked_at: DateTime<Utc>,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        UPDATE recovery_approval_grants
        SET revoked_at = $1
        WHERE org_id = $2 AND case_id = $3
          AND consumed_at IS NULL AND revoked_at IS NULL
        "#,
    )
    .bind(revoked_at)
    .bind(org_id)
    .bind(case_id)
    .execute(tx)
    .await?;
    Ok(res.rows_affected())
}

#[allow(clippy::too_many_arguments)]
pub async fn insert_recovery_approval_grant_tx(
    tx: &mut PgConnection,
    id: &str,
    org_id: &str,
    case_id: &str,
    candidate_artifact_id: &str,
    validation_artifact_id: &str,
    case_revision: i64,
    granted_by: &str,
    expires_at: DateTime<Utc>,
    created_at: DateTime<Utc>,
) -> Result<RecoveryApprovalGrantRow, sqlx::Error> {
    sqlx::query_as::<_, RecoveryApprovalGrantRow>(
        r#"
        INSERT INTO recovery_approval_grants
          (id, org_id, case_id, candidate_artifact_id, validation_artifact_id,
           case_revision, granted_by, expires_at, created_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
        RETURNING *
        "#,
    )
    .bind(id)
    .bind(org_id)
    .bind(case_id)
    .bind(candidate_artifact_id)
    .bind(validation_artifact_id)
    .bind(case_revision)
    .bind(granted_by)
    .bind(expires_at)
    .bind(created_at)
    .fetch_one(tx)
    .await
}

pub async fn find_active_recovery_approval_grant_tx(
    tx: &mut PgConnection,
    org_id: &str,
    case_id: &str,
    candidate_artifact_id: &str,
    validation_artifact_id: &str,
    case_revision: i64,
    now_at: DateTime<Utc>,
) -> Result<Option<RecoveryApprovalGrantRow>, sqlx::Error> {
    sqlx::query_as::<_, RecoveryApprovalGrantRow>(
        r#"
        SELECT grant_row.*
        FROM recovery_approval_grants grant_row
        JOIN recovery_cases case_row
          ON case_row.org_id = grant_row.org_id AND case_row.id = grant_row.case_id
        WHERE grant_row.org_id = $1
          AND grant_row.case_id = $2
          AND grant_row.candidate_artifact_id = $3
          AND grant_row.validation_artifact_id = $4
          AND grant_row.case_revision = $5
          AND case_row.revision = grant_row.case_revision
          AND grant_row.consumed_at IS NULL AND grant_row.revoked_at IS NULL
          AND grant_row.expires_at > $6
        ORDER BY grant_row.created_at DESC
        LIMIT 1
        "#,
    )
    .bind(org_id)
    .bind(case_id)
    .bind(candidate_artifact_id)
    .bind(validation_artifact_id)
    .bind(case_revision)
    .bind(now_at)
    .fetch_optional(tx)
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn consume_recovery_approval_grant_tx(
    tx: &mut PgConnection,
    id: &str,
    org_id: &str,
    case_id: &str,
    case_revision: i64,
    consumed_at: DateTime<Utc>,
    consumed_by: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        UPDATE recovery_approval_grants
        SET consumed_at = $1, consumed_by = $2
        WHERE id = $3 AND org_id = $4
          AND case_id = $5 AND case_revision = $6
          AND consumed_at IS NULL AND revoked_at IS NULL
          AND expires_at > $1
        "#,
    )
    .bind(consumed_at)
    .bind(consumed_by)
    .bind(id)
    .bind(org_id)
    .bind(case_id)
    .bind(case_revision)
    .execute(tx)
    .await?;
    Ok(res.rows_affected())
}

pub async fn list_agent_client_creators_tx(
    tx: &mut PgConnection,
    org_id: &str,
    ids: &[String],
) -> Result<Vec<AgentClientCreatorRow>, sqlx::Error> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_as::<_, AgentClientCreatorRow>(
        "SELECT id, created_by FROM agent_clients WHERE org_id = $1 AND id = ANY($2::text[])",
    )
    .bind(org_id)
    .bind(ids)
    .fetch_all(tx)
    .await
}

pub async fn count_similar_semantic_cases(
    pool: &PgPool,
    org_id: &str,
    detector_id: &str,
    exclude_case_id: &str,
    workflow_id: Option<&str>,
) -> Result<SimilarCasesCountsRow, sqlx::Error> {
    sqlx::query_as::<_, SimilarCasesCountsRow>(
        r#"
        SELECT
          count(*)::int AS total,
          count(*) FILTER (WHERE state = 'verified_recovered')::int AS recovered,
          count(*) FILTER (WHERE state = 'recurred')::int AS recurred,
          count(*) FILTER (WHERE state = 'accepted_loss')::int AS accepted_loss
        FROM recovery_cases
        WHERE org_id = $1 AND source = 'semantic_violation'
          AND detector_id = $2 AND id <> $3
          AND (($4::text IS NULL AND workflow_id IS NULL) OR workflow_id = $4::text)
        "#,
    )
    .bind(org_id)
    .bind(detector_id)
    .bind(exclude_case_id)
    .bind(workflow_id)
    .fetch_one(pool)
    .await
}

pub async fn lock_run_for_semantic_resolution_tx(
    tx: &mut PgConnection,
    run_id: &str,
    org_id: &str,
) -> Result<Option<LockedSemanticRunRow>, sqlx::Error> {
    sqlx::query_as::<_, LockedSemanticRunRow>(
        r#"
        SELECT id, org_id, status, input_json, replay_mode, semantic_violation_count
        FROM runs
        WHERE id = $1 AND org_id = $2
        FOR UPDATE
        "#,
    )
    .bind(run_id)
    .bind(org_id)
    .fetch_optional(tx)
    .await
}

pub async fn lock_run_nodes_for_semantic_resolution_tx(
    tx: &mut PgConnection,
    run_id: &str,
    org_id: &str,
) -> Result<Vec<RunNodeRow>, sqlx::Error> {
    sqlx::query_as::<_, RunNodeRow>(
        r#"
        SELECT node.id, node.run_id, node.node_id, node.status, node.state_json,
               node.attempts, node.started_at, node.finished_at, node.error_json
        FROM run_nodes node
        JOIN runs run ON run.id = node.run_id
        WHERE node.run_id = $1 AND run.org_id = $2
        ORDER BY node.id
        FOR UPDATE OF node
        "#,
    )
    .bind(run_id)
    .bind(org_id)
    .fetch_all(tx)
    .await
}

pub async fn list_run_nodes_for_validation(
    pool: &PgPool,
    run_id: &str,
) -> Result<Vec<RunNodeRow>, sqlx::Error> {
    sqlx::query_as::<_, RunNodeRow>(
        r#"
        SELECT id, run_id, node_id, status, state_json,
               attempts, started_at, finished_at, error_json
        FROM run_nodes
        WHERE run_id = $1
        ORDER BY id
        "#,
    )
    .bind(run_id)
    .fetch_all(pool)
    .await
}

pub async fn lock_open_semantic_recovery_cases_tx(
    tx: &mut PgConnection,
    org_id: &str,
    run_id: &str,
    source_node_id: &str,
) -> Result<Vec<RecoveryCaseDetailRow>, sqlx::Error> {
    sqlx::query_as::<_, RecoveryCaseDetailRow>(
        r#"
        SELECT id, org_id, run_id, workflow_id, workflow_version_id, source,
               detector_id, source_node_id, detector_kind, action, message,
               details_json, state, revision, created_by, created_at, updated_at, resolved_at
        FROM recovery_cases
        WHERE org_id = $1 AND run_id = $2 AND source_node_id = $3
          AND source = 'semantic_violation'
          AND state NOT IN ('verified_recovered', 'recurred', 'accepted_loss', 'abandoned')
        ORDER BY id
        FOR UPDATE
        "#,
    )
    .bind(org_id)
    .bind(run_id)
    .bind(source_node_id)
    .fetch_all(tx)
    .await
}

pub async fn lock_monitoring_semantic_recovery_cases_tx(
    tx: &mut PgConnection,
    org_id: &str,
    run_id: &str,
) -> Result<Vec<RecoveryCaseDetailRow>, sqlx::Error> {
    sqlx::query_as::<_, RecoveryCaseDetailRow>(
        r#"
        SELECT id, org_id, run_id, workflow_id, workflow_version_id, source,
               detector_id, source_node_id, detector_kind, action, message,
               details_json, state, revision, created_by, created_at, updated_at, resolved_at
        FROM recovery_cases
        WHERE org_id = $1 AND run_id = $2
          AND source = 'semantic_violation' AND state = 'monitoring'
        ORDER BY id
        FOR UPDATE
        "#,
    )
    .bind(org_id)
    .bind(run_id)
    .fetch_all(tx)
    .await
}

pub async fn replace_semantic_run_node_output_tx(
    tx: &mut PgConnection,
    state_json: &str,
    run_id: &str,
    node_id: &str,
    org_id: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        UPDATE run_nodes AS node
        SET state_json = $1::jsonb
        FROM runs AS run
        WHERE node.run_id = $2
          AND node.node_id = $3
          AND node.status = 'succeeded'
          AND run.id = node.run_id
          AND run.org_id = $4
        "#,
    )
    .bind(state_json)
    .bind(run_id)
    .bind(node_id)
    .bind(org_id)
    .execute(tx)
    .await?;
    Ok(res.rows_affected())
}

pub async fn count_blocking_semantic_recovery_cases_tx(
    tx: &mut PgConnection,
    org_id: &str,
    run_id: &str,
) -> Result<BlockingSemanticCasesRow, sqlx::Error> {
    sqlx::query_as::<_, BlockingSemanticCasesRow>(
        r#"
        SELECT count(*)::int AS total_open,
               count(*) FILTER (WHERE action = 'quarantine')::int AS open_quarantines
        FROM recovery_cases
        WHERE org_id = $1 AND run_id = $2
          AND source = 'semantic_violation'
          AND state NOT IN (
            'publishing', 'monitoring',
            'verified_recovered', 'recurred', 'accepted_loss', 'abandoned'
          )
        "#,
    )
    .bind(org_id)
    .bind(run_id)
    .fetch_one(tx)
    .await
}

pub async fn update_run_semantic_resolution_tx(
    tx: &mut PgConnection,
    resume: bool,
    outcome_status: &str,
    run_id: &str,
    org_id: &str,
    expected_status: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        UPDATE runs
        SET status = CASE WHEN $1 THEN 'running' ELSE status END,
            outcome_status = $2
        WHERE id = $3 AND org_id = $4
          AND status = $5
        "#,
    )
    .bind(resume)
    .bind(outcome_status)
    .bind(run_id)
    .bind(org_id)
    .bind(expected_status)
    .execute(tx)
    .await?;
    Ok(res.rows_affected())
}

pub async fn finalize_run_semantic_recovery_outcome_tx(
    tx: &mut PgConnection,
    run_id: &str,
    org_id: &str,
    terminal_success: bool,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        UPDATE runs
        SET outcome_status = CASE
          WHEN $3 THEN 'semantic_recovered'
          ELSE NULL
        END
        WHERE id = $1 AND org_id = $2
          AND status IN ('succeeded', 'failed', 'cancelled', 'timed_out')
          AND outcome_status = 'semantic_recovering'
        "#,
    )
    .bind(run_id)
    .bind(org_id)
    .bind(terminal_success)
    .execute(tx)
    .await?;
    Ok(res.rows_affected())
}

/* --------------------- Recovery Impact Bookkeeping ------------------------ */

pub async fn get_run_node_recovery_claim_tx(
    tx: &mut PgConnection,
    run_id: &str,
    node_id: &str,
) -> Result<Option<RunNodeRecoveryClaimRow>, sqlx::Error> {
    sqlx::query_as::<_, RunNodeRecoveryClaimRow>(
        r#"
        SELECT recovery_dead_letter_id, recovery_requested_by, recovery_claim_token,
               recovery_playbook_id, recovery_validation_run_id
        FROM run_nodes
        WHERE run_id = $1 AND node_id = $2
        "#,
    )
    .bind(run_id)
    .bind(node_id)
    .fetch_optional(tx)
    .await
}

pub async fn get_dead_letter_for_impact_tx(
    tx: &mut PgConnection,
    dead_letter_id: &str,
    run_id: &str,
    node_id: &str,
) -> Result<Option<DeadLetterForImpactRow>, sqlx::Error> {
    sqlx::query_as::<_, DeadLetterForImpactRow>(
        r#"
        SELECT d.org_id, d.created_at, d.replay_claimed_at, d.replayed_at, r.replay_mode
        FROM dead_letters d
        JOIN runs r ON r.id = d.run_id AND r.org_id = d.org_id
        WHERE d.id = $1 AND d.run_id = $2 AND d.node_id = $3
        "#,
    )
    .bind(dead_letter_id)
    .bind(run_id)
    .bind(node_id)
    .fetch_optional(tx)
    .await
}

pub async fn converge_dead_letter_replayed_tx(
    tx: &mut PgConnection,
    dead_letter_id: &str,
    org_id: &str,
    recovered_at: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE dead_letters SET status = 'replayed', replayed_at = $3 WHERE id = $1 AND org_id = $2 AND status = 'open'",
    )
    .bind(dead_letter_id)
    .bind(org_id)
    .bind(recovered_at)
    .execute(tx)
    .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn insert_recovery_impact_event_tx(
    tx: &mut PgConnection,
    dead_letter_id: &str,
    org_id: &str,
    run_id: &str,
    node_id: &str,
    user_id: Option<&str>,
    recovered_at: DateTime<Utc>,
    downtime_ended_ms: i64,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        INSERT INTO recovery_impact_events
          (dead_letter_id, org_id, run_id, node_id, user_id, recovered_at, downtime_ended_ms)
        VALUES ($1, $2, $3, $4, $5, $6, $7)
        ON CONFLICT (dead_letter_id) DO NOTHING
        "#,
    )
    .bind(dead_letter_id)
    .bind(org_id)
    .bind(run_id)
    .bind(node_id)
    .bind(user_id)
    .bind(recovered_at)
    .bind(downtime_ended_ms)
    .execute(tx)
    .await?;
    Ok(res.rows_affected())
}

pub async fn upsert_recovery_impact_rollup_tx(
    tx: &mut PgConnection,
    org_id: &str,
    downtime_ended_ms: i64,
    recovered_at: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        INSERT INTO recovery_impact_rollups
          (org_id, total_recovered, downtime_ended_ms, first_recovered_at, updated_at)
        VALUES ($1, 1, $2, $3, $3)
        ON CONFLICT (org_id) DO UPDATE SET
          total_recovered = recovery_impact_rollups.total_recovered + 1,
          downtime_ended_ms = recovery_impact_rollups.downtime_ended_ms + EXCLUDED.downtime_ended_ms,
          first_recovered_at = LEAST(COALESCE(recovery_impact_rollups.first_recovered_at, EXCLUDED.first_recovered_at), EXCLUDED.first_recovered_at),
          updated_at = GREATEST(recovery_impact_rollups.updated_at, EXCLUDED.updated_at)
        "#,
    )
    .bind(org_id)
    .bind(downtime_ended_ms)
    .bind(recovered_at)
    .execute(tx)
    .await?;
    Ok(())
}

pub async fn find_recovery_item_for_dead_letter_tx(
    tx: &mut PgConnection,
    org_id: &str,
    dead_letter_id: &str,
) -> Result<Option<RecoveryItemForDeadLetterRow>, sqlx::Error> {
    sqlx::query_as::<_, RecoveryItemForDeadLetterRow>(
        r#"
        SELECT id, status, resolution_reason
        FROM recovery_items
        WHERE org_id = $1 AND dead_letter_id = $2
        FOR UPDATE
        "#,
    )
    .bind(org_id)
    .bind(dead_letter_id)
    .fetch_optional(tx)
    .await
}

pub async fn resolve_recovery_item_from_terminal_tx(
    tx: &mut PgConnection,
    org_id: &str,
    id: &str,
    actor: &str,
    recovered_at: DateTime<Utc>,
    first_action_at: DateTime<Utc>,
    from_status: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        UPDATE recovery_items
        SET status = 'resolved', resolution_reason = 'sandbox_replay_succeeded',
            resolved_by = $3, resolved_at = $4,
            first_action_at = COALESCE(first_action_at, $5),
            updated_at = $4
        WHERE org_id = $1 AND id = $2 AND status = $6
        "#,
    )
    .bind(org_id)
    .bind(id)
    .bind(actor)
    .bind(recovered_at)
    .bind(first_action_at)
    .bind(from_status)
    .execute(tx)
    .await?;
    Ok(res.rows_affected())
}

pub async fn record_playbook_applied_tx(
    tx: &mut PgConnection,
    org_id: &str,
    playbook_id: &str,
    validation_run_id: &str,
    actor: Option<&str>,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        WITH claimed AS (
          UPDATE runs SET recovery_playbook_applied_recorded_at = now()
          WHERE org_id = $1 AND id = $3
            AND replay_mode = 'validation' AND recovery_playbook_applied_recorded_at IS NULL
            AND EXISTS (
              SELECT 1 FROM recovery_playbooks p
              WHERE p.org_id = $1 AND p.id = $2 AND p.status = 'active'
            )
          RETURNING 1
        )
        UPDATE recovery_playbooks
        SET successful_uses = successful_uses + 1,
            last_applied_validation_run_id = $3,
            updated_at = now(), updated_by = $4
        WHERE recovery_playbooks.org_id = $1 AND recovery_playbooks.id = $2
          AND recovery_playbooks.status = 'active'
          AND EXISTS (SELECT 1 FROM claimed)
        "#,
    )
    .bind(org_id)
    .bind(playbook_id)
    .bind(validation_run_id)
    .bind(actor)
    .execute(tx)
    .await?;
    Ok(res.rows_affected())
}
