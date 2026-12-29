use chrono::{DateTime, Utc};
use serde_json::value::RawValue;
use serde_json::Value;
use sqlx::types::Json;
use sqlx::{FromRow, PgConnection, PgPool};

use crate::prompts::HandoffRow;

/* --------------------------- Workflow AI Guidance ------------------------- */

pub async fn get_workflow_ai_guidance(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
) -> Result<Option<String>, sqlx::Error> {
    let row = sqlx::query_scalar::<_, Option<String>>(
        "SELECT ai_guidance_markdown FROM workflow_metadata \
         WHERE org_id = $1 AND workflow_id = $2",
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.flatten())
}

/* ------------------------------- Handoffs --------------------------------- */

pub async fn get_open_handoff_by_context_tx(
    conn: &mut PgConnection,
    org_id: &str,
    requested_by: &str,
    context_digest: &str,
) -> Result<Option<HandoffRow>, sqlx::Error> {
    sqlx::query_as::<_, HandoffRow>(
        "SELECT id, org_id, kind, from_actor, requested_by, question, context, \
                workflow_id, draft_name, status, answered_by, answer, answered_at, \
                outcome, created_at \
         FROM handoffs \
         WHERE org_id = $1 AND requested_by = $2 \
           AND context_digest = $3 AND status = 'open'",
    )
    .bind(org_id)
    .bind(requested_by)
    .bind(context_digest)
    .fetch_optional(conn)
    .await
}

pub async fn try_advisory_xact_lock_tx(
    conn: &mut PgConnection,
    lock_key: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar::<_, bool>("SELECT pg_try_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(lock_key)
        .fetch_one(conn)
        .await
}

pub async fn count_open_handoffs_by_requester_tx(
    conn: &mut PgConnection,
    org_id: &str,
    requested_by: &str,
) -> Result<i32, sqlx::Error> {
    sqlx::query_scalar::<_, i32>(
        "SELECT count(*)::int FROM handoffs \
         WHERE org_id = $1 AND requested_by = $2 AND status = 'open'",
    )
    .bind(org_id)
    .bind(requested_by)
    .fetch_one(conn)
    .await
}

pub struct NewHandoff<'a> {
    pub id: &'a str,
    pub org_id: &'a str,
    pub kind: &'a str,
    pub from_actor: &'a str,
    pub requested_by: &'a str,
    pub question: &'a str,
    pub context: &'a Value,
    pub context_digest: &'a str,
    pub workflow_id: Option<&'a str>,
    pub draft_name: Option<&'a str>,
}

pub async fn insert_handoff_tx(
    conn: &mut PgConnection,
    p: NewHandoff<'_>,
) -> Result<Option<HandoffRow>, sqlx::Error> {
    sqlx::query_as::<_, HandoffRow>(
        "INSERT INTO handoffs (id, org_id, kind, from_actor, requested_by, question, context, \
                               context_digest, workflow_id, draft_name) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) \
         ON CONFLICT (org_id, requested_by, context_digest) WHERE status = 'open' DO NOTHING \
         RETURNING id, org_id, kind, from_actor, requested_by, question, context, \
                   workflow_id, draft_name, status, answered_by, answer, answered_at, \
                   outcome, created_at",
    )
    .bind(p.id)
    .bind(p.org_id)
    .bind(p.kind)
    .bind(p.from_actor)
    .bind(p.requested_by)
    .bind(p.question)
    .bind(Json(p.context))
    .bind(p.context_digest)
    .bind(p.workflow_id)
    .bind(p.draft_name)
    .fetch_optional(conn)
    .await
}

pub async fn answer_handoff_tx(
    conn: &mut PgConnection,
    org_id: &str,
    id: &str,
    answered_by: &str,
    answer: &str,
    outcome: &Value,
) -> Result<Option<HandoffRow>, sqlx::Error> {
    sqlx::query_as::<_, HandoffRow>(
        "UPDATE handoffs \
         SET status = 'answered', answered_by = $3, answer = $4, \
             answered_at = now(), outcome = $5 \
         WHERE org_id = $1 AND id = $2 AND status = 'open' \
         RETURNING id, org_id, kind, from_actor, requested_by, question, context, \
                   workflow_id, draft_name, status, answered_by, answer, answered_at, \
                   outcome, created_at",
    )
    .bind(org_id)
    .bind(id)
    .bind(answered_by)
    .bind(answer)
    .bind(Json(outcome))
    .fetch_optional(conn)
    .await
}

/* ------------------------- Authoring Experiences -------------------------- */

#[derive(Debug, Clone, FromRow)]
pub struct ExperienceConsentRow {
    pub key: String,
    pub value_json: Json<Value>,
}

