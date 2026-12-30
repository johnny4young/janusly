use chrono::{DateTime, Utc};
use serde_json::Value;
use serde_json::value::RawValue;
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool};

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct McpWorkflowRow {
    pub id: String,
    pub name: String,
    pub created_at: DateTime<Utc>,
    pub run_count: i32,
    pub last_run_status: String,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct McpRunRow {
    pub id: String,
    pub status: String,
    pub workflow_id: String,
    pub workflow_name: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct McpDeadLetterRow {
    pub id: String,
    pub run_id: String,
    pub node_id: String,
    pub attempt: i32,
    pub error_json: Option<Json<Box<RawValue>>>,
    pub status: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct RunWorkflowOwnerRow {
    pub workflow_id: String,
    pub created_by: String,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct WorkflowDraftFullRow {
    pub id: String,
    pub org_id: String,
    pub workflow_id: String,
    pub base_version_id: Option<String>,
    pub document: Json<Box<RawValue>>,
    pub fixtures: Json<Box<RawValue>>,
    pub digest: String,
    pub created_by: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct WorkflowDraftSummaryRow {
    pub id: String,
    pub workflow_id: String,
    pub base_version_id: Option<String>,
    pub digest: String,
    pub created_by: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct WorkflowVersionBriefRow {
    pub id: String,
    pub workflow_id: String,
    pub version: i32,
    pub dag_json: Json<Box<RawValue>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ScheduleEntryBriefRow {
    pub node_id: String,
    pub cron_expression: String,
    pub enabled: bool,
    pub next_fire_at: Option<DateTime<Utc>>,
    pub last_run_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct WorkflowBasicRow {
    pub id: String,
    pub name: String,
    pub status: String,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct McpRunRecordRow {
    pub id: String,
    pub status: String,
    pub workflow_version_id: String,
    pub created_by: Option<String>,
    pub input_json: Option<Json<Box<RawValue>>>,
    pub output_json: Option<Json<Box<RawValue>>>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct McpRunNodeRow {
    pub node_id: String,
    pub status: String,
    pub attempts: Option<i32>,
    pub state_json: Option<Json<Box<RawValue>>>,
    pub error_json: Option<Json<Box<RawValue>>>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct McpRunEventRow {
    pub event_type: String,
    pub node_id: Option<String>,
}

pub async fn resolve_agent_scope_workflow_ids(
    pool: &PgPool,
    org_id: &str,
    workflow_ids: &[String],
    tags: &[String],
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        "SELECT w.id FROM workflows w \
         LEFT JOIN workflow_metadata m ON m.org_id = w.org_id AND m.workflow_id = w.id \
         WHERE w.org_id = $1 \
           AND (w.id = ANY($2::text[]) \
                OR COALESCE(m.tags, '[]'::jsonb) ?| $3::text[]) \
         ORDER BY w.id \
         LIMIT 1001",
    )
    .bind(org_id)
    .bind(workflow_ids)
    .bind(tags)
    .fetch_all(pool)
    .await
}

pub async fn list_workflow_rows_mcp(
    pool: &PgPool,
    org_id: &str,
    before_created_at: DateTime<Utc>,
    before_id: &str,
    page_limit: i64,
) -> Result<Vec<McpWorkflowRow>, sqlx::Error> {
    sqlx::query_as::<_, McpWorkflowRow>(
        "SELECT w.id, w.name, w.created_at, \
                (SELECT count(*) FROM runs r \
                 JOIN workflow_versions wv ON wv.id = r.workflow_version_id \
                 WHERE r.org_id = w.org_id AND wv.workflow_id = w.id \
                   AND r.replay_mode IS NULL)::int AS run_count, \
                COALESCE((SELECT r.status FROM runs r \
                 JOIN workflow_versions wv ON wv.id = r.workflow_version_id \
                 WHERE r.org_id = w.org_id AND wv.workflow_id = w.id AND r.replay_mode IS NULL \
                 ORDER BY r.created_at DESC, r.id DESC LIMIT 1), '')::text AS last_run_status \
         FROM workflows w \
         WHERE w.org_id = $1 AND w.deleted_at IS NULL \
           AND (w.created_at, w.id) < ($2, $3) \
         ORDER BY w.created_at DESC, w.id DESC \
         LIMIT $4",
    )
    .bind(org_id)
    .bind(before_created_at)
    .bind(before_id)
    .bind(page_limit)
    .fetch_all(pool)
    .await
}

pub async fn list_agent_scoped_workflows(
    pool: &PgPool,
    org_id: &str,
    workflow_ids: &[String],
    before_created_at: DateTime<Utc>,
    before_id: &str,
    page_limit: i64,
) -> Result<Vec<McpWorkflowRow>, sqlx::Error> {
    sqlx::query_as::<_, McpWorkflowRow>(
        "SELECT w.id, w.name, w.created_at, \
                (SELECT count(*) FROM runs r \
                 JOIN workflow_versions wv ON wv.id = r.workflow_version_id \
                 WHERE r.org_id = w.org_id AND wv.workflow_id = w.id \
                   AND r.replay_mode IS NULL)::int AS run_count, \
                COALESCE((SELECT r.status FROM runs r \
                 JOIN workflow_versions wv ON wv.id = r.workflow_version_id \
                 WHERE r.org_id = w.org_id AND wv.workflow_id = w.id AND r.replay_mode IS NULL \
                 ORDER BY r.created_at DESC, r.id DESC LIMIT 1), '')::text AS last_run_status \
         FROM workflows w \
         WHERE w.org_id = $1 AND w.deleted_at IS NULL \
           AND w.id = ANY($2::text[]) \
           AND (w.created_at, w.id) < ($3, $4) \
         ORDER BY w.created_at DESC, w.id DESC \
         LIMIT $5",
    )
    .bind(org_id)
    .bind(workflow_ids)
    .bind(before_created_at)
    .bind(before_id)
    .bind(page_limit)
    .fetch_all(pool)
    .await
}

pub async fn list_run_summaries_mcp(
    pool: &PgPool,
    org_id: &str,
    before_created_at: DateTime<Utc>,
    before_id: &str,
    filter_workflow_id: Option<&str>,
    filter_status: Option<&str>,
    page_limit: i64,
) -> Result<Vec<McpRunRow>, sqlx::Error> {
    sqlx::query_as::<_, McpRunRow>(
        "SELECT r.id, r.status, COALESCE(r.workflow_id, '')::text AS workflow_id, \
                COALESCE(w.name, '')::text AS workflow_name, r.created_at \
         FROM runs r \
         LEFT JOIN workflows w ON w.id = r.workflow_id AND w.org_id = r.org_id \
         WHERE r.org_id = $1 \
           AND (r.created_at, r.id) < ($2, $3) \
           AND ($4::text IS NULL OR r.workflow_id = $4) \
           AND ($5::text IS NULL OR r.status = $5) \
         ORDER BY r.created_at DESC, r.id DESC \
         LIMIT $6",
    )
    .bind(org_id)
    .bind(before_created_at)
    .bind(before_id)
    .bind(filter_workflow_id)
    .bind(filter_status)
    .bind(page_limit)
    .fetch_all(pool)
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn list_agent_scoped_runs(
    pool: &PgPool,
    org_id: &str,
    workflow_ids: &[String],
    before_created_at: DateTime<Utc>,
    before_id: &str,
    filter_workflow_id: Option<&str>,
    filter_status: Option<&str>,
    page_limit: i64,
) -> Result<Vec<McpRunRow>, sqlx::Error> {
    sqlx::query_as::<_, McpRunRow>(
        "SELECT r.id, r.status, COALESCE(r.workflow_id, '')::text AS workflow_id, \
                COALESCE(w.name, '')::text AS workflow_name, r.created_at \
         FROM runs r \
         LEFT JOIN workflows w ON w.id = r.workflow_id AND w.org_id = r.org_id \
         WHERE r.org_id = $1 \
           AND r.workflow_id = ANY($2::text[]) \
           AND (r.created_at, r.id) < ($3, $4) \
           AND ($5::text IS NULL OR r.workflow_id = $5) \
           AND ($6::text IS NULL OR r.status = $6) \
         ORDER BY r.created_at DESC, r.id DESC \
         LIMIT $7",
    )
    .bind(org_id)
    .bind(workflow_ids)
    .bind(before_created_at)
    .bind(before_id)
    .bind(filter_workflow_id)
    .bind(filter_status)
    .bind(page_limit)
    .fetch_all(pool)
    .await
}

pub async fn list_dead_letter_summaries_mcp(
    pool: &PgPool,
    org_id: &str,
    before_created_at: Option<DateTime<Utc>>,
    before_id: Option<&str>,
    page_limit: i64,
) -> Result<Vec<McpDeadLetterRow>, sqlx::Error> {
    sqlx::query_as::<_, McpDeadLetterRow>(
        "SELECT id, run_id, node_id, attempt, error_json, status, created_at \
         FROM dead_letters \
         WHERE org_id = $1 AND replay_mode IS NULL \
           AND ($2::timestamptz IS NULL OR (created_at, id) < ($2, $3)) \
         ORDER BY created_at DESC, id DESC \
         LIMIT $4",
    )
    .bind(org_id)
    .bind(before_created_at)
    .bind(before_id)
    .bind(page_limit)
    .fetch_all(pool)
    .await
}

pub async fn list_agent_scoped_dead_letters(
    pool: &PgPool,
    org_id: &str,
    workflow_ids: &[String],
    before_created_at: DateTime<Utc>,
    before_id: &str,
    page_limit: i64,
) -> Result<Vec<McpDeadLetterRow>, sqlx::Error> {
    sqlx::query_as::<_, McpDeadLetterRow>(
        "SELECT dl.id, dl.run_id, dl.node_id, dl.attempt, dl.error_json, dl.status, dl.created_at \
         FROM dead_letters dl \
         JOIN runs r ON r.org_id = dl.org_id AND r.id = dl.run_id \
         WHERE dl.org_id = $1 \
           AND dl.replay_mode IS NULL \
           AND r.workflow_id = ANY($2::text[]) \
           AND (dl.created_at, dl.id) < ($3, $4) \
         ORDER BY dl.created_at DESC, dl.id DESC \
         LIMIT $5",
    )
    .bind(org_id)
    .bind(workflow_ids)
    .bind(before_created_at)
    .bind(before_id)
    .bind(page_limit)
    .fetch_all(pool)
    .await
}

pub async fn get_run_workflow_for_org(
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
) -> Result<Option<RunWorkflowOwnerRow>, sqlx::Error> {
    sqlx::query_as::<_, RunWorkflowOwnerRow>(
        "SELECT COALESCE(workflow_id, '')::text AS workflow_id, \
                COALESCE(created_by, '')::text AS created_by \
         FROM runs WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(run_id)
    .fetch_optional(pool)
    .await
}

pub async fn get_dead_letter_workflow_for_org(
    pool: &PgPool,
    org_id: &str,
    dead_letter_id: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        "SELECT COALESCE(r.workflow_id, '')::text \
         FROM dead_letters dl \
         JOIN runs r ON r.org_id = dl.org_id AND r.id = dl.run_id \
         WHERE dl.org_id = $1 AND dl.id = $2",
    )
    .bind(org_id)
    .bind(dead_letter_id)
    .fetch_optional(pool)
    .await
}

pub async fn get_recovery_case_workflow_for_org(
    pool: &PgPool,
    org_id: &str,
    case_id: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        "SELECT COALESCE(workflow_id, '')::text FROM recovery_cases WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(case_id)
    .fetch_optional(pool)
    .await
}

pub async fn get_active_workflow_basic(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
) -> Result<Option<WorkflowBasicRow>, sqlx::Error> {
    sqlx::query_as::<_, WorkflowBasicRow>(
        "SELECT id, name, status FROM workflows WHERE org_id = $1 AND id = $2 AND deleted_at IS NULL",
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_optional(pool)
    .await
}

pub async fn list_workflow_versions_mcp(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
    exact_version: Option<i32>,
    page_limit: i64,
) -> Result<Vec<WorkflowVersionBriefRow>, sqlx::Error> {
    sqlx::query_as::<_, WorkflowVersionBriefRow>(
        "SELECT id, workflow_id, version, dag_json, created_at \
         FROM workflow_versions \
         WHERE org_id = $1 AND workflow_id = $2 \
           AND ($3::int IS NULL OR version = $3) \
         ORDER BY version DESC \
         LIMIT $4",
    )
    .bind(org_id)
    .bind(workflow_id)
    .bind(exact_version)
    .bind(page_limit)
    .fetch_all(pool)
    .await
}

pub async fn get_workflow_version_any_workflow(
    pool: &PgPool,
    org_id: &str,
    version_id: &str,
) -> Result<Option<WorkflowVersionBriefRow>, sqlx::Error> {
    sqlx::query_as::<_, WorkflowVersionBriefRow>(
        "SELECT id, workflow_id, version, dag_json, created_at \
         FROM workflow_versions WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(version_id)
    .fetch_optional(pool)
    .await
}

pub async fn list_schedule_entries_for_workflow_mcp(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
) -> Result<Vec<ScheduleEntryBriefRow>, sqlx::Error> {
    sqlx::query_as::<_, ScheduleEntryBriefRow>(
        "SELECT node_id, cron_expression, enabled, next_fire_at, last_run_at \
         FROM schedule_entries \
         WHERE org_id = $1 AND workflow_id = $2 \
         ORDER BY node_id ASC",
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_all(pool)
    .await
}

pub async fn get_mcp_run_record(
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
) -> Result<Option<McpRunRecordRow>, sqlx::Error> {
    sqlx::query_as::<_, McpRunRecordRow>(
        "SELECT id, status, workflow_version_id, created_by, input_json, output_json \
         FROM runs WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(run_id)
    .fetch_optional(pool)
    .await
}

pub async fn list_mcp_run_nodes(
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
) -> Result<Vec<McpRunNodeRow>, sqlx::Error> {
    sqlx::query_as::<_, McpRunNodeRow>(
        "SELECT rn.node_id, rn.status, rn.attempts, rn.state_json, rn.error_json \
         FROM run_nodes rn \
         JOIN runs r ON r.id = rn.run_id \
         WHERE rn.run_id = $1 AND r.org_id = $2 \
         ORDER BY rn.node_id ASC",
    )
    .bind(run_id)
    .bind(org_id)
    .fetch_all(pool)
    .await
}

pub async fn list_mcp_run_events(
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
    limit: i64,
) -> Result<Vec<McpRunEventRow>, sqlx::Error> {
    sqlx::query_as::<_, McpRunEventRow>(
        "SELECT e.type AS event_type, e.node_id \
         FROM run_events e \
         JOIN runs r ON r.id = e.run_id \
         WHERE e.run_id = $1 AND r.org_id = $2 \
         ORDER BY e.created_at DESC, e.id DESC \
         LIMIT $3",
    )
    .bind(run_id)
    .bind(org_id)
    .bind(limit)
    .fetch_all(pool)
    .await
}

pub async fn get_dead_letter_run_id(
    pool: &PgPool,
    org_id: &str,
    dead_letter_id: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>("SELECT run_id FROM dead_letters WHERE org_id = $1 AND id = $2")
        .bind(org_id)
        .bind(dead_letter_id)
        .fetch_optional(pool)
        .await
}

pub async fn workflow_exists_in_org(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM workflows WHERE org_id = $1 AND id = $2)",
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_one(pool)
    .await
}

pub async fn drafted_workflow_by(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
    created_by: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM workflow_drafts WHERE org_id = $1 AND workflow_id = $2 AND created_by = $3)",
    )
    .bind(org_id)
    .bind(workflow_id)
    .bind(created_by)
    .fetch_one(pool)
    .await
}

pub async fn workflow_has_callers(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS ( \
           SELECT 1 FROM workflows w \
           JOIN LATERAL ( \
             SELECT v.dag_json FROM workflow_versions v \
             WHERE v.org_id = w.org_id AND v.workflow_id = w.id \
             ORDER BY v.version DESC LIMIT 1 \
           ) latest ON true \
           WHERE w.org_id = $1 AND w.id <> $2 AND w.deleted_at IS NULL \
             AND latest.dag_json @> jsonb_build_object('nodes', jsonb_build_array( \
                   jsonb_build_object('type', 'subworkflow', 'config', jsonb_build_object('workflowId', $2::text)))) \
         )",
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_one(pool)
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn insert_workflow_draft(
    pool: &PgPool,
    id: &str,
    org_id: &str,
    workflow_id: &str,
    base_version_id: Option<&str>,
    document: &Value,
    fixtures: &Value,
    digest: &str,
    created_by: &str,
) -> Result<Option<WorkflowDraftFullRow>, sqlx::Error> {
    sqlx::query_as::<_, WorkflowDraftFullRow>(
        "INSERT INTO workflow_drafts (id, org_id, workflow_id, base_version_id, document, fixtures, digest, created_by) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
         ON CONFLICT (org_id, workflow_id, created_by, digest) DO NOTHING \
         RETURNING id, org_id, workflow_id, base_version_id, document, fixtures, digest, created_by, created_at",
    )
    .bind(id)
    .bind(org_id)
    .bind(workflow_id)
    .bind(base_version_id)
    .bind(Json(document))
    .bind(Json(fixtures))
    .bind(digest)
    .bind(created_by)
    .fetch_optional(pool)
    .await
}

pub async fn get_workflow_draft_by_digest(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
    created_by: &str,
    digest: &str,
) -> Result<Option<WorkflowDraftFullRow>, sqlx::Error> {
    sqlx::query_as::<_, WorkflowDraftFullRow>(
        "SELECT id, org_id, workflow_id, base_version_id, document, fixtures, digest, created_by, created_at \
         FROM workflow_drafts \
         WHERE org_id = $1 AND workflow_id = $2 AND created_by = $3 AND digest = $4",
    )
    .bind(org_id)
    .bind(workflow_id)
    .bind(created_by)
    .bind(digest)
    .fetch_optional(pool)
    .await
}

pub async fn get_workflow_draft_full(
    pool: &PgPool,
    org_id: &str,
    id: &str,
) -> Result<Option<WorkflowDraftFullRow>, sqlx::Error> {
    sqlx::query_as::<_, WorkflowDraftFullRow>(
        "SELECT id, org_id, workflow_id, base_version_id, document, fixtures, digest, created_by, created_at \
         FROM workflow_drafts WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(pool)
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn list_workflow_drafts(
    pool: &PgPool,
    org_id: &str,
    filter_workflow_id: Option<&str>,
    scope_workflow_ids: Option<&[String]>,
    self_actor: &str,
    before_created_at: DateTime<Utc>,
    before_id: &str,
    page_limit: i64,
) -> Result<Vec<WorkflowDraftSummaryRow>, sqlx::Error> {
    sqlx::query_as::<_, WorkflowDraftSummaryRow>(
        "SELECT id, workflow_id, base_version_id, digest, created_by, created_at \
         FROM workflow_drafts \
         WHERE org_id = $1 \
           AND ($2::text IS NULL OR workflow_id = $2) \
           AND ($3::text[] IS NULL OR workflow_id = ANY($3) OR created_by = $4) \
           AND (created_at, id) < ($5, $6) \
         ORDER BY created_at DESC, id DESC \
         LIMIT $7",
    )
    .bind(org_id)
    .bind(filter_workflow_id)
    .bind(scope_workflow_ids)
    .bind(self_actor)
    .bind(before_created_at)
    .bind(before_id)
    .bind(page_limit)
    .fetch_all(pool)
    .await
}

pub async fn count_recent_agent_draft_runs(
    pool: &PgPool,
    org_id: &str,
    created_by: &str,
) -> Result<i32, sqlx::Error> {
    sqlx::query_scalar::<_, i32>(
        "SELECT count(*)::int FROM runs \
         WHERE org_id = $1 AND created_by = $2 AND replay_mode = 'validation' \
           AND created_at > now() - interval '1 hour'",
    )
    .bind(org_id)
    .bind(created_by)
    .fetch_one(pool)
    .await
}

pub async fn count_recent_draft_qualifications(
    pool: &PgPool,
    org_id: &str,
    created_by: &str,
) -> Result<i32, sqlx::Error> {
    sqlx::query_scalar::<_, i32>(
        "SELECT count(*)::int FROM draft_qualifications \
         WHERE org_id = $1 AND created_by = $2 AND created_at > now() - interval '1 hour'",
    )
    .bind(org_id)
    .bind(created_by)
    .fetch_one(pool)
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn insert_draft_qualification(
    pool: &PgPool,
    id: &str,
    org_id: &str,
    draft_id: &str,
    digest: &str,
    status: &str,
    checks: &Value,
    fixture_runs: &Value,
    created_by: &str,
    completed_at: Option<DateTime<Utc>>,
) -> Result<crate::publish_requests::DraftQualificationRow, sqlx::Error> {
    sqlx::query_as::<_, crate::publish_requests::DraftQualificationRow>(
        "INSERT INTO draft_qualifications (id, org_id, draft_id, digest, status, checks, fixture_runs, created_by, completed_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
         RETURNING id, org_id, draft_id, digest, status, checks, fixture_runs, created_at",
    )
    .bind(id)
    .bind(org_id)
    .bind(draft_id)
    .bind(digest)
    .bind(status)
    .bind(Json(checks))
    .bind(Json(fixture_runs))
    .bind(created_by)
    .bind(completed_at)
    .fetch_one(pool)
    .await
}

pub async fn try_advisory_xact_lock_publish_workflow(
    conn: &mut PgConnection,
    org_id: &str,
    workflow_id: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar::<_, bool>(
        "SELECT pg_try_advisory_xact_lock(hashtextextended('publish_workflow:' || $1 || ':' || $2, 0))",
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_one(conn)
    .await
}

pub async fn supersede_publish_requests_tx(
    conn: &mut PgConnection,
    org_id: &str,
    workflow_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE publish_requests SET status = 'superseded' \
         WHERE org_id = $1 AND workflow_id = $2 AND status = 'pending'",
    )
    .bind(org_id)
    .bind(workflow_id)
    .execute(conn)
    .await
    .map(|_| ())
}

#[allow(clippy::too_many_arguments)]
pub async fn insert_publish_request_tx(
    conn: &mut PgConnection,
    id: &str,
    org_id: &str,
    workflow_id: &str,
    draft_id: &str,
    qualification_id: &str,
    reasons: &[String],
    requested_by: &str,
    on_behalf_of: &str,
    drafted_by: &str,
    scope_tag: Option<&str>,
    expires_at: DateTime<Utc>,
) -> Result<crate::publish_requests::PublishRequestRow, sqlx::Error> {
    sqlx::query_as::<_, crate::publish_requests::PublishRequestRow>(
        "INSERT INTO publish_requests (id, org_id, workflow_id, draft_id, qualification_id, reasons, \
                                       requested_by, on_behalf_of, drafted_by, scope_tag, expires_at) \
         VALUES ($1, $2, $3, $4, $5, $6::text[], $7, $8, $9, $10, $11) \
         RETURNING id, org_id, workflow_id, draft_id, qualification_id, reasons, \
                   requested_by, on_behalf_of, drafted_by, scope_tag, status, \
                   decided_by, decided_at, published_version_id, decision_reason, expires_at, created_at",
    )
    .bind(id)
    .bind(org_id)
    .bind(workflow_id)
    .bind(draft_id)
    .bind(qualification_id)
    .bind(reasons)
    .bind(requested_by)
    .bind(on_behalf_of)
    .bind(drafted_by)
    .bind(scope_tag)
    .bind(expires_at)
    .fetch_one(conn)
    .await
}

pub async fn get_publish_request_by_id(
    pool: &PgPool,
    org_id: &str,
    id: &str,
) -> Result<Option<crate::publish_requests::PublishRequestRow>, sqlx::Error> {
    sqlx::query_as::<_, crate::publish_requests::PublishRequestRow>(
        "SELECT id, org_id, workflow_id, draft_id, qualification_id, reasons, \
                requested_by, on_behalf_of, drafted_by, scope_tag, status, \
                decided_by, decided_at, published_version_id, decision_reason, expires_at, created_at \
         FROM publish_requests WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(pool)
    .await
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct RecoveryCaseArtifactPayloadRow {
    pub id: String,
    pub kind: String,
    pub payload_json: Json<Box<RawValue>>,
}

pub async fn get_recovery_case_artifact_for_case(
    pool: &PgPool,
    org_id: &str,
    case_id: &str,
    artifact_id: &str,
) -> Result<Option<RecoveryCaseArtifactPayloadRow>, sqlx::Error> {
    sqlx::query_as::<_, RecoveryCaseArtifactPayloadRow>(
        "SELECT id, kind, payload_json FROM recovery_case_artifacts \
         WHERE org_id = $1 AND case_id = $2 AND id = $3",
    )
    .bind(org_id)
    .bind(case_id)
    .bind(artifact_id)
    .fetch_optional(pool)
    .await
}
