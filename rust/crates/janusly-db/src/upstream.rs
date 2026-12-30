use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::types::Json;
use sqlx::{FromRow, PgConnection, PgPool};

#[derive(Debug, Clone, FromRow)]
pub struct UpstreamHealthSourceRow {
    pub id: String,
    pub org_id: String,
    pub name: String,
    pub kind: String,
    pub url: String,
    pub expected_components: Json<Value>,
    pub check_interval_seconds: i32,
    pub consecutive_failures: i32,
    pub failure_threshold: i32,
    pub enabled: bool,
    pub last_status: Option<String>,
    pub last_degraded: bool,
    pub last_checked_at: Option<DateTime<Utc>>,
    pub last_error_reason: Option<String>,
    pub created_by: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct ProbeFailureCountsRow {
    pub consecutive_failures: i32,
    pub failure_threshold: i32,
}

pub struct NewUpstreamSource<'a> {
    pub id: &'a str,
    pub org_id: &'a str,
    pub name: &'a str,
    pub kind: &'a str,
    pub url: &'a str,
    pub expected_components: &'a Value,
    pub check_interval_seconds: i32,
    pub failure_threshold: i32,
    pub enabled: bool,
    pub created_by: Option<&'a str>,
}

pub struct UpdateUpstreamSource<'a> {
    pub org_id: &'a str,
    pub id: &'a str,
    pub name: &'a str,
    pub kind: &'a str,
    pub url: &'a str,
    pub expected_components: &'a Value,
    pub check_interval_seconds: i32,
    pub failure_threshold: Option<i32>,
    pub enabled: bool,
    pub recheck: bool,
}