pub async fn lock_authoring_experience_consent_tx(
    conn: &mut PgConnection,
    org_id: &str,
    exclusive: bool,
) -> Result<Vec<ExperienceConsentRow>, sqlx::Error> {
    let sql = if exclusive {
        "SELECT key, value_json FROM org_configs \
         WHERE org_id = $1 AND key IN ('ai.authoringExperienceEnabled','memory.enabled','memory.allowedKinds','memory.retentionDaysByKind') \
         ORDER BY key FOR UPDATE"
    } else {
        "SELECT key, value_json FROM org_configs \
         WHERE org_id = $1 AND key IN ('ai.authoringExperienceEnabled','memory.enabled','memory.allowedKinds','memory.retentionDaysByKind') \
         ORDER BY key FOR SHARE"
    };
    sqlx::query_as::<_, ExperienceConsentRow>(sql)
        .bind(org_id)
        .fetch_all(conn)
        .await
}

#[derive(Debug, Clone, FromRow)]
pub struct ExperienceVersionRow {
    pub id: String,
    pub version: i32,
    pub dag_json: Json<Box<RawValue>>,
    pub created_at: Option<DateTime<Utc>>,
}

pub async fn get_authoring_experience_version_tx(
    conn: &mut PgConnection,
    org_id: &str,
    workflow_id: &str,
    version_id: &str,
    as_of: DateTime<Utc>,
) -> Result<Option<ExperienceVersionRow>, sqlx::Error> {
    sqlx::query_as::<_, ExperienceVersionRow>(
        "SELECT v.id, v.version, v.dag_json, v.created_at \
         FROM workflow_versions v \
         JOIN workflows w ON w.org_id = v.org_id AND w.id = v.workflow_id \
         WHERE v.org_id = $1 AND v.workflow_id = $2 AND v.id = $3 AND w.deleted_at IS NULL \
           AND v.created_at <= $4::timestamptz \
           AND octet_length(v.dag_json::text) <= 2097152 \
         FOR SHARE OF w, v",
    )
    .bind(org_id)
    .bind(workflow_id)
    .bind(version_id)
    .bind(as_of)
    .fetch_optional(conn)
    .await
}

pub async fn delete_expired_authoring_experience_source_tx(
    conn: &mut PgConnection,
    org_id: &str,
    workflow_id: &str,
    workflow_version_id: &str,
    brief_key: &str,
    as_of: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "DELETE FROM authoring_experiences \
         WHERE org_id = $1 AND workflow_id = $2 AND workflow_version_id = $3 AND brief_key = $4 \
           AND retain_until <= $5::timestamptz",
    )
    .bind(org_id)
    .bind(workflow_id)
    .bind(workflow_version_id)
    .bind(brief_key)
    .bind(as_of)
    .execute(conn)
    .await?;
    Ok(())
}

#[derive(Debug, Clone, FromRow)]
pub struct AuthoringExperienceRow {
    pub id: String,
    pub workflow_id: String,
    pub workflow_version_id: String,
    pub policy_version: String,
    pub registered_at: DateTime<Utc>,
    pub retain_until: DateTime<Utc>,
}

pub struct NewAuthoringExperience<'a> {
    pub id: &'a str,
    pub org_id: &'a str,
    pub workflow_id: &'a str,
    pub workflow_version_id: &'a str,
    pub brief_key: &'a str,
    pub brief_json: &'a Value,
    pub policy_version: &'a str,
    pub registered_at: DateTime<Utc>,
    pub retain_until: DateTime<Utc>,
    pub created_by: &'a str,
}

pub async fn insert_authoring_experience_tx(
    conn: &mut PgConnection,
    p: NewAuthoringExperience<'_>,
) -> Result<Option<AuthoringExperienceRow>, sqlx::Error> {
    sqlx::query_as::<_, AuthoringExperienceRow>(
        "INSERT INTO authoring_experiences \
         (id, org_id, workflow_id, workflow_version_id, brief_key, brief_json, policy_version, \
          registered_at, retain_until, created_by) \
         SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9, $10 \
         WHERE octet_length($6::jsonb::text) <= 8192 \
         ON CONFLICT (org_id, workflow_id, workflow_version_id, brief_key, policy_version) \
         WHERE revoked_at IS NULL \
         DO UPDATE SET id = authoring_experiences.id \
         RETURNING id, workflow_id, workflow_version_id, policy_version, registered_at, retain_until",
    )
    .bind(p.id)
    .bind(p.org_id)
    .bind(p.workflow_id)
    .bind(p.workflow_version_id)
    .bind(p.brief_key)
    .bind(Json(p.brief_json))
    .bind(p.policy_version)
    .bind(p.registered_at)
    .bind(p.retain_until)
    .bind(p.created_by)
    .fetch_optional(conn)
    .await
}

#[derive(Debug, Clone, FromRow)]
pub struct ListedAuthoringExperienceRow {
    pub id: String,
    pub workflow_id: String,
    pub workflow_version_id: String,
    pub version: i32,
    pub policy_version: String,
    pub registered_at: DateTime<Utc>,
    pub retain_until: DateTime<Utc>,
}

