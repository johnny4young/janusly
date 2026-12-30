use chrono::{DateTime, Utc};
use serde_json::value::RawValue;
use sqlx::types::Json;
use sqlx::{FromRow, PgPool, Postgres, Transaction};

#[derive(Debug, Clone, FromRow)]
pub struct SsoConnectionRow {
    pub id: String,
    pub org_id: String,
    pub provider: String,
    pub provider_connection_id: String,
    pub status: String,
    pub enforced_sso: bool,
    pub config_json: Option<Json<Box<RawValue>>>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct AuthPolicyConfigRow {
    pub key: String,
    pub value_json: Json<Box<RawValue>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct CreatedAuthSessionRow {
    pub id: String,
    pub user_id: String,
    pub email: String,
    pub org_id: String,
    pub expires_at: DateTime<Utc>,
}

pub async fn find_sso_connection_for_org(
    pool: &PgPool,
    org_id: &str,
) -> Result<Option<SsoConnectionRow>, sqlx::Error> {
    sqlx::query_as::<_, SsoConnectionRow>(
        r#"
        SELECT id, org_id, provider, provider_connection_id, status, enforced_sso,
               config_json, created_at, updated_at
        FROM sso_connections
        WHERE org_id = $1 AND provider = 'workos'
        LIMIT 1
        "#,
    )
    .bind(org_id)
    .fetch_optional(pool)
    .await
}

pub async fn list_sso_connections(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<SsoConnectionRow>, sqlx::Error> {
    sqlx::query_as::<_, SsoConnectionRow>(
        r#"
        SELECT id, org_id, provider, provider_connection_id, status, enforced_sso,
               config_json, created_at, updated_at
        FROM sso_connections
        WHERE org_id = $1
        ORDER BY provider, id
        LIMIT 20
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

pub async fn get_sso_connection_by_id(
    pool: &PgPool,
    id: &str,
    org_id: &str,
) -> Result<Option<SsoConnectionRow>, sqlx::Error> {
    sqlx::query_as::<_, SsoConnectionRow>(
        r#"
        SELECT id, org_id, provider, provider_connection_id, status, enforced_sso,
               config_json, created_at, updated_at
        FROM sso_connections
        WHERE id = $1 AND org_id = $2
        "#,
    )
    .bind(id)
    .bind(org_id)
    .fetch_optional(pool)
    .await
}

pub async fn create_sso_connection(
    pool: &PgPool,
    id: &str,
    org_id: &str,
    provider: &str,
    provider_connection_id: &str,
    enforced_sso: bool,
) -> Result<SsoConnectionRow, sqlx::Error> {
    sqlx::query_as::<_, SsoConnectionRow>(
        r#"
        INSERT INTO sso_connections (
          id, org_id, provider, provider_connection_id, status, enforced_sso
        ) VALUES ($1, $2, $3, $4, 'active', $5)
        RETURNING id, org_id, provider, provider_connection_id, status, enforced_sso,
                  config_json, created_at, updated_at
        "#,
    )
    .bind(id)
    .bind(org_id)
    .bind(provider)
    .bind(provider_connection_id)
    .bind(enforced_sso)
    .fetch_one(pool)
    .await
}

pub async fn update_sso_connection(
    pool: &PgPool,
    id: &str,
    org_id: &str,
    status: Option<&str>,
    enforced_sso: Option<bool>,
    provider_connection_id: Option<&str>,
) -> Result<Option<SsoConnectionRow>, sqlx::Error> {
    sqlx::query_as::<_, SsoConnectionRow>(
        r#"
        UPDATE sso_connections
        SET status = coalesce($3::text, status),
            enforced_sso = coalesce($4::boolean, enforced_sso),
            provider_connection_id = coalesce($5::text, provider_connection_id),
            updated_at = now()
        WHERE id = $1 AND org_id = $2
        RETURNING id, org_id, provider, provider_connection_id, status, enforced_sso,
                  config_json, created_at, updated_at
        "#,
    )
    .bind(id)
    .bind(org_id)
    .bind(status)
    .bind(enforced_sso)
    .bind(provider_connection_id)
    .fetch_optional(pool)
    .await
}

pub async fn revoke_sso_connection(
    pool: &PgPool,
    id: &str,
    org_id: &str,
) -> Result<Option<SsoConnectionRow>, sqlx::Error> {
    sqlx::query_as::<_, SsoConnectionRow>(
        r#"
        UPDATE sso_connections
        SET status = 'revoked', updated_at = now()
        WHERE id = $1 AND org_id = $2
        RETURNING id, org_id, provider, provider_connection_id, status, enforced_sso,
                  config_json, created_at, updated_at
        "#,
    )
    .bind(id)
    .bind(org_id)
    .fetch_optional(pool)
    .await
}

pub async fn record_sso_nonce(
    pool: &PgPool,
    id: &str,
    org_id: &str,
    nonce: &str,
    expires_at: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        INSERT INTO sso_state_nonces (id, org_id, nonce, expires_at)
        VALUES ($1, $2, $3, $4)
        "#,
    )
    .bind(id)
    .bind(org_id)
    .bind(nonce)
    .bind(expires_at)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn consume_sso_nonce(
    pool: &PgPool,
    org_id: &str,
    nonce: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        r#"
        DELETE FROM sso_state_nonces
        WHERE org_id = $1 AND nonce = $2 AND expires_at > now()
        RETURNING id
        "#,
    )
    .bind(org_id)
    .bind(nonce)
    .fetch_optional(pool)
    .await
}

pub async fn list_auth_policy_config_rows(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<AuthPolicyConfigRow>, sqlx::Error> {
    sqlx::query_as::<_, AuthPolicyConfigRow>(
        r#"
        SELECT key, value_json
        FROM org_configs
        WHERE org_id = $1
          AND key IN ('auth.allowedEmailDomains', 'auth.mfaRequired', 'auth.sessionTtlSeconds')
        ORDER BY key
        LIMIT 3
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

pub async fn upsert_sso_membership_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: &str,
    org_id: &str,
    user_id: &str,
    email: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        INSERT INTO org_members (id, org_id, user_id, email, role, invited_by)
        VALUES ($1, $2, $3, $4, 'viewer', NULL)
        ON CONFLICT (org_id, user_id) DO UPDATE
        SET email = EXCLUDED.email
        "#,
    )
    .bind(id)
    .bind(org_id)
    .bind(user_id)
    .bind(email)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn create_auth_session_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: &str,
    user_id: &str,
    email: &str,
    org_id: &str,
    expires_at: DateTime<Utc>,
) -> Result<CreatedAuthSessionRow, sqlx::Error> {
    sqlx::query_as::<_, CreatedAuthSessionRow>(
        r#"
        INSERT INTO auth_sessions (id, user_id, email, org_id, expires_at)
        VALUES ($1, $2, lower(btrim($3::text)), $4, $5)
        RETURNING id, user_id, email, org_id, expires_at
        "#,
    )
    .bind(id)
    .bind(user_id)
    .bind(email)
    .bind(org_id)
    .bind(expires_at)
    .fetch_one(&mut **tx)
    .await
}
