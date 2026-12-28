use chrono::{DateTime, Utc};
use serde_json::value::RawValue;
use sqlx::types::Json;
use sqlx::{FromRow, PgConnection, PgPool};

#[derive(Debug, Clone, FromRow)]
pub struct CredentialRow {
    pub id: String,
    pub org_id: String,
    pub name: String,
    pub kind: String,
    pub secret_ref: String,
    pub metadata: Option<Json<Box<RawValue>>>,
    pub created_by: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
    pub expires_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct CredentialByOrgNameRow {
    pub id: String,
    pub org_id: String,
    pub name: String,
    pub kind: String,
    pub secret_ref: String,
    pub updated_at: Option<DateTime<Utc>>,
    pub expires_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct LockedCredentialRow {
    pub id: String,
    pub kind: String,
    pub secret_ref: String,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct CredentialSecretVersionRow {
    pub id: String,
    pub org_id: String,
    pub credential_id: String,
    pub version: i32,
    pub ciphertext: String,
    pub data_nonce: String,
    pub data_tag: String,
    pub wrapped_key: String,
    pub wrap_nonce: String,
    pub wrap_tag: String,
    pub key_version: i32,
}

#[derive(Debug, Clone, FromRow)]
pub struct LatestWorkflowDagRow {
    pub workflow_id: String,
    pub dag_json: Json<Box<RawValue>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct CredentialUsageRow {
    pub credential_name: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub ok: bool,
    pub error_message: Option<String>,
}

#[derive(Debug, Clone, FromRow)]
pub struct McpConnectionHealthRow {
    pub id: String,
    pub alias: String,
    pub transport: String,
    pub env_refs: Option<Json<Box<RawValue>>>,
    pub enabled: bool,
    pub status: String,
}

pub struct NewSecretVersion<'a> {
    pub id: &'a str,
    pub org_id: &'a str,
    pub credential_id: &'a str,
    pub version: i32,
    pub ciphertext: &'a str,
    pub data_nonce: &'a str,
    pub data_tag: &'a str,
    pub wrapped_key: &'a str,
    pub wrap_nonce: &'a str,
    pub wrap_tag: &'a str,
    pub key_version: i32,
    pub created_by: Option<&'a str>,
}

pub async fn list_credentials(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<CredentialRow>, sqlx::Error> {
    sqlx::query_as::<_, CredentialRow>(
        r#"
        SELECT id, org_id, name, kind, secret_ref, metadata, created_by, created_at, updated_at, expires_at
        FROM credentials
        WHERE org_id = $1
        ORDER BY name
        LIMIT 500
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

pub async fn get_credential_by_org_name(
    pool: &PgPool,
    org_id: &str,
    name: &str,
) -> Result<Option<CredentialByOrgNameRow>, sqlx::Error> {
    sqlx::query_as::<_, CredentialByOrgNameRow>(
        r#"
        SELECT id, org_id, name, kind, secret_ref, updated_at, expires_at
        FROM credentials
        WHERE org_id = $1 AND name = $2
        "#,
    )
    .bind(org_id)
    .bind(name)
    .fetch_optional(pool)
    .await
}

pub async fn get_credential_by_org_name_tx(
    conn: &mut PgConnection,
    org_id: &str,
    name: &str,
) -> Result<Option<CredentialByOrgNameRow>, sqlx::Error> {
    sqlx::query_as::<_, CredentialByOrgNameRow>(
        r#"
        SELECT id, org_id, name, kind, secret_ref, updated_at, expires_at
        FROM credentials
        WHERE org_id = $1 AND name = $2
        "#,
    )
    .bind(org_id)
    .bind(name)
    .fetch_optional(conn)
    .await
}

pub async fn lock_credential_by_name_tx(
    conn: &mut PgConnection,
    org_id: &str,
    name: &str,
) -> Result<Option<LockedCredentialRow>, sqlx::Error> {
    sqlx::query_as::<_, LockedCredentialRow>(
        r#"
        SELECT id, kind, secret_ref, updated_at
        FROM credentials
        WHERE org_id = $1 AND name = $2
        FOR UPDATE
        "#,
    )
    .bind(org_id)
    .bind(name)
    .fetch_optional(conn)
    .await
}

pub async fn next_credential_secret_version_tx(
    conn: &mut PgConnection,
    org_id: &str,
    credential_id: &str,
) -> Result<i32, sqlx::Error> {
    sqlx::query_scalar::<_, i32>(
        r#"
        SELECT (coalesce(max(version), 0) + 1)::int AS next_version
        FROM credential_secret_versions
        WHERE org_id = $1 AND credential_id = $2
        "#,
    )
    .bind(org_id)
    .bind(credential_id)
    .fetch_one(conn)
    .await
}

pub async fn insert_credential_secret_version_tx(
    conn: &mut PgConnection,
    row: NewSecretVersion<'_>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        INSERT INTO credential_secret_versions
          (id, org_id, credential_id, version, ciphertext, data_nonce, data_tag,
           wrapped_key, wrap_nonce, wrap_tag, key_version, created_by)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
        "#,
    )
    .bind(row.id)
    .bind(row.org_id)
    .bind(row.credential_id)
    .bind(row.version)
    .bind(row.ciphertext)
    .bind(row.data_nonce)
    .bind(row.data_tag)
    .bind(row.wrapped_key)
    .bind(row.wrap_nonce)
    .bind(row.wrap_tag)
    .bind(row.key_version)
    .bind(row.created_by)
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn get_credential_secret_version(
    pool: &PgPool,
    id: &str,
    org_id: &str,
) -> Result<Option<CredentialSecretVersionRow>, sqlx::Error> {
    sqlx::query_as::<_, CredentialSecretVersionRow>(
        r#"
        SELECT id, org_id, credential_id, version, ciphertext, data_nonce, data_tag,
               wrapped_key, wrap_nonce, wrap_tag, key_version
        FROM credential_secret_versions
        WHERE id = $1 AND org_id = $2 AND revoked_at IS NULL
        "#,
    )
    .bind(id)
    .bind(org_id)
    .fetch_optional(pool)
    .await
}

pub async fn revoke_credential_secret_version_tx(
    conn: &mut PgConnection,
    id: &str,
    org_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        UPDATE credential_secret_versions SET revoked_at = now()
        WHERE id = $1 AND org_id = $2 AND revoked_at IS NULL
        "#,
    )
    .bind(id)
    .bind(org_id)
    .execute(conn)
    .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn insert_credential_full_tx(
    conn: &mut PgConnection,
    id: &str,
    org_id: &str,
    name: &str,
    kind: &str,
    secret_ref: &str,
    metadata: &serde_json::Value,
    expires_at: Option<DateTime<Utc>>,
    created_by: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        INSERT INTO credentials (id, org_id, name, kind, secret_ref, metadata, expires_at, created_by)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
        "#,
    )
    .bind(id)
    .bind(org_id)
    .bind(name)
    .bind(kind)
    .bind(secret_ref)
    .bind(Json(metadata))
    .bind(expires_at)
    .bind(created_by)
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn rotate_credential_secret_ref_cas_tx(
    conn: &mut PgConnection,
    org_id: &str,
    name: &str,
    new_secret_ref: &str,
    if_match: DateTime<Utc>,
) -> Result<Option<DateTime<Utc>>, sqlx::Error> {
    sqlx::query_scalar::<_, DateTime<Utc>>(
        r#"
        UPDATE credentials SET secret_ref = $3, updated_at = now()
        WHERE org_id = $1 AND name = $2 AND updated_at = $4
        RETURNING updated_at
        "#,
    )
    .bind(org_id)
    .bind(name)
    .bind(new_secret_ref)
    .bind(if_match)
    .fetch_optional(conn)
    .await
}

pub async fn delete_credential_tx(
    conn: &mut PgConnection,
    org_id: &str,
    id: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        DELETE FROM credentials WHERE org_id = $1 AND id = $2
        "#,
    )
    .bind(org_id)
    .bind(id)
    .execute(conn)
    .await?;
    Ok(res.rows_affected())
}

pub async fn set_credential_expiry(
    pool: &PgPool,
    org_id: &str,
    name: &str,
    expires_at: Option<DateTime<Utc>>,
    if_match: Option<DateTime<Utc>>,
) -> Result<Option<DateTime<Utc>>, sqlx::Error> {
    sqlx::query_scalar::<_, DateTime<Utc>>(
        r#"
        UPDATE credentials SET expires_at = $3, updated_at = now()
        WHERE org_id = $1 AND name = $2
          AND ($4::timestamptz IS NULL OR updated_at = $4::timestamptz)
        RETURNING updated_at
        "#,
    )
    .bind(org_id)
    .bind(name)
    .bind(expires_at)
    .bind(if_match)
    .fetch_optional(pool)
    .await
}

pub struct NewAuditLog<'a> {
    pub id: &'a str,
    pub org_id: &'a str,
    pub user_id: Option<&'a str>,
    pub action: &'a str,
    pub target_type: Option<&'a str>,
    pub target_id: Option<&'a str>,
    pub metadata: &'a serde_json::Value,
}

pub async fn insert_audit_log_row_tx(
    conn: &mut PgConnection,
    row: NewAuditLog<'_>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        INSERT INTO audit_logs (id, org_id, user_id, action, target_type, target_id, metadata, created_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, date_trunc('milliseconds', now()))
        "#,
    )
    .bind(row.id)
    .bind(row.org_id)
    .bind(row.user_id)
    .bind(row.action)
    .bind(row.target_type)
    .bind(row.target_id)
    .bind(Json(row.metadata))
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn insert_audit_log_row(
    pool: &PgPool,
    row: NewAuditLog<'_>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        INSERT INTO audit_logs (id, org_id, user_id, action, target_type, target_id, metadata, created_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, date_trunc('milliseconds', now()))
        "#,
    )
    .bind(row.id)
    .bind(row.org_id)
    .bind(row.user_id)
    .bind(row.action)
    .bind(row.target_type)
    .bind(row.target_id)
    .bind(Json(row.metadata))
    .execute(pool)
    .await?;
    Ok(())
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

pub async fn list_credential_usage_rows(
    pool: &PgPool,
    org_id: &str,
    since: DateTime<Utc>,
) -> Result<Vec<CredentialUsageRow>, sqlx::Error> {
    sqlx::query_as::<_, CredentialUsageRow>(
        r#"
        SELECT metadata ->> 'credentialName' AS credential_name, created_at,
               coalesce((metadata ->> 'ok')::bool, true) AS ok,
               metadata ->> 'error' AS error_message
        FROM usage_events
        WHERE org_id = $1 AND created_at >= $2
          AND (metric LIKE 'tool.%' OR metric = 'http.auth')
          AND metadata ? 'credentialName'
        ORDER BY created_at DESC
        LIMIT 10000
        "#,
    )
    .bind(org_id)
    .bind(since)
    .fetch_all(pool)
    .await
}

pub async fn list_mcp_connections_for_health(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<McpConnectionHealthRow>, sqlx::Error> {
    sqlx::query_as::<_, McpConnectionHealthRow>(
        r#"
        SELECT id, alias, transport, env_refs, enabled, status
        FROM mcp_connections
        WHERE org_id = $1
        ORDER BY alias
        LIMIT 200
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}