pub async fn list_authoring_experiences_tx(
    conn: &mut PgConnection,
    org_id: &str,
    workflow_id: &str,
    as_of: DateTime<Utc>,
    limit: i64,
) -> Result<Vec<ListedAuthoringExperienceRow>, sqlx::Error> {
    sqlx::query_as::<_, ListedAuthoringExperienceRow>(
        "SELECT e.id, e.workflow_id, e.workflow_version_id, v.version, e.policy_version, \
                e.registered_at, e.retain_until \
         FROM authoring_experiences e \
         JOIN workflow_versions v ON v.org_id = e.org_id AND v.workflow_id = e.workflow_id AND v.id = e.workflow_version_id \
         JOIN workflows w ON w.org_id = e.org_id AND w.id = e.workflow_id \
         WHERE e.org_id = $1 AND e.workflow_id = $2 AND e.revoked_at IS NULL AND w.deleted_at IS NULL \
           AND e.schema_version = '1' AND e.policy_version = 'authoring-experience-v1' \
           AND e.registered_at <= $3::timestamptz AND v.created_at <= $3::timestamptz \
           AND e.retain_until > $3::timestamptz \
         ORDER BY e.registered_at DESC, e.id DESC \
         LIMIT $4",
    )
    .bind(org_id)
    .bind(workflow_id)
    .bind(as_of)
    .bind(limit)
    .fetch_all(conn)
    .await
}

#[derive(Debug, Clone, FromRow)]
pub struct ExperienceCandidateRow {
    pub id: String,
    pub org_id: String,
    pub workflow_id: String,
    pub workflow_version_id: String,
    pub version: i32,
    pub brief_key: String,
    pub policy_version: String,
    pub registered_at: DateTime<Utc>,
    pub version_created_at: Option<DateTime<Utc>>,
    pub retain_until: DateTime<Utc>,
    pub revoked_at: Option<DateTime<Utc>>,
    pub dag_json: Json<Box<RawValue>>,
}

pub async fn find_authoring_experience_candidates_tx(
    conn: &mut PgConnection,
    org_id: &str,
    brief_key: &str,
    as_of: DateTime<Utc>,
    limit: i64,
) -> Result<Vec<ExperienceCandidateRow>, sqlx::Error> {
    sqlx::query_as::<_, ExperienceCandidateRow>(
        "SELECT e.id, e.org_id, e.workflow_id, e.workflow_version_id, v.version, e.brief_key, \
                e.policy_version, e.registered_at, v.created_at AS version_created_at, \
                e.retain_until, e.revoked_at, v.dag_json \
         FROM authoring_experiences e \
         JOIN workflow_versions v ON v.org_id = e.org_id AND v.workflow_id = e.workflow_id AND v.id = e.workflow_version_id \
         JOIN workflows w ON w.org_id = e.org_id AND w.id = e.workflow_id \
         WHERE e.org_id = $1 AND e.brief_key = $2 \
           AND e.schema_version = '1' AND e.policy_version = 'authoring-experience-v1' \
           AND e.registered_at <= $3::timestamptz AND v.created_at <= $3::timestamptz \
           AND e.retain_until > $3::timestamptz \
           AND e.revoked_at IS NULL AND w.deleted_at IS NULL \
           AND octet_length(v.dag_json::text) <= 2097152 \
         ORDER BY e.registered_at DESC, e.id COLLATE \"C\" DESC \
         LIMIT $4 \
         FOR SHARE OF e, w, v",
    )
    .bind(org_id)
    .bind(brief_key)
    .bind(as_of)
    .bind(limit)
    .fetch_all(conn)
    .await
}

pub async fn revoke_authoring_experience(
    pool: &PgPool,
    org_id: &str,
    id: &str,
    as_of: DateTime<Utc>,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "UPDATE authoring_experiences SET revoked_at = $3::timestamptz \
         WHERE org_id = $1 AND id = $2 AND revoked_at IS NULL",
    )
    .bind(org_id)
    .bind(id)
    .bind(as_of)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

pub async fn authoring_experience_exists(
    pool: &PgPool,
    org_id: &str,
    id: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM authoring_experiences WHERE org_id = $1 AND id = $2)",
    )
    .bind(org_id)
    .bind(id)
    .fetch_one(pool)
    .await
}

pub async fn get_workflow_id_name(
    pool: &PgPool,
    org_id: &str,
    id: &str,
) -> Result<Option<(String, String)>, sqlx::Error> {
    sqlx::query_as::<_, (String, String)>(
        "SELECT id, name FROM workflows WHERE id = $1 AND org_id = $2 AND deleted_at IS NULL",
    )
    .bind(id)
    .bind(org_id)
    .fetch_optional(pool)
    .await
}