pub async fn list_upstream_health_sources(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<UpstreamHealthSourceRow>, sqlx::Error> {
    sqlx::query_as::<_, UpstreamHealthSourceRow>(
        r#"
        SELECT id, org_id, name, kind, url, expected_components,
               check_interval_seconds, consecutive_failures, failure_threshold,
               enabled, last_status, last_degraded, last_checked_at,
               last_error_reason, created_by, created_at, updated_at
        FROM upstream_health_sources
        WHERE org_id = $1
        ORDER BY lower(name)
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

pub async fn get_upstream_health_source(
    pool: &PgPool,
    org_id: &str,
    id: &str,
) -> Result<Option<UpstreamHealthSourceRow>, sqlx::Error> {
    sqlx::query_as::<_, UpstreamHealthSourceRow>(
        r#"
        SELECT id, org_id, name, kind, url, expected_components,
               check_interval_seconds, consecutive_failures, failure_threshold,
               enabled, last_status, last_degraded, last_checked_at,
               last_error_reason, created_by, created_at, updated_at
        FROM upstream_health_sources
        WHERE org_id = $1 AND id = $2
        "#,
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(pool)
    .await
}

pub async fn insert_upstream_health_source(
    pool: &PgPool,
    p: NewUpstreamSource<'_>,
) -> Result<UpstreamHealthSourceRow, sqlx::Error> {
    sqlx::query_as::<_, UpstreamHealthSourceRow>(
        r#"
        INSERT INTO upstream_health_sources (
            id, org_id, name, kind, url, expected_components,
            check_interval_seconds, failure_threshold, enabled, created_by
        )
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
        RETURNING id, org_id, name, kind, url, expected_components,
                  check_interval_seconds, consecutive_failures, failure_threshold,
                  enabled, last_status, last_degraded, last_checked_at,
                  last_error_reason, created_by, created_at, updated_at
        "#,
    )
    .bind(p.id)
    .bind(p.org_id)
    .bind(p.name)
    .bind(p.kind)
    .bind(p.url)
    .bind(Json(p.expected_components))
    .bind(p.check_interval_seconds)
    .bind(p.failure_threshold)
    .bind(p.enabled)
    .bind(p.created_by)
    .fetch_one(pool)
    .await
}

pub async fn lock_upstream_health_source_tx(
    conn: &mut PgConnection,
    org_id: &str,
    id: &str,
) -> Result<Option<UpstreamHealthSourceRow>, sqlx::Error> {
    sqlx::query_as::<_, UpstreamHealthSourceRow>(
        r#"
        SELECT id, org_id, name, kind, url, expected_components,
               check_interval_seconds, consecutive_failures, failure_threshold,
               enabled, last_status, last_degraded, last_checked_at,
               last_error_reason, created_by, created_at, updated_at
        FROM upstream_health_sources
        WHERE org_id = $1 AND id = $2
        FOR UPDATE
        "#,
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(conn)
    .await
}

pub async fn update_upstream_health_source_tx(
    conn: &mut PgConnection,
    p: UpdateUpstreamSource<'_>,
) -> Result<Option<UpstreamHealthSourceRow>, sqlx::Error> {
    sqlx::query_as::<_, UpstreamHealthSourceRow>(
        r#"
        UPDATE upstream_health_sources
        SET name = $3,
            kind = $4,
            url = $5,
            expected_components = $6,
            check_interval_seconds = $7,
            failure_threshold = COALESCE($8, failure_threshold),
            enabled = $9,
            last_degraded = last_degraded AND enabled = $9,
            last_status = CASE WHEN enabled = $9 AND (last_degraded OR NOT $10::boolean) THEN last_status END,
            last_checked_at = CASE WHEN NOT $10::boolean THEN last_checked_at END,
            last_error_reason = CASE WHEN NOT $10::boolean THEN last_error_reason END,
            consecutive_failures = CASE WHEN $10::boolean THEN 0 ELSE consecutive_failures END,
            updated_at = now()
        WHERE org_id = $1 AND id = $2
        RETURNING id, org_id, name, kind, url, expected_components,
                  check_interval_seconds, consecutive_failures, failure_threshold,
                  enabled, last_status, last_degraded, last_checked_at,
                  last_error_reason, created_by, created_at, updated_at
        "#,
    )
    .bind(p.org_id)
    .bind(p.id)
    .bind(p.name)
    .bind(p.kind)
    .bind(p.url)
    .bind(Json(p.expected_components))
    .bind(p.check_interval_seconds)
    .bind(p.failure_threshold)
    .bind(p.enabled)
    .bind(p.recheck)
    .fetch_optional(conn)
    .await
}

pub async fn delete_upstream_health_source_tx(
    conn: &mut PgConnection,
    org_id: &str,
    id: &str,
) -> Result<Option<UpstreamHealthSourceRow>, sqlx::Error> {
    sqlx::query_as::<_, UpstreamHealthSourceRow>(
        r#"
        DELETE FROM upstream_health_sources
        WHERE org_id = $1 AND id = $2
        RETURNING id, org_id, name, kind, url, expected_components,
                  check_interval_seconds, consecutive_failures, failure_threshold,
                  enabled, last_status, last_degraded, last_checked_at,
                  last_error_reason, created_by, created_at, updated_at
        "#,
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(conn)
    .await
}

pub async fn record_upstream_status_tx(
    conn: &mut PgConnection,
    org_id: &str,
    id: &str,
    last_status: &str,
    last_degraded: bool,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        UPDATE upstream_health_sources
        SET last_status = $3,
            last_degraded = $4,
            last_checked_at = now(),
            last_error_reason = NULL,
            consecutive_failures = CASE WHEN $4::boolean THEN consecutive_failures ELSE 0 END,
            updated_at = now()
        WHERE org_id = $1 AND id = $2
        "#,
    )
    .bind(org_id)
    .bind(id)
    .bind(last_status)
    .bind(last_degraded)
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn increment_upstream_probe_failure_tx(
    conn: &mut PgConnection,
    org_id: &str,
    id: &str,
    last_error_reason: Option<&str>,
) -> Result<ProbeFailureCountsRow, sqlx::Error> {
    sqlx::query_as::<_, ProbeFailureCountsRow>(
        r#"
        UPDATE upstream_health_sources
        SET consecutive_failures = LEAST(consecutive_failures + 1, 1000000),
            last_checked_at = now(),
            last_error_reason = $3,
            updated_at = now()
        WHERE org_id = $1 AND id = $2
        RETURNING consecutive_failures, failure_threshold
        "#,
    )
    .bind(org_id)
    .bind(id)
    .bind(last_error_reason)
    .fetch_one(conn)
    .await
}

pub async fn record_upstream_poll_error_tx(
    conn: &mut PgConnection,
    org_id: &str,
    id: &str,
    last_error_reason: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        UPDATE upstream_health_sources
        SET last_checked_at = now(), last_error_reason = $3, updated_at = now()
        WHERE org_id = $1 AND id = $2
        "#,
    )
    .bind(org_id)
    .bind(id)
    .bind(last_error_reason)
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn pause_workflows_for_upstream_tx(
    conn: &mut PgConnection,
    org_id: &str,
    source_name: &str,
    paused_reason: &str,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        r#"
        UPDATE workflows AS w
        SET status = 'paused_upstream_degraded', paused_reason = $3
        WHERE w.org_id = $1
          AND w.deleted_at IS NULL
          AND w.status = 'active'
          AND (
            SELECT v.upstream_health_sources FROM workflow_versions AS v
            WHERE v.org_id = w.org_id AND v.workflow_id = w.id
            ORDER BY v.version DESC LIMIT 1
          ) @> jsonb_build_array($2::text)
        RETURNING w.id
        "#,
    )
    .bind(org_id)
    .bind(source_name)
    .bind(paused_reason)
    .fetch_all(conn)
    .await
}

/// Stamping the clock inside the claim leaves the source not due for the
/// sweep of any other replica.
pub async fn claim_due_upstream_health_sources(
    pool: &PgPool,
    limit: i64,
) -> Result<Vec<UpstreamHealthSourceRow>, sqlx::Error> {
    sqlx::query_as::<_, UpstreamHealthSourceRow>(
        r#"
        UPDATE upstream_health_sources SET last_checked_at = now()
        FROM (
          SELECT due.id FROM upstream_health_sources AS due
          WHERE due.enabled = true
            AND (due.last_checked_at IS NULL
                 OR due.last_checked_at <= now() - make_interval(secs => due.check_interval_seconds))
          ORDER BY due.last_checked_at NULLS FIRST
          LIMIT $1
          FOR UPDATE SKIP LOCKED
        ) AS claimed
        WHERE upstream_health_sources.id = claimed.id
        RETURNING upstream_health_sources.id, upstream_health_sources.org_id, upstream_health_sources.name,
                  upstream_health_sources.kind, upstream_health_sources.url,
                  upstream_health_sources.expected_components,
                  upstream_health_sources.check_interval_seconds,
                  upstream_health_sources.consecutive_failures, upstream_health_sources.failure_threshold,
                  upstream_health_sources.enabled, upstream_health_sources.last_status,
                  upstream_health_sources.last_degraded, upstream_health_sources.last_checked_at,
                  upstream_health_sources.last_error_reason, upstream_health_sources.created_by,
                  upstream_health_sources.created_at, upstream_health_sources.updated_at
        "#,
    )
    .bind(limit)
    .fetch_all(pool)
    .await
}

#[derive(Debug, sqlx::FromRow)]
pub struct MissingPauseRow {
    pub org_id: String,
    pub id: String,
    pub source_name: String,
    pub source_kind: String,
    pub last_status: String,
}

/// Pauses every active workflow whose latest version watches a degraded source.
pub async fn pause_unpaused_upstream_workflows(
    pool: &PgPool,
) -> Result<Vec<MissingPauseRow>, sqlx::Error> {
    sqlx::query_as::<_, MissingPauseRow>(
        r#"
        UPDATE workflows AS w
        SET status = 'paused_upstream_degraded',
            paused_reason = 'Upstream "' || degraded.name || '" degraded (' || degraded.last_status || ')'
        FROM (
          SELECT DISTINCT ON (active.id) active.id, s.org_id, s.name, s.kind,
                 COALESCE(s.last_status, '') AS last_status
          FROM upstream_health_sources AS s
          JOIN workflows AS active
            ON active.org_id = s.org_id AND active.status = 'active' AND active.deleted_at IS NULL
          WHERE s.enabled AND s.last_degraded
            AND (
              SELECT v.upstream_health_sources FROM workflow_versions AS v
              WHERE v.org_id = active.org_id AND v.workflow_id = active.id
              ORDER BY v.version DESC LIMIT 1
            ) @> jsonb_build_array(s.name)
          ORDER BY active.id, s.name
        ) AS degraded
        WHERE w.org_id = degraded.org_id AND w.id = degraded.id AND w.status = 'active'
        RETURNING w.org_id, w.id, degraded.name AS source_name, degraded.kind AS source_kind,
                  degraded.last_status::text AS last_status
        "#,
    )
    .fetch_all(pool)
    .await
}

/// Lifts every upstream pause with no degraded source left. Returns the
/// organization and id of each workflow.
pub async fn resume_orphaned_upstream_pauses(
    pool: &PgPool,
) -> Result<Vec<(String, String)>, sqlx::Error> {
    sqlx::query_as(
        r#"
        UPDATE workflows AS w
        SET status = 'active', paused_reason = NULL
        WHERE w.deleted_at IS NULL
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
        RETURNING w.org_id, w.id
        "#,
    )
    .fetch_all(pool)
    .await
}
