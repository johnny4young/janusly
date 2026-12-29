use chrono::{DateTime, Utc};
use serde_json::json;
use serde_json::value::RawValue;
use sqlx::types::Json;
use sqlx::{FromRow, PgPool};

use crate::credentials::{insert_audit_log_row_tx, NewAuditLog};
use crate::ops_rollout::WorkflowRecoveryQualificationRow;
use crate::recovery_extra::RecoveryPlaybookRow;

/* --------------------- Replay Campaigns ----------------------------------- */

#[derive(Debug, Clone, FromRow)]
pub struct ReplayCampaignDeadLetterRow {
    pub id: String,
    pub run_id: String,
    pub node_id: String,
    pub status: String,
    pub error_json: Option<Json<Box<RawValue>>>,
    pub node_json: Option<Json<Box<RawValue>>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct ReplayCampaignWorkflowSnapshotRow {
    pub run_ids: Vec<String>,
    pub workflow: Json<Box<RawValue>>,
}

pub async fn list_replay_campaign_dead_letters(
    pool: &PgPool,
    org_id: &str,
    ids: &[String],
) -> Result<Vec<ReplayCampaignDeadLetterRow>, sqlx::Error> {
    sqlx::query_as::<_, ReplayCampaignDeadLetterRow>(
        r#"
        SELECT id, run_id, node_id, status, error_json, node_json
        FROM dead_letters
        WHERE org_id = $1 AND id = ANY($2::text[])
        "#,
    )
    .bind(org_id)
    .bind(ids)
    .fetch_all(pool)
    .await
}

pub async fn list_replay_campaign_workflow_snapshots(
    pool: &PgPool,
    org_id: &str,
    run_ids: &[String],
    max_snapshots: i32,
) -> Result<Vec<ReplayCampaignWorkflowSnapshotRow>, sqlx::Error> {
    sqlx::query_as::<_, ReplayCampaignWorkflowSnapshotRow>(
        r#"
        SELECT array_agg(id ORDER BY id)::text[] AS run_ids, (input_json -> 'workflow')::jsonb AS workflow
        FROM runs
        WHERE org_id = $1 AND id = ANY($2::text[])
          AND input_json -> 'workflow' IS NOT NULL
        GROUP BY input_json -> 'workflow'
        ORDER BY min(id)
        LIMIT $3
        "#,
    )
    .bind(org_id)
    .bind(run_ids)
    .bind(max_snapshots)
    .fetch_all(pool)
    .await
}

pub async fn run_node_superseded_by_rerun(
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
    node_id: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar::<_, bool>(
        r#"
        WITH RECURSIVE up AS (
          SELECT r.id, r.parent_run_id, r.parent_link_kind FROM runs r
          WHERE r.org_id = $1 AND r.id = $2
          UNION
          SELECT p.id, p.parent_run_id, p.parent_link_kind FROM runs p JOIN up ON p.id = up.parent_run_id
          WHERE up.parent_link_kind = 'rerun' AND p.org_id = $1
        ), lineage AS (
          SELECT up.id FROM up
          UNION
          SELECT c.id FROM runs c JOIN lineage l ON c.parent_run_id = l.id
          WHERE c.parent_link_kind = 'rerun' AND c.org_id = $1
        )
        SELECT EXISTS (
          SELECT 1 FROM lineage l JOIN runs c ON c.id = l.id JOIN run_nodes n ON n.run_id = c.id
          WHERE c.id <> $2 AND n.node_id = $3
            AND (n.status = 'succeeded'
              OR (c.created_at >= (SELECT s.created_at FROM runs s WHERE s.id = $2)
                  AND (n.attempts > 0 OR n.status IN ('pending', 'queued', 'running', 'waiting'))))
        )
        "#,
    )
    .bind(org_id)
    .bind(run_id)
    .bind(node_id)
    .fetch_one(pool)
    .await
}

pub struct NewReplayCampaignItem<'a> {
    pub id: String,
    pub dead_letter_id: &'a str,
    pub position: i32,
}

