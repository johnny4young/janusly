use chrono::{DateTime, Utc};
use serde_json::json;
use serde_json::value::RawValue;
use sqlx::types::Json;
use sqlx::{FromRow, PgPool};

use crate::credentials::{NewAuditLog, insert_audit_log_row_tx};

/* ---------------------------- Rollout Rows -------------------------------- */

#[derive(Debug, Clone, FromRow)]
pub struct WorkflowRolloutRow {
    pub id: String,
    pub org_id: String,
    pub workflow_id: String,
    pub baseline_version_id: String,
    pub canary_version_id: String,
    pub traffic_percent: i32,
    pub minimum_sample_size: i32,
    pub minimum_success_rate_percent: i32,
    pub status: String,
    pub baseline_succeeded: i32,
    pub baseline_failed: i32,
    pub canary_succeeded: i32,
    pub canary_failed: i32,
    pub rolled_back_reason: Option<String>,
    pub decision_reason: Option<String>,
    pub created_by: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub ended_at: Option<DateTime<Utc>>,
    pub last_outcome_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct WorkflowRolloutVersionRow {
    pub id: String,
    pub version: i32,
    pub dag_json: Json<Box<RawValue>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct WorkflowRecoveryQualificationRow {
    pub id: String,
    pub org_id: String,
    pub workflow_id: String,
    pub baseline_version_id: String,
    pub candidate_version_id: String,
    pub dataset_version: String,
    pub dataset_digest: String,
    pub mode: String,
    pub status: String,
    pub summary_json: Json<Box<RawValue>>,
    pub created_by: Option<String>,
    pub created_at: DateTime<Utc>,
}

pub async fn get_latest_workflow_rollout_row(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
) -> Result<Option<WorkflowRolloutRow>, sqlx::Error> {
    sqlx::query_as::<_, WorkflowRolloutRow>(
        r#"
        SELECT wr.* FROM workflow_rollouts wr
        JOIN workflows w ON w.id = wr.workflow_id AND w.org_id = wr.org_id
        WHERE wr.org_id = $1 AND wr.workflow_id = $2 AND w.deleted_at IS NULL
        ORDER BY CASE WHEN wr.status = 'active' THEN 0 ELSE 1 END, wr.created_at DESC, wr.id DESC
        LIMIT 1
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_optional(pool)
    .await
}

pub async fn list_workflow_versions_for_rollout(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
) -> Result<Vec<WorkflowRolloutVersionRow>, sqlx::Error> {
    sqlx::query_as::<_, WorkflowRolloutVersionRow>(
        r#"
        SELECT id, version, dag_json FROM workflow_versions
        WHERE org_id = $1 AND workflow_id = $2 ORDER BY version DESC LIMIT 200
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_all(pool)
    .await
}

pub async fn find_workflow_recovery_qualification(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
    baseline_version_id: &str,
    candidate_version_id: &str,
    dataset_version: &str,
) -> Result<Option<WorkflowRecoveryQualificationRow>, sqlx::Error> {
    sqlx::query_as::<_, WorkflowRecoveryQualificationRow>(
        r#"
        SELECT * FROM workflow_recovery_qualifications
        WHERE org_id = $1 AND workflow_id = $2 AND baseline_version_id = $3
          AND candidate_version_id = $4 AND dataset_version = $5
        ORDER BY created_at DESC, id DESC LIMIT 1
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .bind(baseline_version_id)
    .bind(candidate_version_id)
    .bind(dataset_version)
    .fetch_optional(pool)
    .await
}

/* --------------------- Rollout Outcome Repair & Auto-Rollback ------------- */

#[derive(Debug, FromRow)]
struct RunForOutcomeRow {
    org_id: String,
    status: String,
    replay_mode: Option<String>,
    workflow_rollout_id: Option<String>,
    workflow_rollout_variant: Option<String>,
    workflow_version_id: String,
}

pub async fn record_workflow_rollout_outcome<F>(
    pool: &PgPool,
    run_id: &str,
    new_audit_id: F,
) -> Result<&'static str, sqlx::Error>
where
    F: FnOnce() -> String,
{
    let mut tx = pool.begin().await?;
    let run = sqlx::query_as::<_, RunForOutcomeRow>(
        r#"
        SELECT org_id, status, replay_mode, workflow_rollout_id, workflow_rollout_variant, workflow_version_id
        FROM runs WHERE id = $1
        "#,
    )
    .bind(run_id)
    .fetch_optional(&mut *tx)
    .await?;

    let Some(run) = run else {
        return Ok("ignored");
    };
    let (Some(rollout_id), Some(variant)) = (run.workflow_rollout_id, run.workflow_rollout_variant)
    else {
        return Ok("ignored");
    };
    if run.replay_mode.is_some()
        || !matches!(run.status.as_str(), "succeeded" | "failed" | "cancelled")
    {
        return Ok("ignored");
    }

    let rollout = sqlx::query_as::<_, WorkflowRolloutRow>(
        "SELECT * FROM workflow_rollouts WHERE id = $1 AND org_id = $2 AND status = 'active'",
    )
    .bind(&rollout_id)
    .bind(&run.org_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(rollout) = rollout else {
        return Ok("ignored");
    };

    let expected_version = if variant == "canary" {
        &rollout.canary_version_id
    } else {
        &rollout.baseline_version_id
    };
    if &run.workflow_version_id != expected_version {
        return Ok("ignored");
    }

    let inserted = sqlx::query(
        r#"
        INSERT INTO workflow_rollout_outcomes (run_id, org_id, rollout_id, workflow_id, variant, status)
        VALUES ($1, $2, $3, $4, $5, $6)
        ON CONFLICT (run_id) DO NOTHING
        "#,
    )
    .bind(run_id)
    .bind(&run.org_id)
    .bind(&rollout.id)
    .bind(&rollout.workflow_id)
    .bind(&variant)
    .bind(&run.status)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if inserted == 0 {
        return Ok("duplicate");
    }

    let (b_succ, b_fail, c_succ, c_fail) = if run.status == "cancelled" {
        (0, 0, 0, 0)
    } else if variant == "canary" && run.status == "succeeded" {
        (0, 0, 1, 0)
    } else if variant == "canary" {
        (0, 0, 0, 1)
    } else if run.status == "succeeded" {
        (1, 0, 0, 0)
    } else {
        (0, 1, 0, 0)
    };

    let updated = sqlx::query_as::<_, WorkflowRolloutRow>(
        r#"
        UPDATE workflow_rollouts SET
          baseline_succeeded = baseline_succeeded + $2,
          baseline_failed = baseline_failed + $3,
          canary_succeeded = canary_succeeded + $4,
          canary_failed = canary_failed + $5,
          last_outcome_at = now(), updated_at = now()
        WHERE id = $1 AND status = 'active'
        RETURNING *
        "#,
    )
    .bind(&rollout.id)
    .bind(b_succ)
    .bind(b_fail)
    .bind(c_succ)
    .bind(c_fail)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(updated) = updated else {
        return Ok("ignored");
    };

    let sample = updated.canary_succeeded + updated.canary_failed;
    let meets_rate = sample > 0
        && i64::from(updated.canary_succeeded) * 100
            >= i64::from(updated.minimum_success_rate_percent) * i64::from(sample);
    let should_rollback = variant == "canary"
        && run.status != "cancelled"
        && sample >= updated.minimum_sample_size
        && !meets_rate;

    if should_rollback {
        let reason = "canary_success_rate_breach";
        let rolled_back = sqlx::query_as::<_, WorkflowRolloutRow>(
            r#"
            UPDATE workflow_rollouts
            SET status = 'rolled_back',
                rolled_back_reason = NULLIF(TRIM($2::text), ''),
                decision_reason = NULLIF(TRIM($2::text), ''),
                ended_at = now(), updated_at = now()
            WHERE id = $1 AND status = 'active'
            RETURNING *
            "#,
        )
        .bind(&rollout.id)
        .bind(reason)
        .fetch_optional(&mut *tx)
        .await?;

        if let Some(rb) = rolled_back {
            let observed = ((i64::from(updated.canary_succeeded) * 100) as f64) / f64::from(sample);
            let audit_id = new_audit_id();
            let meta = json!({
                "workflowId": rb.workflow_id,
                "baselineVersionId": rb.baseline_version_id,
                "canaryVersionId": rb.canary_version_id,
                "canarySucceeded": rb.canary_succeeded,
                "canaryFailed": rb.canary_failed,
                "minimumSampleSize": rb.minimum_sample_size,
                "minimumSuccessRatePercent": rb.minimum_success_rate_percent,
                "observedSuccessRatePercent": observed,
                "reason": reason,
            });
            insert_audit_log_row_tx(
                &mut tx,
                NewAuditLog {
                    id: &audit_id,
                    org_id: &rb.org_id,
                    user_id: Some("rollout-guardrail"),
                    action: "workflow.rollout.auto_rolled_back",
                    target_type: Some("workflow_rollout"),
                    target_id: Some(&rb.id),
                    metadata: &meta,
                },
            )
            .await?;
        }
    }

    tx.commit().await?;
    Ok("recorded")
}

pub async fn repair_workflow_rollout_outcomes<F>(
    pool: &PgPool,
    limit: i32,
    mut new_audit_id: F,
) -> usize
where
    F: FnMut() -> String,
{
    let capped = if limit <= 0 || limit > 500 {
        500
    } else {
        limit
    };
    let Ok(run_ids) = sqlx::query_scalar::<_, String>(
        r#"
        SELECT r.id FROM runs r
        JOIN workflow_rollouts wr ON wr.id = r.workflow_rollout_id AND wr.org_id = r.org_id AND wr.status = 'active'
        LEFT JOIN workflow_rollout_outcomes o ON o.run_id = r.id
        WHERE r.workflow_rollout_id IS NOT NULL AND r.replay_mode IS NULL
          AND r.status IN ('succeeded','failed','cancelled') AND o.run_id IS NULL
        ORDER BY r.created_at ASC, r.id ASC
        LIMIT $1
        "#,
    )
    .bind(capped)
    .fetch_all(pool)
    .await
    else {
        return 0;
    };

    let mut repaired = 0usize;
    for run_id in run_ids {
        if let Ok("recorded") =
            record_workflow_rollout_outcome(pool, &run_id, &mut new_audit_id).await
        {
            repaired += 1;
        }
    }
    repaired
}

pub async fn repair_workflow_rollout_outcomes_for_rollout<F>(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
    rollout_id: &str,
    mut new_audit_id: F,
) -> Result<(), sqlx::Error>
where
    F: FnMut() -> String,
{
    const BATCH_LIMIT: i32 = 200;
    loop {
        let run_ids = sqlx::query_scalar::<_, String>(
            r#"
            SELECT r.id FROM runs r
            JOIN workflow_rollouts wr ON wr.id = r.workflow_rollout_id AND wr.org_id = r.org_id AND wr.status = 'active'
            LEFT JOIN workflow_rollout_outcomes o ON o.run_id = r.id
            WHERE wr.id = $1
              AND wr.org_id = $2
              AND wr.workflow_id = $3
              AND r.replay_mode IS NULL
              AND r.status IN ('succeeded','failed','cancelled') AND o.run_id IS NULL
            ORDER BY r.created_at ASC, r.id ASC
            LIMIT $4
            "#,
        )
        .bind(rollout_id)
        .bind(org_id)
        .bind(workflow_id)
        .bind(BATCH_LIMIT)
        .fetch_all(pool)
        .await?;

        if run_ids.is_empty() {
            return Ok(());
        }
        let mut progressed = false;
        let fetched = run_ids.len();
        for run_id in run_ids {
            if record_workflow_rollout_outcome(pool, &run_id, &mut new_audit_id).await?
                == "recorded"
            {
                progressed = true;
            }
        }
        if fetched < (BATCH_LIMIT as usize) || !progressed {
            return Ok(());
        }
    }
}

/* --------------------- Rollout Create & Finish Tx ------------------------- */

pub struct CreateRolloutParams<'a> {
    pub id: &'a str,
    pub org_id: &'a str,
    pub workflow_id: &'a str,
    pub baseline_version_id: &'a str,
    pub canary_version_id: &'a str,
    pub traffic_percent: i32,
    pub minimum_sample_size: i32,
    pub minimum_success_rate_percent: i32,
    pub created_by: &'a str,
    pub dataset_version: &'a str,
}

pub enum CreateRolloutOutcome {
    Created(Box<WorkflowRolloutRow>),
    NotFound,
    InvalidVersions,
    CanaryNotLatest,
    IncompatibleTriggers,
    QualificationRequired,
    ActiveExists,
}

pub struct ValidatedRolloutPair {
    pub compatible_triggers: bool,
    pub needs_qualification: bool,
}

pub async fn create_workflow_rollout<F>(
    pool: &PgPool,
    params: CreateRolloutParams<'_>,
    validate_pair: F,
) -> Result<CreateRolloutOutcome, sqlx::Error>
where
    F: FnOnce(&str, &str) -> Option<ValidatedRolloutPair>,
{
    let mut tx = pool.begin().await?;
    let locked = sqlx::query_scalar::<_, String>(
        "SELECT id FROM workflows WHERE org_id = $1 AND id = $2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(params.org_id)
    .bind(params.workflow_id)
    .fetch_optional(&mut *tx)
    .await?;
    if locked.is_none() {
        return Ok(CreateRolloutOutcome::NotFound);
    }

    let versions = sqlx::query_as::<_, WorkflowRolloutVersionRow>(
        "SELECT id, version, dag_json FROM workflow_versions WHERE org_id = $1 AND workflow_id = $2 ORDER BY version DESC LIMIT 200",
    )
    .bind(params.org_id)
    .bind(params.workflow_id)
    .fetch_all(&mut *tx)
    .await?;

    let baseline = versions.iter().find(|v| v.id == params.baseline_version_id);
    let canary = versions.iter().find(|v| v.id == params.canary_version_id);
    let (Some(baseline), Some(canary)) = (baseline, canary) else {
        return Ok(CreateRolloutOutcome::InvalidVersions);
    };
    if baseline.version >= canary.version {
        return Ok(CreateRolloutOutcome::InvalidVersions);
    }
    if versions.first().is_none_or(|v| v.id != canary.id) {
        return Ok(CreateRolloutOutcome::CanaryNotLatest);
    }

    let Some(checked) = validate_pair(baseline.dag_json.0.get(), canary.dag_json.0.get()) else {
        return Ok(CreateRolloutOutcome::InvalidVersions);
    };
    if !checked.compatible_triggers {
        return Ok(CreateRolloutOutcome::IncompatibleTriggers);
    }

    let active = sqlx::query_scalar::<_, String>(
        "SELECT id FROM workflow_rollouts WHERE org_id = $1 AND workflow_id = $2 AND status = 'active' LIMIT 1",
    )
    .bind(params.org_id)
    .bind(params.workflow_id)
    .fetch_optional(&mut *tx)
    .await?;
    if active.is_some() {
        return Ok(CreateRolloutOutcome::ActiveExists);
    }

    if checked.needs_qualification {
        let passed = sqlx::query_scalar::<_, String>(
            r#"
            SELECT id FROM workflow_recovery_qualifications
            WHERE org_id = $1 AND workflow_id = $2 AND baseline_version_id = $3
              AND candidate_version_id = $4 AND dataset_version = $5 AND status = 'passed'
            LIMIT 1
            "#,
        )
        .bind(params.org_id)
        .bind(params.workflow_id)
        .bind(&baseline.id)
        .bind(&canary.id)
        .bind(params.dataset_version)
        .fetch_optional(&mut *tx)
        .await?;
        if passed.is_none() {
            return Ok(CreateRolloutOutcome::QualificationRequired);
        }
    }

    let inserted = sqlx::query_as::<_, WorkflowRolloutRow>(
        r#"
        INSERT INTO workflow_rollouts
          (id, org_id, workflow_id, baseline_version_id, canary_version_id,
           traffic_percent, minimum_sample_size, minimum_success_rate_percent, created_by)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
        RETURNING *
        "#,
    )
    .bind(params.id)
    .bind(params.org_id)
    .bind(params.workflow_id)
    .bind(&baseline.id)
    .bind(&canary.id)
    .bind(params.traffic_percent)
    .bind(params.minimum_sample_size)
    .bind(params.minimum_success_rate_percent)
    .bind(params.created_by)
    .fetch_one(&mut *tx)
    .await;

    let rollout = match inserted {
        Ok(r) => r,
        Err(_) => return Ok(CreateRolloutOutcome::ActiveExists),
    };
    tx.commit().await?;
    Ok(CreateRolloutOutcome::Created(Box::new(rollout)))
}

pub enum FinishRolloutOutcome {
    Updated(Box<WorkflowRolloutRow>),
    NotFound,
    Inactive,
    InsufficientEvidence(Box<WorkflowRolloutRow>),
}

#[allow(clippy::too_many_arguments)]
pub async fn finish_workflow_rollout_tx<F>(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
    rollout_id: &str,
    decision: &str,
    sanitized_reason: &str,
    force: bool,
    actor: Option<&str>,
    audit_id: &str,
    build_audit: F,
) -> Result<FinishRolloutOutcome, sqlx::Error>
where
    F: FnOnce(&WorkflowRolloutRow) -> (&'static str, serde_json::Value),
{
    let mut tx = pool.begin().await?;
    let row = sqlx::query_as::<_, WorkflowRolloutRow>(
        "SELECT * FROM workflow_rollouts WHERE id = $1 AND org_id = $2 AND workflow_id = $3 FOR UPDATE",
    )
    .bind(rollout_id)
    .bind(org_id)
    .bind(workflow_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(row) = row else {
        return Ok(FinishRolloutOutcome::NotFound);
    };
    if row.status != "active" {
        return Ok(FinishRolloutOutcome::Inactive);
    }

    let sample = row.canary_succeeded + row.canary_failed;
    let meets_rate = sample > 0
        && i64::from(row.canary_succeeded) * 100
            >= i64::from(row.minimum_success_rate_percent) * i64::from(sample);
    let sufficient = sample >= row.minimum_sample_size && meets_rate;
    if decision == "promote" && !force && !sufficient {
        return Ok(FinishRolloutOutcome::InsufficientEvidence(Box::new(row)));
    }

    let new_status = if decision == "promote" {
        "promoted"
    } else {
        "rolled_back"
    };
    let reason_param: Option<&str> = if decision == "promote" {
        (!sanitized_reason.is_empty()).then_some(sanitized_reason)
    } else if sanitized_reason.is_empty() {
        Some("operator_rollback")
    } else {
        Some(sanitized_reason)
    };

    let updated = sqlx::query_as::<_, WorkflowRolloutRow>(
        r#"
        UPDATE workflow_rollouts
        SET status = $4,
            rolled_back_reason = CASE WHEN $4 = 'rolled_back' THEN NULLIF(TRIM($5::text), '') ELSE NULL END,
            decision_reason = NULLIF(TRIM($5::text), ''),
            ended_at = now(), updated_at = now()
        WHERE id = $1 AND org_id = $2 AND workflow_id = $3 AND status = 'active'
        RETURNING *
        "#,
    )
    .bind(rollout_id)
    .bind(org_id)
    .bind(workflow_id)
    .bind(new_status)
    .bind(reason_param)
    .fetch_optional(&mut *tx)
    .await?;

    let Some(updated) = updated else {
        return Ok(FinishRolloutOutcome::Inactive);
    };

    let (action, metadata) = build_audit(&updated);
    insert_audit_log_row_tx(
        &mut tx,
        NewAuditLog {
            id: audit_id,
            org_id,
            user_id: actor,
            action,
            target_type: Some("workflow_rollout"),
            target_id: Some(&updated.id),
            metadata: &metadata,
        },
    )
    .await?;

    tx.commit().await?;
    Ok(FinishRolloutOutcome::Updated(Box::new(updated)))
}

/* --------------------- Investigation Queries ------------------------------ */

#[derive(Debug, Clone, FromRow)]
pub struct RunInvestigationContextRow {
    pub input_json: Option<Json<Box<RawValue>>>,
    pub created_at: Option<DateTime<Utc>>,
    pub workflow_id: String,
    pub workflow_version_id: String,
    pub version: i32,
    pub upstream_tags: Json<Box<RawValue>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct CredentialExpiryRow {
    pub name: String,
    pub expires_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct RecentWorkflowSuccessRow {
    pub id: String,
    pub workflow_version_id: String,
    pub version: i32,
}

#[derive(Debug, Clone, FromRow)]
pub struct RecentStepOutcomeRow {
    pub run_id: String,
    pub status: String,
    pub error_json: Option<Json<Box<RawValue>>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct WatchedUpstreamReadingRow {
    pub name: String,
    pub last_status: Option<String>,
    pub last_degraded: bool,
    pub last_checked_at: Option<DateTime<Utc>>,
    pub last_error_reason: Option<String>,
    pub check_interval_seconds: i32,
}

pub async fn get_run_investigation_context(
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
) -> Result<Option<RunInvestigationContextRow>, sqlx::Error> {
    sqlx::query_as::<_, RunInvestigationContextRow>(
        r#"
        SELECT r.input_json, r.created_at, coalesce(r.workflow_id, '')::text AS workflow_id, r.workflow_version_id,
               coalesce(wv.version, 0)::int AS version,
               coalesce(wv.upstream_health_sources, '[]'::jsonb)::jsonb AS upstream_tags
        FROM runs r
        LEFT JOIN workflow_versions wv ON wv.id = r.workflow_version_id AND wv.org_id = r.org_id
        WHERE r.org_id = $1 AND r.id = $2
        "#,
    )
    .bind(org_id)
    .bind(run_id)
    .fetch_optional(pool)
    .await
}

pub async fn list_credential_expiries(
    pool: &PgPool,
    org_id: &str,
    names: &[String],
) -> Result<Vec<CredentialExpiryRow>, sqlx::Error> {
    sqlx::query_as::<_, CredentialExpiryRow>(
        "SELECT name, expires_at FROM credentials WHERE org_id = $1 AND name = ANY($2::text[])",
    )
    .bind(org_id)
    .bind(names)
    .fetch_all(pool)
    .await
}

pub async fn list_recent_workflow_successes(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
    before: Option<DateTime<Utc>>,
    limit: i32,
) -> Result<Vec<RecentWorkflowSuccessRow>, sqlx::Error> {
    sqlx::query_as::<_, RecentWorkflowSuccessRow>(
        r#"
        SELECT recent.id, recent.workflow_version_id, coalesce(wv.version, 0)::int AS version
        FROM (
          SELECT r.id, r.org_id, r.workflow_version_id, r.status, r.replay_mode, r.created_at
          FROM runs r
          WHERE r.org_id = $1 AND r.workflow_id = $2
            AND r.created_at < $3
          ORDER BY r.created_at DESC, r.id DESC
          LIMIT $4
        ) recent
        LEFT JOIN workflow_versions wv ON wv.id = recent.workflow_version_id AND wv.org_id = recent.org_id
        WHERE recent.status = 'succeeded' AND recent.replay_mode IS NULL
        ORDER BY recent.created_at DESC, recent.id DESC
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .bind(before)
    .bind(limit)
    .fetch_all(pool)
    .await
}

pub async fn list_recent_step_outcomes(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
    node_id: &str,
    since: DateTime<Utc>,
    until: DateTime<Utc>,
    limit: i32,
) -> Result<Vec<RecentStepOutcomeRow>, sqlx::Error> {
    sqlx::query_as::<_, RecentStepOutcomeRow>(
        r#"
        SELECT recent.id AS run_id, rn.status, rn.error_json
        FROM (
          SELECT r.id, r.org_id, r.created_at
          FROM runs r
          WHERE r.org_id = $1 AND r.workflow_id = $2
            AND r.created_at >= $3 AND r.created_at <= $4
            AND r.replay_mode IS NULL
          ORDER BY r.created_at DESC, r.id DESC
          LIMIT $5
        ) recent
        JOIN run_nodes rn ON rn.run_id = recent.id AND rn.org_id = recent.org_id AND rn.node_id = $6
        ORDER BY recent.created_at DESC, recent.id DESC
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .bind(since)
    .bind(until)
    .bind(limit)
    .bind(node_id)
    .fetch_all(pool)
    .await
}

pub async fn list_watched_upstream_readings(
    pool: &PgPool,
    org_id: &str,
    names: &[String],
) -> Result<Vec<WatchedUpstreamReadingRow>, sqlx::Error> {
    sqlx::query_as::<_, WatchedUpstreamReadingRow>(
        r#"
        SELECT name, last_status, last_degraded, last_checked_at, last_error_reason, check_interval_seconds
        FROM upstream_health_sources
        WHERE org_id = $1 AND enabled AND name = ANY($2::text[])
        ORDER BY lower(name)
        "#,
    )
    .bind(org_id)
    .bind(names)
    .fetch_all(pool)
    .await
}

pub async fn find_open_dead_letter_for_node(
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
    node_id: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        r#"
        SELECT id FROM dead_letters
        WHERE org_id = $1 AND run_id = $2 AND node_id = $3 AND status = 'open'
        ORDER BY created_at DESC
        LIMIT 1
        "#,
    )
    .bind(org_id)
    .bind(run_id)
    .bind(node_id)
    .fetch_optional(pool)
    .await
}

/* --------------------- Recovery Case Detail Queries ----------------------- */

#[derive(Debug, Clone, FromRow)]
pub struct RecoveryCaseDetailRow {
    pub id: String,
    pub org_id: String,
    pub run_id: String,
    pub workflow_id: Option<String>,
    pub workflow_version_id: String,
    pub source: String,
    pub detector_id: String,
    pub source_node_id: String,
    pub detector_kind: String,
    pub action: String,
    pub message: String,
    pub details_json: Option<Json<Box<RawValue>>>,
    pub state: String,
    pub revision: i64,
    pub created_by: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub resolved_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct RecoveryCaseTransitionRow {
    pub id: String,
    pub org_id: String,
    pub case_id: String,
    pub from_state: String,
    pub to_state: String,
    pub actor_kind: String,
    pub actor_id: Option<String>,
    pub evidence_json: Option<Json<Box<RawValue>>>,
    pub reason: Option<String>,
    pub occurred_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct RecoveryCaseArtifactRow {
    pub id: String,
    pub case_id: String,
    pub kind: String,
    pub payload_json: Option<Json<Box<RawValue>>>,
    pub payload_sha256: String,
    pub actor_kind: String,
    pub actor_id: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct ActiveRecoveryApprovalGrantRow {
    pub candidate_artifact_id: String,
    pub validation_artifact_id: String,
    pub case_revision: i64,
    pub expires_at: DateTime<Utc>,
}

pub async fn get_recovery_case(
    pool: &PgPool,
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
        "#,
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(pool)
    .await
}

pub async fn list_recovery_case_transitions(
    pool: &PgPool,
    org_id: &str,
    case_id: &str,
) -> Result<Vec<RecoveryCaseTransitionRow>, sqlx::Error> {
    sqlx::query_as::<_, RecoveryCaseTransitionRow>(
        r#"
        WITH bounded AS (
          SELECT id, org_id, case_id, from_state, to_state, actor_kind, actor_id,
                 evidence_json, reason, occurred_at
          FROM recovery_case_transitions
          WHERE org_id = $1 AND case_id = $2
          ORDER BY occurred_at DESC, id DESC
          LIMIT 100
        )
        SELECT * FROM bounded
        ORDER BY occurred_at, id
        "#,
    )
    .bind(org_id)
    .bind(case_id)
    .fetch_all(pool)
    .await
}

pub async fn list_recovery_case_artifacts(
    pool: &PgPool,
    org_id: &str,
    case_id: &str,
) -> Result<Vec<RecoveryCaseArtifactRow>, sqlx::Error> {
    sqlx::query_as::<_, RecoveryCaseArtifactRow>(
        r#"
        WITH bounded AS (
          SELECT id, case_id, kind, payload_json, payload_sha256, actor_kind, actor_id, created_at
          FROM recovery_case_artifacts
          WHERE org_id = $1 AND case_id = $2
          ORDER BY
            CASE WHEN kind IN ('diagnosis', 'candidate') THEN 0 ELSE 1 END,
            CASE WHEN kind IN ('diagnosis', 'candidate') THEN created_at END ASC,
            CASE WHEN kind NOT IN ('diagnosis', 'candidate') THEN created_at END DESC,
            id DESC
          LIMIT 100
        )
        SELECT * FROM bounded
        ORDER BY created_at, id
        "#,
    )
    .bind(org_id)
    .bind(case_id)
    .fetch_all(pool)
    .await
}

pub async fn find_active_recovery_approval_grant_for_case(
    pool: &PgPool,
    org_id: &str,
    case_id: &str,
    case_revision: i64,
    now_at: DateTime<Utc>,
) -> Result<Option<ActiveRecoveryApprovalGrantRow>, sqlx::Error> {
    sqlx::query_as::<_, ActiveRecoveryApprovalGrantRow>(
        r#"
        SELECT grant_row.candidate_artifact_id, grant_row.validation_artifact_id,
               grant_row.case_revision, grant_row.expires_at
        FROM recovery_approval_grants grant_row
        JOIN recovery_cases case_row
          ON case_row.org_id = grant_row.org_id AND case_row.id = grant_row.case_id
        WHERE grant_row.org_id = $1
          AND grant_row.case_id = $2
          AND grant_row.case_revision = $3
          AND case_row.revision = $3
          AND case_row.state = 'awaiting_approval'
          AND grant_row.consumed_at IS NULL AND grant_row.revoked_at IS NULL
          AND grant_row.expires_at > $4
        ORDER BY grant_row.created_at DESC
        LIMIT 1
        "#,
    )
    .bind(org_id)
    .bind(case_id)
    .bind(case_revision)
    .bind(now_at)
    .fetch_optional(pool)
    .await
}
