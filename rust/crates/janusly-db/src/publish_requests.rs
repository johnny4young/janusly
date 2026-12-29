use chrono::{DateTime, Utc};
use serde_json::value::RawValue;
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool};

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct PublishRequestRow {
    pub id: String,
    pub org_id: String,
    pub workflow_id: String,
    pub draft_id: String,
    pub qualification_id: String,
    pub reasons: Vec<String>,
    pub requested_by: String,
    pub on_behalf_of: String,
    pub drafted_by: String,
    pub scope_tag: Option<String>,
    pub status: String,
    pub decided_by: Option<String>,
    pub decided_at: Option<DateTime<Utc>>,
    pub published_version_id: Option<String>,
    pub decision_reason: Option<String>,
    pub expires_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct PublishRequestContextRow {
    pub id: String,
    pub draft_name: String,
    pub live_name: String,
    pub base_version_id: String,
    pub latest_version_id: String,
    pub receipt_status: String,
    pub receipt_current: bool,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct AgentClientNameRow {
    pub id: String,
    pub name: String,
    pub created_by: String,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct WorkflowDraftDocRow {
    pub id: String,
    pub base_version_id: Option<String>,
    pub document: Json<Box<RawValue>>,
    pub fixtures: Json<Box<RawValue>>,
    pub digest: String,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct DraftQualificationRow {
    pub id: String,
    pub org_id: String,
    pub draft_id: String,
    pub digest: String,
    pub status: String,
    pub checks: Option<Json<Box<RawValue>>>,
    pub fixture_runs: Option<Json<Box<RawValue>>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct RunOutcomeRow {
    pub id: String,
    pub status: String,
    pub output_json: Option<Json<Box<RawValue>>>,
    pub waiting: bool,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct LatestWorkflowVersionRawRow {
    pub id: String,
    pub version: i32,
    pub dag_json: Json<Box<RawValue>>,
}

pub async fn get_workflow_draft(
    pool: &PgPool,
    org_id: &str,
    id: &str,
) -> Result<Option<WorkflowDraftDocRow>, sqlx::Error> {
    sqlx::query_as::<_, WorkflowDraftDocRow>(
        "SELECT id, base_version_id, document, fixtures, digest \
         FROM workflow_drafts WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(pool)
    .await
}

pub async fn get_draft_qualification(
    pool: &PgPool,
    org_id: &str,
    id: &str,
) -> Result<Option<DraftQualificationRow>, sqlx::Error> {
    sqlx::query_as::<_, DraftQualificationRow>(
        "SELECT id, org_id, draft_id, digest, status, checks, fixture_runs, created_at \
         FROM draft_qualifications \
         WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(pool)
    .await
}

pub async fn list_run_outcomes_for_org(
    pool: &PgPool,
    org_id: &str,
    run_ids: &[String],
) -> Result<Vec<RunOutcomeRow>, sqlx::Error> {
    if run_ids.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_as::<_, RunOutcomeRow>(
        "SELECT r.id, r.status, r.output_json, \
                EXISTS (SELECT 1 FROM run_nodes rn WHERE rn.run_id = r.id AND rn.status = 'waiting') AS waiting \
         FROM runs r \
         WHERE r.org_id = $1 AND r.id = ANY($2::text[])",
    )
    .bind(org_id)
    .bind(run_ids)
    .fetch_all(pool)
    .await
}

pub async fn settle_draft_qualification(
    pool: &PgPool,
    org_id: &str,
    id: &str,
    status: &str,
    checks: &serde_json::Value,
    fixture_runs: &serde_json::Value,
) -> Result<Option<DraftQualificationRow>, sqlx::Error> {
    sqlx::query_as::<_, DraftQualificationRow>(
        "UPDATE draft_qualifications \
         SET status = $3, checks = $4, fixture_runs = $5, completed_at = now() \
         WHERE org_id = $1 AND id = $2 AND status = 'running' \
         RETURNING id, org_id, draft_id, digest, status, checks, fixture_runs, created_at",
    )
    .bind(org_id)
    .bind(id)
    .bind(status)
    .bind(Json(checks))
    .bind(Json(fixture_runs))
    .fetch_optional(pool)
    .await
}

pub async fn cancel_fixture_run(pool: &PgPool, org_id: &str, run_id: &str) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE runs SET status = 'cancelled', finished_at = COALESCE(finished_at, now()) \
         WHERE org_id = $1 AND id = $2 AND status NOT IN ('succeeded', 'failed', 'cancelled')",
    )
    .bind(org_id)
    .bind(run_id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn tag_workflow_if_untagged(
    pool: &PgPool,
    id: &str,
    org_id: &str,
    workflow_id: &str,
    tag: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO workflow_metadata (id, org_id, workflow_id, tags) \
         VALUES ($1, $2, $3, jsonb_build_array($4::text)) \
         ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(org_id)
    .bind(workflow_id)
    .bind(tag)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn get_agent_client_created_by(
    pool: &PgPool,
    org_id: &str,
    client_id: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        "SELECT created_by FROM agent_clients WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(client_id)
    .fetch_optional(pool)
    .await
}

pub async fn get_latest_workflow_version_raw(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
) -> Result<Option<LatestWorkflowVersionRawRow>, sqlx::Error> {
    sqlx::query_as::<_, LatestWorkflowVersionRawRow>(
        "SELECT id, version, dag_json FROM workflow_versions \
         WHERE org_id = $1 AND workflow_id = $2 \
         ORDER BY version DESC LIMIT 1",
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_optional(pool)
    .await
}

pub async fn list_publish_requests(
    pool: &PgPool,
    org_id: &str,
    filter_status: Option<&str>,
) -> Result<Vec<PublishRequestRow>, sqlx::Error> {
    sqlx::query_as::<_, PublishRequestRow>(
        "SELECT id, org_id, workflow_id, draft_id, qualification_id, reasons, \
                requested_by, on_behalf_of, drafted_by, scope_tag, status, \
                decided_by, decided_at, published_version_id, decision_reason, \
                expires_at, created_at \
         FROM publish_requests \
         WHERE org_id = $1 \
           AND ($2::text IS NULL \
                OR ($2::text = 'pending' AND status = 'pending' AND expires_at > now()) \
                OR ($2::text = 'expired' AND (status = 'expired' OR (status = 'pending' AND expires_at <= now()))) \
                OR ($2::text NOT IN ('pending', 'expired') AND status = $2::text)) \
         ORDER BY created_at DESC, id DESC \
         LIMIT 100",
    )
    .bind(org_id)
    .bind(filter_status)
    .fetch_all(pool)
    .await
}

pub async fn get_publish_request(
    pool: &PgPool,
    org_id: &str,
    id: &str,
) -> Result<Option<PublishRequestRow>, sqlx::Error> {
    sqlx::query_as::<_, PublishRequestRow>(
        "SELECT id, org_id, workflow_id, draft_id, qualification_id, reasons, \
                requested_by, on_behalf_of, drafted_by, scope_tag, status, \
                decided_by, decided_at, published_version_id, decision_reason, \
                expires_at, created_at \
         FROM publish_requests \
         WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(pool)
    .await
}

pub async fn list_publish_request_context(
    pool: &PgPool,
    org_id: &str,
    ids: &[String],
    receipt_cutoff: DateTime<Utc>,
) -> Result<Vec<PublishRequestContextRow>, sqlx::Error> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_as::<_, PublishRequestContextRow>(
        "SELECT pr.id, \
                COALESCE(d.document->>'name', '')::text AS draft_name, \
                COALESCE((SELECT w.name FROM workflows w WHERE w.org_id = pr.org_id AND w.id = pr.workflow_id), '')::text AS live_name, \
                COALESCE(d.base_version_id, '')::text AS base_version_id, \
                COALESCE((SELECT wv.id FROM workflow_versions wv WHERE wv.org_id = pr.org_id AND wv.workflow_id = pr.workflow_id \
                          ORDER BY wv.version DESC LIMIT 1), '')::text AS latest_version_id, \
                COALESCE(q.status, '')::text AS receipt_status, \
                (q.id IS NOT NULL AND d.id IS NOT NULL AND q.draft_id = d.id AND q.digest = d.digest \
                 AND q.created_at > $3)::bool AS receipt_current \
         FROM publish_requests pr \
         LEFT JOIN workflow_drafts d ON d.org_id = pr.org_id AND d.id = pr.draft_id \
         LEFT JOIN draft_qualifications q ON q.org_id = pr.org_id AND q.id = pr.qualification_id \
         WHERE pr.org_id = $1 AND pr.id = ANY($2)",
    )
    .bind(org_id)
    .bind(ids)
    .bind(receipt_cutoff)
    .fetch_all(pool)
    .await
}

pub async fn list_agent_client_names(
    pool: &PgPool,
    org_id: &str,
    ids: &[String],
) -> Result<Vec<AgentClientNameRow>, sqlx::Error> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_as::<_, AgentClientNameRow>(
        "SELECT id, name, created_by FROM agent_clients \
         WHERE org_id = $1 AND id = ANY($2)",
    )
    .bind(org_id)
    .bind(ids)
    .fetch_all(pool)
    .await
}

pub async fn try_advisory_lock_publish_workflow(
    conn: &mut PgConnection,
    org_id: &str,
    workflow_id: &str,
) -> Result<bool, sqlx::Error> {
    let key = format!("publish_workflow:{org_id}:{workflow_id}");
    sqlx::query_scalar::<_, bool>("SELECT pg_try_advisory_lock(hashtextextended($1, 0))")
        .bind(key)
        .fetch_one(conn)
        .await
}

pub async fn advisory_unlock_publish_workflow(
    conn: &mut PgConnection,
    org_id: &str,
    workflow_id: &str,
) {
    let key = format!("publish_workflow:{org_id}:{workflow_id}");
    let _ = sqlx::query("SELECT pg_advisory_unlock(hashtextextended($1, 0))")
        .bind(key)
        .execute(conn)
        .await;
}

pub async fn expire_publish_request(
    pool: &PgPool,
    org_id: &str,
    id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE publish_requests SET status = 'expired' \
         WHERE org_id = $1 AND id = $2 AND status = 'pending' AND expires_at <= now()",
    )
    .bind(org_id)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn decide_publish_request(
    pool: &PgPool,
    org_id: &str,
    id: &str,
    status: &str,
    decided_by: &str,
    published_version_id: Option<&str>,
    decision_reason: Option<&str>,
) -> Result<Option<PublishRequestRow>, sqlx::Error> {
    sqlx::query_as::<_, PublishRequestRow>(
        "UPDATE publish_requests \
         SET status = $3, decided_by = $4, decided_at = now(), \
             published_version_id = $5, decision_reason = $6 \
         WHERE org_id = $1 AND id = $2 AND status = 'pending' \
         RETURNING id, org_id, workflow_id, draft_id, qualification_id, reasons, \
                   requested_by, on_behalf_of, drafted_by, scope_tag, status, \
                   decided_by, decided_at, published_version_id, decision_reason, \
                   expires_at, created_at",
    )
    .bind(org_id)
    .bind(id)
    .bind(status)
    .bind(decided_by)
    .bind(published_version_id)
    .bind(decision_reason)
    .fetch_optional(pool)
    .await
}
