use chrono::{DateTime, Utc};
use serde_json::value::RawValue;
use serde_json::Value;
use sqlx::types::Json;
use sqlx::{FromRow, PgConnection, PgPool};

#[derive(Debug, Clone, FromRow)]
pub struct OrgConfigRow {
    pub key: String,
    pub value_json: Json<Value>,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct WorkflowMetadataRow {
    pub id: String,
    pub org_id: String,
    pub workflow_id: String,
    pub owners: Json<Value>,
    pub tags: Json<Value>,
    pub description: Option<String>,
    pub slack_channel: Option<String>,
    pub linear_project: Option<String>,
    pub severity_default: Option<String>,
    pub folder: Option<String>,
    pub runbook_markdown: Option<String>,
    pub ai_guidance_markdown: Option<String>,
    pub created_by: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct WorkflowReliabilityRow {
    pub version: i32,
    pub slo_json: Option<Json<Box<RawValue>>>,
    pub upstream_health_sources: Option<Json<Box<RawValue>>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct WorkflowInputPresetRow {
    pub id: String,
    pub name: String,
    pub input_json: Json<Box<RawValue>>,
    pub created_by: Option<String>,
    pub updated_at: DateTime<Utc>,
}

pub struct UpsertOrgConfig<'a> {
    pub id: &'a str,
    pub org_id: &'a str,
    pub key: &'a str,
    pub value_json: &'a Value,
    pub category: &'a str,
    pub description: &'a str,
    pub value_type: &'a str,
    pub updated_by: Option<&'a str>,
}

pub struct UpsertWorkflowMeta<'a> {
    pub id: &'a str,
    pub org_id: &'a str,
    pub workflow_id: &'a str,
    pub owners: &'a Value,
    pub tags: &'a Value,
    pub description: Option<&'a str>,
    pub slack_channel: Option<&'a str>,
    pub linear_project: Option<&'a str>,
    pub severity_default: Option<&'a str>,
    pub folder: Option<&'a str>,
    pub runbook_markdown: Option<&'a str>,
    pub ai_guidance_markdown: Option<&'a str>,
    pub created_by: Option<&'a str>,
}

pub async fn list_org_config_rows(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<OrgConfigRow>, sqlx::Error> {
    sqlx::query_as::<_, OrgConfigRow>(
        r#"
        SELECT key, value_json, updated_at
        FROM org_configs
        WHERE org_id = $1
        LIMIT 200
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

pub async fn upsert_org_config_value(
    pool: &PgPool,
    params: UpsertOrgConfig<'_>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        INSERT INTO org_configs (id, org_id, key, value_json, category, description, value_type, updated_by, updated_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, now())
        ON CONFLICT (org_id, key)
        DO UPDATE SET value_json = EXCLUDED.value_json, updated_by = EXCLUDED.updated_by, updated_at = now()
        "#,
    )
    .bind(params.id)
    .bind(params.org_id)
    .bind(params.key)
    .bind(Json(params.value_json))
    .bind(params.category)
    .bind(params.description)
    .bind(params.value_type)
    .bind(params.updated_by)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn owns_active_workflow(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
) -> Result<bool, sqlx::Error> {
    let exists: Option<bool> = sqlx::query_scalar(
        r#"
        SELECT deleted_at IS NULL
        FROM workflows
        WHERE org_id = $1 AND id = $2
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_optional(pool)
    .await?;
    Ok(exists == Some(true))
}

pub async fn get_workflow_metadata(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
) -> Result<Option<WorkflowMetadataRow>, sqlx::Error> {
    sqlx::query_as::<_, WorkflowMetadataRow>(
        r#"
        SELECT id, org_id, workflow_id, owners, tags, description,
               slack_channel, linear_project, severity_default, folder,
               runbook_markdown, ai_guidance_markdown, created_by, created_at, updated_at
        FROM workflow_metadata
        WHERE org_id = $1 AND workflow_id = $2
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_optional(pool)
    .await
}

pub async fn upsert_workflow_metadata(
    pool: &PgPool,
    p: UpsertWorkflowMeta<'_>,
) -> Result<WorkflowMetadataRow, sqlx::Error> {
    sqlx::query_as::<_, WorkflowMetadataRow>(
        r#"
        INSERT INTO workflow_metadata (
            id, org_id, workflow_id, owners, tags, description,
            slack_channel, linear_project, severity_default,
            folder, runbook_markdown, ai_guidance_markdown, created_by
        )
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
        ON CONFLICT (org_id, workflow_id) DO UPDATE SET
          owners = excluded.owners,
          tags = excluded.tags,
          description = excluded.description,
          slack_channel = excluded.slack_channel,
          linear_project = excluded.linear_project,
          severity_default = excluded.severity_default,
          folder = excluded.folder,
          runbook_markdown = excluded.runbook_markdown,
          ai_guidance_markdown = excluded.ai_guidance_markdown,
          updated_at = now()
        RETURNING id, org_id, workflow_id, owners, tags, description,
                  slack_channel, linear_project, severity_default, folder,
                  runbook_markdown, ai_guidance_markdown, created_by, created_at, updated_at
        "#,
    )
    .bind(p.id)
    .bind(p.org_id)
    .bind(p.workflow_id)
    .bind(Json(p.owners))
    .bind(Json(p.tags))
    .bind(p.description)
    .bind(p.slack_channel)
    .bind(p.linear_project)
    .bind(p.severity_default)
    .bind(p.folder)
    .bind(p.runbook_markdown)
    .bind(p.ai_guidance_markdown)
    .bind(p.created_by)
    .fetch_one(pool)
    .await
}

pub async fn set_workflow_folder_only(
    pool: &PgPool,
    id: &str,
    org_id: &str,
    workflow_id: &str,
    folder: Option<&str>,
    created_by: Option<&str>,
) -> Result<WorkflowMetadataRow, sqlx::Error> {
    sqlx::query_as::<_, WorkflowMetadataRow>(
        r#"
        INSERT INTO workflow_metadata (id, org_id, workflow_id, folder, created_by)
        VALUES ($1, $2, $3, $4, $5)
        ON CONFLICT (org_id, workflow_id) DO UPDATE SET
          folder = excluded.folder, updated_at = now()
        RETURNING id, org_id, workflow_id, owners, tags, description,
                  slack_channel, linear_project, severity_default, folder,
                  runbook_markdown, ai_guidance_markdown, created_by, created_at, updated_at
        "#,
    )
    .bind(id)
    .bind(org_id)
    .bind(workflow_id)
    .bind(folder)
    .bind(created_by)
    .fetch_one(pool)
    .await
}

pub async fn set_workflow_tags_only(
    pool: &PgPool,
    id: &str,
    org_id: &str,
    workflow_id: &str,
    tags: &Value,
    created_by: Option<&str>,
) -> Result<WorkflowMetadataRow, sqlx::Error> {
    sqlx::query_as::<_, WorkflowMetadataRow>(
        r#"
        INSERT INTO workflow_metadata (id, org_id, workflow_id, tags, created_by)
        VALUES ($1, $2, $3, $4, $5)
        ON CONFLICT (org_id, workflow_id) DO UPDATE SET
          tags = excluded.tags, updated_at = now()
        RETURNING id, org_id, workflow_id, owners, tags, description,
                  slack_channel, linear_project, severity_default, folder,
                  runbook_markdown, ai_guidance_markdown, created_by, created_at, updated_at
        "#,
    )
    .bind(id)
    .bind(org_id)
    .bind(workflow_id)
    .bind(Json(tags))
    .bind(created_by)
    .fetch_one(pool)
    .await
}

pub async fn list_distinct_workflow_tags(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        r#"
        SELECT DISTINCT jsonb_array_elements_text(m.tags)::text AS tag
        FROM workflow_metadata m
        JOIN workflows w ON w.id = m.workflow_id AND w.org_id = m.org_id
        WHERE m.org_id = $1 AND w.deleted_at IS NULL
        ORDER BY tag ASC
        LIMIT 200
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

pub async fn list_distinct_workflow_folders(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        r#"
        SELECT DISTINCT m.folder::text AS folder
        FROM workflow_metadata m
        JOIN workflows w ON w.id = m.workflow_id AND w.org_id = m.org_id
        WHERE m.org_id = $1 AND m.folder IS NOT NULL AND w.deleted_at IS NULL
        ORDER BY folder ASC
        LIMIT 200
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

pub async fn rename_workflow_folder_bulk(
    pool: &PgPool,
    org_id: &str,
    from_folder: &str,
    to_folder: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        UPDATE workflow_metadata SET folder = $3, updated_at = now()
        WHERE org_id = $1 AND folder = $2
        "#,
    )
    .bind(org_id)
    .bind(from_folder)
    .bind(to_folder)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

pub async fn delete_workflow_folder_bulk(
    pool: &PgPool,
    org_id: &str,
    folder: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        UPDATE workflow_metadata SET folder = NULL, updated_at = now()
        WHERE org_id = $1 AND folder = $2
        "#,
    )
    .bind(org_id)
    .bind(folder)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

pub async fn list_owned_active_workflow_ids(
    pool: &PgPool,
    org_id: &str,
    ids: &[String],
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        r#"
        SELECT id FROM workflows
        WHERE org_id = $1 AND id = ANY($2::text[]) AND deleted_at IS NULL
        "#,
    )
    .bind(org_id)
    .bind(ids)
    .fetch_all(pool)
    .await
}

pub async fn set_workflow_folder_bulk(
    pool: &PgPool,
    org_id: &str,
    workflow_ids: &[String],
    folder: Option<&str>,
    created_by: Option<&str>,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        INSERT INTO workflow_metadata (id, org_id, workflow_id, folder, created_by)
        SELECT gen_random_uuid()::text, $1, workflow_id, $3, $4
        FROM unnest($2::text[]) AS workflow_id
        ON CONFLICT (org_id, workflow_id) DO UPDATE SET
          folder = excluded.folder, updated_at = now()
        "#,
    )
    .bind(org_id)
    .bind(workflow_ids)
    .bind(folder)
    .bind(created_by)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

pub async fn add_workflow_tag_bulk(
    pool: &PgPool,
    org_id: &str,
    workflow_ids: &[String],
    tag: &str,
    created_by: Option<&str>,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        INSERT INTO workflow_metadata (id, org_id, workflow_id, tags, created_by)
        SELECT gen_random_uuid()::text, $1, workflow_id, jsonb_build_array($3::text), $4
        FROM unnest($2::text[]) AS workflow_id
        ON CONFLICT (org_id, workflow_id) DO UPDATE SET
          tags = CASE
            WHEN workflow_metadata.tags @> jsonb_build_array($3::text)
              THEN workflow_metadata.tags
            ELSE workflow_metadata.tags || jsonb_build_array($3::text)
          END,
          updated_at = now()
        "#,
    )
    .bind(org_id)
    .bind(workflow_ids)
    .bind(tag)
    .bind(created_by)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

pub async fn remove_workflow_tag_bulk(
    pool: &PgPool,
    org_id: &str,
    workflow_ids: &[String],
    tag: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        UPDATE workflow_metadata
        SET tags = COALESCE((
              SELECT jsonb_agg(existing)
              FROM jsonb_array_elements_text(workflow_metadata.tags) AS existing
              WHERE existing <> $3::text), '[]'::jsonb),
            updated_at = now()
        WHERE org_id = $1
          AND workflow_id = ANY($2::text[])
          AND workflow_metadata.tags @> jsonb_build_array($3::text)
        "#,
    )
    .bind(org_id)
    .bind(workflow_ids)
    .bind(tag)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

pub async fn rename_workflow_tag_bulk(
    pool: &PgPool,
    org_id: &str,
    from_tag: &str,
    to_tag: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        UPDATE workflow_metadata
        SET tags = (tags - $2::text) || to_jsonb($3::text),
            updated_at = now()
        WHERE org_id = $1 AND tags ? $2::text
        "#,
    )
    .bind(org_id)
    .bind(from_tag)
    .bind(to_tag)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

pub async fn delete_workflow_tag_bulk(
    pool: &PgPool,
    org_id: &str,
    tag: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        UPDATE workflow_metadata
        SET tags = tags - $2::text, updated_at = now()
        WHERE org_id = $1 AND tags ? $2::text
        "#,
    )
    .bind(org_id)
    .bind(tag)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

pub async fn lock_workflow_for_rollout_tx(
    conn: &mut PgConnection,
    org_id: &str,
    workflow_id: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        r#"
        SELECT id FROM workflows
        WHERE org_id = $1 AND id = $2 AND deleted_at IS NULL
        FOR UPDATE
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_optional(conn)
    .await
}

pub async fn get_latest_workflow_reliability_tx(
    conn: &mut PgConnection,
    org_id: &str,
    workflow_id: &str,
) -> Result<Option<WorkflowReliabilityRow>, sqlx::Error> {
    sqlx::query_as::<_, WorkflowReliabilityRow>(
        r#"
        SELECT version, slo_json, upstream_health_sources
        FROM workflow_versions
        WHERE workflow_id = $2 AND org_id = $1
        ORDER BY version DESC
        LIMIT 1
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_optional(conn)
    .await
}

pub async fn set_latest_workflow_slo_tx(
    conn: &mut PgConnection,
    org_id: &str,
    workflow_id: &str,
    slo_json: &Value,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        r#"
        UPDATE workflow_versions AS wv SET slo_json = $3
        WHERE wv.id = (
          SELECT latest.id FROM workflow_versions AS latest
          WHERE latest.org_id = $1 AND latest.workflow_id = $2
          ORDER BY latest.version DESC LIMIT 1
        )
        RETURNING wv.id
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .bind(Json(slo_json))
    .fetch_optional(conn)
    .await
}

pub async fn set_latest_workflow_upstream_sources_tx(
    conn: &mut PgConnection,
    org_id: &str,
    workflow_id: &str,
    sources: &Value,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        r#"
        UPDATE workflow_versions AS wv SET upstream_health_sources = $3
        WHERE wv.id = (
          SELECT latest.id FROM workflow_versions AS latest
          WHERE latest.org_id = $1 AND latest.workflow_id = $2
          ORDER BY latest.version DESC LIMIT 1
        )
        RETURNING wv.id
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .bind(Json(sources))
    .fetch_optional(conn)
    .await
}

pub async fn resume_upstream_paused_workflows_tx(
    conn: &mut PgConnection,
    org_id: &str,
    workflow_id: Option<&str>,
    source_name: Option<&str>,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        r#"
        UPDATE workflows AS w
        SET status = 'active', paused_reason = NULL
        WHERE w.org_id = $1
          AND ($2::text IS NULL OR w.id = $2::text)
          AND w.deleted_at IS NULL
          AND w.status = 'paused_upstream_degraded'
          AND ($3::text IS NULL OR (
            SELECT v.upstream_health_sources FROM workflow_versions AS v
            WHERE v.org_id = w.org_id AND v.workflow_id = w.id
            ORDER BY v.version DESC LIMIT 1
          ) @> jsonb_build_array($3::text))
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
    .bind(org_id)
    .bind(workflow_id)
    .bind(source_name)
    .fetch_all(conn)
    .await
}

pub async fn list_workflow_input_presets(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
) -> Result<Vec<WorkflowInputPresetRow>, sqlx::Error> {
    sqlx::query_as::<_, WorkflowInputPresetRow>(
        r#"
        SELECT id, name, input_json, created_by, updated_at
        FROM workflow_input_presets
        WHERE org_id = $1 AND workflow_id = $2
        ORDER BY name
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_all(pool)
    .await
}

pub async fn acquire_workflow_input_preset_lock_tx(
    conn: &mut PgConnection,
    org_id: &str,
    workflow_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        SELECT pg_advisory_xact_lock(hashtextextended(
          $1::text || E'\x1f' || $2::text || E'\x1finput-presets', 0))
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn count_workflow_input_presets_tx(
    conn: &mut PgConnection,
    org_id: &str,
    workflow_id: &str,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        r#"
        SELECT count(*) FROM workflow_input_presets
        WHERE org_id = $1 AND workflow_id = $2
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_one(conn)
    .await
}

pub async fn workflow_input_preset_exists_tx(
    conn: &mut PgConnection,
    org_id: &str,
    workflow_id: &str,
    name: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        r#"
        SELECT EXISTS (
          SELECT 1 FROM workflow_input_presets
          WHERE org_id = $1 AND workflow_id = $2 AND name = $3
        )
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .bind(name)
    .fetch_one(conn)
    .await
}

pub async fn upsert_workflow_input_preset_tx(
    conn: &mut PgConnection,
    id: &str,
    org_id: &str,
    workflow_id: &str,
    name: &str,
    input_json: &Value,
    created_by: Option<&str>,
) -> Result<WorkflowInputPresetRow, sqlx::Error> {
    sqlx::query_as::<_, WorkflowInputPresetRow>(
        r#"
        INSERT INTO workflow_input_presets (id, org_id, workflow_id, name, input_json, created_by)
        VALUES ($1, $2, $3, $4, $5, $6)
        ON CONFLICT (org_id, workflow_id, name) DO UPDATE SET
          input_json = excluded.input_json, updated_at = now()
        RETURNING id, name, input_json, created_by, updated_at
        "#,
    )
    .bind(id)
    .bind(org_id)
    .bind(workflow_id)
    .bind(name)
    .bind(Json(input_json))
    .bind(created_by)
    .fetch_one(conn)
    .await
}

pub async fn delete_workflow_input_preset(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
    name: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        DELETE FROM workflow_input_presets
        WHERE org_id = $1 AND workflow_id = $2 AND name = $3
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .bind(name)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}