#[allow(clippy::too_many_arguments)]
pub async fn create_replay_campaign_tx(
    pool: &PgPool,
    campaign_id: &str,
    org_id: &str,
    name: &str,
    cluster_signature: &str,
    filter_json: &str,
    pacing_ms: i32,
    created_by: &str,
    items: &[NewReplayCampaignItem<'_>],
) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query(
        r#"
        INSERT INTO replay_campaigns (id, org_id, name, cluster_signature, filter_json,
                                      pacing_ms, total_count, created_by)
        VALUES ($1, $2, $3, $4, $5::jsonb, $6, $7, $8)
        "#,
    )
    .bind(campaign_id)
    .bind(org_id)
    .bind(name)
    .bind(cluster_signature)
    .bind(filter_json)
    .bind(pacing_ms)
    .bind(items.len() as i32)
    .bind(created_by)
    .execute(&mut *tx)
    .await?;

    for item in items {
        sqlx::query(
            r#"
            INSERT INTO replay_campaign_items (id, org_id, campaign_id, dead_letter_id, position)
            VALUES ($1, $2, $3, $4, $5)
            "#,
        )
        .bind(&item.id)
        .bind(org_id)
        .bind(campaign_id)
        .bind(item.dead_letter_id)
        .bind(item.position)
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;
    Ok(())
}

/* --------------------- Recovery Playbooks Mutations ----------------------- */

#[derive(Debug, Clone, FromRow)]
pub struct DeadLetterFullRow {
    pub id: String,
    pub run_id: String,
    pub node_id: String,
    pub status: String,
    pub replayed_at: Option<DateTime<Utc>>,
    pub workflow_json: Option<Json<Box<RawValue>>>,
    pub node_json: Option<Json<Box<RawValue>>>,
    pub error_json: Option<Json<Box<RawValue>>>,
}

pub async fn get_dead_letter_full(
    pool: &PgPool,
    org_id: &str,
    id: &str,
) -> Result<Option<DeadLetterFullRow>, sqlx::Error> {
    sqlx::query_as::<_, DeadLetterFullRow>(
        r#"
        SELECT id, run_id, node_id, status, replayed_at, workflow_json, node_json, error_json
        FROM dead_letters
        WHERE id = $1 AND org_id = $2
        "#,
    )
    .bind(id)
    .bind(org_id)
    .fetch_optional(pool)
    .await
}

#[derive(Debug, Clone, FromRow)]
pub struct WorkflowVersionSnapshotForPlaybook {
    pub id: String,
    pub workflow_id: String,
    pub dag_json: Json<Box<RawValue>>,
    pub created_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct AcceptedRecoveryFeedbackRow {
    pub id: String,
    pub workflow_id: String,
    pub approach_label: String,
    pub suggestion_mode: String,
    pub created_at: Option<DateTime<Utc>>,
}

pub async fn get_workflow_version_by_id(
    pool: &PgPool,
    id: &str,
    org_id: &str,
    workflow_id: &str,
) -> Result<Option<WorkflowVersionSnapshotForPlaybook>, sqlx::Error> {
    sqlx::query_as::<_, WorkflowVersionSnapshotForPlaybook>(
        r#"
        SELECT id, workflow_id, dag_json, created_at
        FROM workflow_versions
        WHERE id = $1 AND org_id = $2 AND workflow_id = $3
        "#,
    )
    .bind(id)
    .bind(org_id)
    .bind(workflow_id)
    .fetch_optional(pool)
    .await
}

pub async fn find_latest_accepted_recovery_feedback(
    pool: &PgPool,
    org_id: &str,
    dead_letter_id: &str,
) -> Result<Option<AcceptedRecoveryFeedbackRow>, sqlx::Error> {
    sqlx::query_as::<_, AcceptedRecoveryFeedbackRow>(
        r#"
        SELECT id, workflow_id, approach_label, suggestion_mode, created_at
        FROM recovery_feedback
        WHERE org_id = $1 AND dead_letter_id = $2 AND accepted = true
        ORDER BY created_at DESC
        LIMIT 1
        "#,
    )
    .bind(org_id)
    .bind(dead_letter_id)
    .fetch_optional(pool)
    .await
}

pub async fn recovery_impact_exists(
    pool: &PgPool,
    org_id: &str,
    dead_letter_id: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar::<_, bool>(
        r#"
        SELECT EXISTS (
          SELECT 1 FROM recovery_impact_events
          WHERE org_id = $1 AND dead_letter_id = $2
        )::boolean
        "#,
    )
    .bind(org_id)
    .bind(dead_letter_id)
    .fetch_one(pool)
    .await
}

pub struct PlaybookDraftParams<'a> {
    pub org_id: &'a str,
    pub workflow_id: &'a str,
    pub signature: &'a str,
    pub title: &'a str,
    pub instructions_markdown: &'a str,
    pub evidence_requirements_json: &'a str,
    pub source_workflow_version_id: &'a str,
    pub approach_label: &'a str,
    pub validation_run_id: &'a str,
    pub actor: Option<&'a str>,
}

async fn find_playbook_by_source_version(
    pool: &PgPool,
    org_id: &str,
    source_workflow_version_id: &str,
) -> Result<Option<RecoveryPlaybookRow>, sqlx::Error> {
    sqlx::query_as::<_, RecoveryPlaybookRow>(
        r#"
        SELECT id, org_id, workflow_id, signature, version, status, title,
               instructions_markdown, source_workflow_version_id, approach_label,
               successful_uses, regressions, last_validated_at, activated_at,
               retired_at, created_at, updated_at
        FROM recovery_playbooks
        WHERE org_id = $1 AND source_workflow_version_id = $2
        "#,
    )
    .bind(org_id)
    .bind(source_workflow_version_id)
    .fetch_optional(pool)
    .await
}

pub async fn create_playbook_draft<F>(
    pool: &PgPool,
    params: &PlaybookDraftParams<'_>,
    mut new_id: F,
) -> Result<(RecoveryPlaybookRow, bool), sqlx::Error>
where
    F: FnMut() -> String,
{
    if let Some(existing) =
        find_playbook_by_source_version(pool, params.org_id, params.source_workflow_version_id)
            .await?
    {
        return Ok((existing, false));
    }

    let wf_id = (!params.workflow_id.is_empty()).then_some(params.workflow_id);
    let val_run_id = (!params.validation_run_id.is_empty()).then_some(params.validation_run_id);

    for _ in 0..3 {
        let max_ver = sqlx::query_scalar::<_, i32>(
            r#"
            SELECT COALESCE(max(version), 0)::int FROM recovery_playbooks
            WHERE org_id = $1 AND signature = $2
            "#,
        )
        .bind(params.org_id)
        .bind(params.signature)
        .fetch_one(pool)
        .await?;

        let id = new_id();
        let inserted = sqlx::query(
            r#"
            INSERT INTO recovery_playbooks (id, org_id, workflow_id, signature, version, status, title,
              instructions_markdown, evidence_requirements_json, source_workflow_version_id, approach_label,
              last_validated_at, last_validation_run_id, created_by, updated_by)
            VALUES ($1, $2, $3, $4, $5, 'draft', $6, $7, $8::jsonb, $9, $10, now(), $11, $12, $12)
            "#,
        )
        .bind(&id)
        .bind(params.org_id)
        .bind(wf_id)
        .bind(params.signature)
        .bind(max_ver + 1)
        .bind(params.title)
        .bind(params.instructions_markdown)
        .bind(params.evidence_requirements_json)
        .bind(params.source_workflow_version_id)
        .bind(params.approach_label)
        .bind(val_run_id)
        .bind(params.actor)
        .execute(pool)
        .await;

        match inserted {
            Ok(_) => {
                let created = sqlx::query_as::<_, RecoveryPlaybookRow>(
                    r#"
                    SELECT id, org_id, workflow_id, signature, version, status, title,
                           instructions_markdown, source_workflow_version_id, approach_label,
                           successful_uses, regressions, last_validated_at, activated_at,
                           retired_at, created_at, updated_at
                    FROM recovery_playbooks
                    WHERE org_id = $1 AND id = $2
                    "#,
                )
                .bind(params.org_id)
                .bind(&id)
                .fetch_one(pool)
                .await?;
                return Ok((created, true));
            }
            Err(sqlx::Error::Database(db_err)) if db_err.code().as_deref() == Some("23505") => {
                if let Some(dup) = find_playbook_by_source_version(
                    pool,
                    params.org_id,
                    params.source_workflow_version_id,
                )
                .await?
                {
                    return Ok((dup, false));
                }
            }
            Err(err) => return Err(err),
        }
    }

    Err(sqlx::Error::RowNotFound)
}

#[allow(clippy::too_many_arguments)]
pub async fn record_playbook_validation_outcome(
    pool: &PgPool,
    org_id: &str,
    playbook_id: &str,
    validation_run_id: &str,
    succeeded: bool,
    actor: Option<&str>,
    audit_id: &str,
) -> Result<(RecoveryPlaybookRow, bool), sqlx::Error> {
    let mut tx = pool.begin().await?;
    let query = if succeeded {
        r#"
        WITH claimed AS (
          UPDATE runs SET recovery_playbook_validation_recorded_at = now()
          WHERE org_id = $1 AND id = $3
            AND replay_mode = 'validation' AND recovery_playbook_validation_recorded_at IS NULL
            AND EXISTS (
              SELECT 1 FROM recovery_playbooks p
              WHERE p.org_id = $1 AND p.id = $2
            )
          RETURNING 1
        )
        UPDATE recovery_playbooks
        SET last_validated_at = now(), last_validation_run_id = $3,
            updated_at = now(), updated_by = $4
        WHERE recovery_playbooks.org_id = $1 AND recovery_playbooks.id = $2
          AND EXISTS (SELECT 1 FROM claimed)
        "#
    } else {
        r#"
        WITH claimed AS (
          UPDATE runs SET recovery_playbook_validation_recorded_at = now()
          WHERE org_id = $1 AND id = $3
            AND replay_mode = 'validation' AND recovery_playbook_validation_recorded_at IS NULL
            AND EXISTS (
              SELECT 1 FROM recovery_playbooks p
              WHERE p.org_id = $1 AND p.id = $2
            )
          RETURNING 1
        )
        UPDATE recovery_playbooks
        SET status = 'retired', retired_at = now(), regressions = regressions + 1,
            last_validation_run_id = $3, updated_at = now(), updated_by = $4
        WHERE recovery_playbooks.org_id = $1 AND recovery_playbooks.id = $2
          AND EXISTS (SELECT 1 FROM claimed)
        "#
    };

    let affected = sqlx::query(query)
        .bind(org_id)
        .bind(playbook_id)
        .bind(validation_run_id)
        .bind(actor)
        .execute(&mut *tx)
        .await?
        .rows_affected();

    let recorded = affected > 0;
    if recorded {
        let action = if succeeded {
            "recovery.playbook.validated"
        } else {
            "recovery.playbook.regressed"
        };
        let meta = json!({ "validationRunId": validation_run_id });
        insert_audit_log_row_tx(
            &mut tx,
            NewAuditLog {
                id: audit_id,
                org_id,
                user_id: actor,
                action,
                target_type: Some("recovery_playbook"),
                target_id: Some(playbook_id),
                metadata: &meta,
            },
        )
        .await?;
    }

    let playbook = sqlx::query_as::<_, RecoveryPlaybookRow>(
        r#"
        SELECT id, org_id, workflow_id, signature, version, status, title,
               instructions_markdown, source_workflow_version_id, approach_label,
               successful_uses, regressions, last_validated_at, activated_at,
               retired_at, created_at, updated_at
        FROM recovery_playbooks
        WHERE org_id = $1 AND id = $2
        "#,
    )
    .bind(org_id)
    .bind(playbook_id)
    .fetch_one(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok((playbook, recorded))
}

#[allow(clippy::too_many_arguments)]
pub async fn record_playbook_applied(
    pool: &PgPool,
    org_id: &str,
    playbook_id: &str,
    validation_run_id: &str,
    dead_letter_id: &str,
    actor: Option<&str>,
    audit_id: &str,
) -> Result<(RecoveryPlaybookRow, bool), sqlx::Error> {
    let mut tx = pool.begin().await?;
    let affected = sqlx::query(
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
    .execute(&mut *tx)
    .await?
    .rows_affected();

    let recorded = affected > 0;
    if recorded {
        let meta = json!({
            "deadLetterId": dead_letter_id,
            "validationRunId": validation_run_id,
        });
        insert_audit_log_row_tx(
            &mut tx,
            NewAuditLog {
                id: audit_id,
                org_id,
                user_id: actor,
                action: "recovery.playbook.applied",
                target_type: Some("recovery_playbook"),
                target_id: Some(playbook_id),
                metadata: &meta,
            },
        )
        .await?;
    }

    let playbook = sqlx::query_as::<_, RecoveryPlaybookRow>(
        r#"
        SELECT id, org_id, workflow_id, signature, version, status, title,
               instructions_markdown, source_workflow_version_id, approach_label,
               successful_uses, regressions, last_validated_at, activated_at,
               retired_at, created_at, updated_at
        FROM recovery_playbooks
        WHERE org_id = $1 AND id = $2
        "#,
    )
    .bind(org_id)
    .bind(playbook_id)
    .fetch_one(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok((playbook, recorded))
}

/* --------------------- Qualification Upsert ------------------------------- */

#[allow(clippy::too_many_arguments)]
pub async fn upsert_workflow_recovery_qualification(
    pool: &PgPool,
    id: &str,
    org_id: &str,
    workflow_id: &str,
    baseline_version_id: &str,
    candidate_version_id: &str,
    dataset_version: &str,
    dataset_digest: &str,
    mode: &str,
    status: &str,
    summary_json: &str,
    created_by: &str,
) -> Result<WorkflowRecoveryQualificationRow, sqlx::Error> {
    sqlx::query_as::<_, WorkflowRecoveryQualificationRow>(
        r#"
        INSERT INTO workflow_recovery_qualifications (id, org_id, workflow_id, baseline_version_id,
          candidate_version_id, dataset_version, dataset_digest, mode, status, summary_json, created_by)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10::jsonb, $11)
        ON CONFLICT (org_id, workflow_id, baseline_version_id, candidate_version_id, dataset_version, dataset_digest)
        DO UPDATE SET mode = EXCLUDED.mode, status = EXCLUDED.status,
          summary_json = EXCLUDED.summary_json, created_at = now()
        RETURNING *
        "#,
    )
    .bind(id)
    .bind(org_id)
    .bind(workflow_id)
    .bind(baseline_version_id)
    .bind(candidate_version_id)
    .bind(dataset_version)
    .bind(dataset_digest)
    .bind(mode)
    .bind(status)
    .bind(summary_json)
    .bind(created_by)
    .fetch_one(pool)
    .await
}

/* --------------------- Auto-Healing Reads --------------------------------- */

#[derive(Debug, Clone, FromRow)]
pub struct AutoHealingRunRow {
    pub id: String,
    pub org_id: String,
    pub dead_letter_id: String,
    pub signature: String,
    pub status: String,
    pub proposed_patch_json: Option<Json<Box<RawValue>>>,
    pub approach_label: Option<String>,
    pub confidence: Option<i32>,
    pub validation_run_id: Option<String>,
    pub validation_evidence_level: Option<String>,
    pub loop_attempt_count: i32,
    pub metadata: Option<Json<Box<RawValue>>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct AutoHealingAutonomyFactRow {
    pub auto_healing_id: String,
    pub context_found: bool,
    pub workflow_json: Json<Box<RawValue>>,
    pub node_id: String,
    pub error_json: Json<Box<RawValue>>,
    pub prior_verified_recoveries: i64,
}

pub async fn list_pending_auto_healing_runs(
    pool: &PgPool,
    org_id: &str,
    limit: i32,
) -> Result<Vec<AutoHealingRunRow>, sqlx::Error> {
    sqlx::query_as::<_, AutoHealingRunRow>(
        r#"
        SELECT id, org_id, dead_letter_id, signature, status, proposed_patch_json,
               approach_label, confidence, validation_run_id, validation_evidence_level,
               loop_attempt_count, metadata, created_at, updated_at
        FROM auto_healing_runs
        WHERE org_id = $1 AND status = 'validated'
        ORDER BY created_at DESC
        LIMIT $2
        "#,
    )
    .bind(org_id)
    .bind(limit)
    .fetch_all(pool)
    .await
}

pub async fn get_auto_healing_run(
    pool: &PgPool,
    org_id: &str,
    id: &str,
) -> Result<Option<AutoHealingRunRow>, sqlx::Error> {
    sqlx::query_as::<_, AutoHealingRunRow>(
        r#"
        SELECT id, org_id, dead_letter_id, signature, status, proposed_patch_json,
               approach_label, confidence, validation_run_id, validation_evidence_level,
               loop_attempt_count, metadata, created_at, updated_at
        FROM auto_healing_runs
        WHERE org_id = $1 AND id = $2
        "#,
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(pool)
    .await
}

pub async fn list_auto_healing_autonomy_facts(
    pool: &PgPool,
    org_id: &str,
    ids: &[String],
) -> Result<Vec<AutoHealingAutonomyFactRow>, sqlx::Error> {
    sqlx::query_as::<_, AutoHealingAutonomyFactRow>(
        r#"
        WITH selected AS (
          SELECT id, dead_letter_id, signature
          FROM auto_healing_runs
          WHERE org_id = $1
            AND id = ANY($2::text[])
        ), verified AS (
          SELECT ahr.signature,
                 count(DISTINCT rie.dead_letter_id)::bigint AS prior_verified_recoveries
          FROM auto_healing_runs ahr
          JOIN recovery_impact_events rie
            ON rie.org_id = ahr.org_id
           AND rie.dead_letter_id = ahr.dead_letter_id
          WHERE ahr.org_id = $1
            AND ahr.status = 'applied'
            AND ahr.signature IN (SELECT signature FROM selected)
          GROUP BY ahr.signature
        )
        SELECT selected.id AS auto_healing_id,
               (dl.id IS NOT NULL)::boolean AS context_found,
               COALESCE(dl.workflow_json, '{}'::jsonb)::jsonb AS workflow_json,
               COALESCE(dl.node_id, '')::text AS node_id,
               COALESCE(dl.error_json, '{}'::jsonb)::jsonb AS error_json,
               COALESCE(verified.prior_verified_recoveries, 0)::bigint AS prior_verified_recoveries
        FROM selected
        LEFT JOIN dead_letters dl
          ON dl.org_id = $1
         AND dl.id = selected.dead_letter_id
        LEFT JOIN verified ON verified.signature = selected.signature
        ORDER BY selected.id
        LIMIT 200
        "#,
    )
    .bind(org_id)
    .bind(ids)
    .fetch_all(pool)
    .await
}
