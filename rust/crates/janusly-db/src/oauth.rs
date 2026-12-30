use chrono::{DateTime, Utc};
use sqlx::{FromRow, PgPool, Postgres, Transaction};

use crate::agent_clients::AgentClientRow;

#[derive(Debug, Clone, FromRow)]
pub struct OAuthClientRow {
    pub id: String,
    pub client_name: String,
    pub redirect_uris: Vec<String>,
    pub registered_from: String,
    pub created_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct OAuthRequestRow {
    pub id: String,
    pub oauth_client_id: String,
    pub redirect_uri: String,
    pub code_challenge: String,
    pub scopes: Vec<String>,
    pub state: String,
    pub resource: String,
    pub status: String,
    pub org_id: Option<String>,
    pub decided_by: Option<String>,
    pub agent_client_id: Option<String>,
    pub code_digest: Option<Vec<u8>>,
    pub code_expires_at: Option<DateTime<Utc>>,
    pub code_used_at: Option<DateTime<Utc>>,
    pub expires_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct PendingOAuthRequestRow {
    pub id: String,
    pub oauth_client_id: String,
    pub redirect_uri: String,
    pub code_challenge: String,
    pub scopes: Vec<String>,
    pub state: String,
    pub resource: String,
    pub status: String,
    pub org_id: Option<String>,
    pub decided_by: Option<String>,
    pub agent_client_id: Option<String>,
    pub expires_at: DateTime<Utc>,
    pub client_name: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct OAuthRefreshHistoryRow {
    pub agent_client_id: String,
    pub rotated_at: DateTime<Utc>,
    pub org_id: String,
    pub oauth_client_id: String,
}

pub async fn count_unused_oauth_clients(pool: &PgPool) -> Result<i32, sqlx::Error> {
    sqlx::query_scalar::<_, i32>(
        "SELECT count(*)::int FROM oauth_clients WHERE last_used_at IS NULL",
    )
    .fetch_one(pool)
    .await
}

pub async fn evict_oldest_unused_oauth_client(
    pool: &PgPool,
    settled_before: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        DELETE FROM oauth_clients WHERE id = (
          SELECT c.id FROM oauth_clients c
          WHERE c.last_used_at IS NULL AND c.created_at < $1::timestamptz
          ORDER BY EXISTS (
              SELECT 1 FROM oauth_authorization_requests r
              WHERE r.oauth_client_id = c.id AND r.status = 'pending' AND r.expires_at > $2::timestamptz),
            c.created_at
          LIMIT 1 FOR UPDATE SKIP LOCKED
        )
        "#,
    )
    .bind(settled_before)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

pub async fn insert_oauth_client(
    pool: &PgPool,
    id: &str,
    client_name: &str,
    redirect_uris: &[String],
    registered_from: &str,
) -> Result<OAuthClientRow, sqlx::Error> {
    sqlx::query_as::<_, OAuthClientRow>(
        r#"
        INSERT INTO oauth_clients (id, client_name, redirect_uris, registered_from)
        VALUES ($1, $2, $3::text[], $4)
        RETURNING id, client_name, redirect_uris, registered_from, created_at, last_used_at
        "#,
    )
    .bind(id)
    .bind(client_name)
    .bind(redirect_uris)
    .bind(registered_from)
    .fetch_one(pool)
    .await
}

pub async fn get_oauth_client(
    pool: &PgPool,
    id: &str,
) -> Result<Option<OAuthClientRow>, sqlx::Error> {
    sqlx::query_as::<_, OAuthClientRow>(
        r#"
        SELECT id, client_name, redirect_uris, registered_from, created_at, last_used_at
        FROM oauth_clients
        WHERE id = $1
        "#,
    )
    .bind(id)
    .fetch_optional(pool)
    .await
}

pub async fn touch_oauth_client_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE oauth_clients SET last_used_at = now() WHERE id = $1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub async fn advisory_xact_lock(
    tx: &mut Transaction<'_, Postgres>,
    key: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(key)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub async fn count_pending_oauth_requests_tx(
    tx: &mut Transaction<'_, Postgres>,
    oauth_client_id: &str,
    now: DateTime<Utc>,
) -> Result<i32, sqlx::Error> {
    sqlx::query_scalar::<_, i32>(
        r#"
        SELECT count(*)::int FROM oauth_authorization_requests
        WHERE oauth_client_id = $1 AND status = 'pending' AND expires_at > $2::timestamptz
        "#,
    )
    .bind(oauth_client_id)
    .bind(now)
    .fetch_one(&mut **tx)
    .await
}

pub async fn count_all_pending_oauth_requests_tx(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<i32, sqlx::Error> {
    sqlx::query_scalar::<_, i32>(
        "SELECT count(*)::int FROM oauth_authorization_requests WHERE status = 'pending'",
    )
    .fetch_one(&mut **tx)
    .await
}

pub async fn evict_oldest_pending_oauth_request_tx(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        DELETE FROM oauth_authorization_requests WHERE id = (
          SELECT id FROM oauth_authorization_requests
          WHERE status = 'pending'
          ORDER BY created_at
          LIMIT 1 FOR UPDATE SKIP LOCKED
        )
        "#,
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn insert_oauth_request_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: &str,
    oauth_client_id: &str,
    redirect_uri: &str,
    code_challenge: &str,
    scopes: &[String],
    state: &str,
    resource: &str,
    expires_at: DateTime<Utc>,
) -> Result<OAuthRequestRow, sqlx::Error> {
    sqlx::query_as::<_, OAuthRequestRow>(
        r#"
        INSERT INTO oauth_authorization_requests (
            id, oauth_client_id, redirect_uri, code_challenge, scopes, state, resource, expires_at
        )
        VALUES ($1, $2, $3, $4, $5::text[], $6, $7, $8)
        RETURNING id, oauth_client_id, redirect_uri, code_challenge, scopes, state, resource,
                  status, org_id, decided_by, agent_client_id, code_digest, code_expires_at,
                  code_used_at, expires_at, created_at
        "#,
    )
    .bind(id)
    .bind(oauth_client_id)
    .bind(redirect_uri)
    .bind(code_challenge)
    .bind(scopes)
    .bind(state)
    .bind(resource)
    .bind(expires_at)
    .fetch_one(&mut **tx)
    .await
}

pub async fn get_pending_oauth_request(
    pool: &PgPool,
    id: &str,
    now: DateTime<Utc>,
) -> Result<Option<PendingOAuthRequestRow>, sqlx::Error> {
    sqlx::query_as::<_, PendingOAuthRequestRow>(
        r#"
        SELECT r.id, r.oauth_client_id, r.redirect_uri, r.code_challenge, r.scopes,
               r.state, r.resource, r.status, r.org_id, r.decided_by, r.agent_client_id,
               r.expires_at, c.client_name
        FROM oauth_authorization_requests r
        JOIN oauth_clients c ON c.id = r.oauth_client_id
        WHERE r.id = $1 AND r.status = 'pending' AND r.expires_at > $2::timestamptz
        "#,
    )
    .bind(id)
    .bind(now)
    .fetch_optional(pool)
    .await
}

pub async fn get_pending_oauth_request_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: &str,
    now: DateTime<Utc>,
) -> Result<Option<PendingOAuthRequestRow>, sqlx::Error> {
    sqlx::query_as::<_, PendingOAuthRequestRow>(
        r#"
        SELECT r.id, r.oauth_client_id, r.redirect_uri, r.code_challenge, r.scopes,
               r.state, r.resource, r.status, r.org_id, r.decided_by, r.agent_client_id,
               r.expires_at, c.client_name
        FROM oauth_authorization_requests r
        JOIN oauth_clients c ON c.id = r.oauth_client_id
        WHERE r.id = $1 AND r.status = 'pending' AND r.expires_at > $2::timestamptz
        "#,
    )
    .bind(id)
    .bind(now)
    .fetch_optional(&mut **tx)
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn approve_oauth_request_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: &str,
    org_id: Option<&str>,
    decided_by: Option<&str>,
    agent_client_id: Option<&str>,
    code_digest: &[u8],
    code_expires_at: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<Option<OAuthRequestRow>, sqlx::Error> {
    sqlx::query_as::<_, OAuthRequestRow>(
        r#"
        UPDATE oauth_authorization_requests
        SET status = 'approved', org_id = $2, decided_by = $3,
            agent_client_id = $4, code_digest = $5, code_expires_at = $6
        WHERE id = $1 AND status = 'pending' AND expires_at > $7::timestamptz
        RETURNING id, oauth_client_id, redirect_uri, code_challenge, scopes, state, resource,
                  status, org_id, decided_by, agent_client_id, code_digest, code_expires_at,
                  code_used_at, expires_at, created_at
        "#,
    )
    .bind(id)
    .bind(org_id)
    .bind(decided_by)
    .bind(agent_client_id)
    .bind(code_digest)
    .bind(code_expires_at)
    .bind(now)
    .fetch_optional(&mut **tx)
    .await
}

pub async fn deny_oauth_request_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: &str,
    decided_by: Option<&str>,
    now: DateTime<Utc>,
) -> Result<Option<OAuthRequestRow>, sqlx::Error> {
    sqlx::query_as::<_, OAuthRequestRow>(
        r#"
        UPDATE oauth_authorization_requests
        SET status = 'denied', decided_by = $2
        WHERE id = $1 AND status = 'pending' AND expires_at > $3::timestamptz
        RETURNING id, oauth_client_id, redirect_uri, code_challenge, scopes, state, resource,
                  status, org_id, decided_by, agent_client_id, code_digest, code_expires_at,
                  code_used_at, expires_at, created_at
        "#,
    )
    .bind(id)
    .bind(decided_by)
    .bind(now)
    .fetch_optional(&mut **tx)
    .await
}

pub async fn lock_oauth_request_by_code_tx(
    tx: &mut Transaction<'_, Postgres>,
    code_digest: &[u8],
) -> Result<Option<OAuthRequestRow>, sqlx::Error> {
    sqlx::query_as::<_, OAuthRequestRow>(
        r#"
        SELECT id, oauth_client_id, redirect_uri, code_challenge, scopes, state, resource,
               status, org_id, decided_by, agent_client_id, code_digest, code_expires_at,
               code_used_at, expires_at, created_at
        FROM oauth_authorization_requests
        WHERE code_digest = $1
        FOR UPDATE
        "#,
    )
    .bind(code_digest)
    .fetch_optional(&mut **tx)
    .await
}

pub async fn mark_oauth_code_used_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: &str,
    now: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE oauth_authorization_requests SET code_used_at = $2 WHERE id = $1")
        .bind(id)
        .bind(now)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

const AGENT_CLIENT_COLS: &str = r#"
    id, org_id, name, capabilities, scope_workflow_ids, scope_tags,
    token_digest, token_last4, rate_limit_per_minute, created_by,
    created_at, token_issued_at, expires_at, revoked_at, revoked_by,
    last_used_at, gate_tools, capture_content, oauth_client_id,
    access_expires_at, gate_assignee, gate_escalate_to, gate_escalate_after_seconds
"#;

#[allow(clippy::too_many_arguments)]
pub async fn issue_oauth_tokens_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: &str,
    oauth_client_id: Option<&str>,
    token_digest: &[u8],
    token_last4: &str,
    access_expires_at: DateTime<Utc>,
    refresh_digest: &[u8],
    now: DateTime<Utc>,
) -> Result<Option<AgentClientRow>, sqlx::Error> {
    let sql = format!(
        r#"
        UPDATE agent_clients
        SET token_digest = $3, token_last4 = $4,
            access_expires_at = $5, refresh_digest = $6
        WHERE id = $1 AND oauth_client_id = $2 AND revoked_at IS NULL
          AND expires_at > $7::timestamptz
        RETURNING {AGENT_CLIENT_COLS}
        "#
    );
    sqlx::query_as::<_, AgentClientRow>(&sql)
        .bind(id)
        .bind(oauth_client_id)
        .bind(token_digest)
        .bind(token_last4)
        .bind(access_expires_at)
        .bind(refresh_digest)
        .bind(now)
        .fetch_optional(&mut **tx)
        .await
}

pub async fn lock_agent_client_by_refresh_tx(
    tx: &mut Transaction<'_, Postgres>,
    refresh_digest: &[u8],
) -> Result<Option<AgentClientRow>, sqlx::Error> {
    let sql = format!(
        "SELECT {AGENT_CLIENT_COLS} FROM agent_clients WHERE refresh_digest = $1 FOR UPDATE"
    );
    sqlx::query_as::<_, AgentClientRow>(&sql)
        .bind(refresh_digest)
        .fetch_optional(&mut **tx)
        .await
}

pub async fn insert_oauth_refresh_history_tx(
    tx: &mut Transaction<'_, Postgres>,
    digest: &[u8],
    agent_client_id: &str,
    rotated_at: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        INSERT INTO oauth_refresh_history (digest, agent_client_id, rotated_at)
        VALUES ($1, $2, $3)
        ON CONFLICT (digest) DO NOTHING
        "#,
    )
    .bind(digest)
    .bind(agent_client_id)
    .bind(rotated_at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn get_oauth_refresh_history_tx(
    tx: &mut Transaction<'_, Postgres>,
    digest: &[u8],
) -> Result<Option<OAuthRefreshHistoryRow>, sqlx::Error> {
    sqlx::query_as::<_, OAuthRefreshHistoryRow>(
        r#"
        SELECT h.agent_client_id, h.rotated_at, c.org_id,
               coalesce(c.oauth_client_id, '')::text AS oauth_client_id
        FROM oauth_refresh_history h
        JOIN agent_clients c ON c.id = h.agent_client_id
        WHERE h.digest = $1
        "#,
    )
    .bind(digest)
    .fetch_optional(&mut **tx)
    .await
}

pub async fn revoke_oauth_agent_client_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: &str,
    revoked_by: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        UPDATE agent_clients SET revoked_at = now(), revoked_by = $2::text
        WHERE id = $1 AND oauth_client_id IS NOT NULL AND revoked_at IS NULL
        "#,
    )
    .bind(id)
    .bind(revoked_by)
    .execute(&mut **tx)
    .await?;
    Ok(res.rows_affected())
}

pub async fn mark_agent_client_oauth_tx(
    tx: &mut Transaction<'_, Postgres>,
    org_id: &str,
    id: &str,
    oauth_client_id: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE agent_clients SET oauth_client_id = $3 WHERE org_id = $1 AND id = $2")
        .bind(org_id)
        .bind(id)
        .bind(oauth_client_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub async fn get_organization_name(
    pool: &PgPool,
    org_id: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>("SELECT name FROM organizations WHERE id = $1")
        .bind(org_id)
        .fetch_optional(pool)
        .await
}
