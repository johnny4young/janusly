use chrono::{DateTime, Utc};
use sqlx::PgPool;
use sqlx::types::Json;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct SlackInteractionConnectionRow {
    pub id: String,
    pub org_id: String,
    pub name: String,
    pub team_id: String,
    pub signing_credential_name: String,
    pub user_mappings: Json<serde_json::Value>,
    pub enabled: bool,
    pub created_by: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

pub async fn list_slack_interaction_connections(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<SlackInteractionConnectionRow>, sqlx::Error> {
    sqlx::query_as::<_, SlackInteractionConnectionRow>(
        "SELECT id, org_id, name, team_id, signing_credential_name, user_mappings, \
                enabled, created_by, created_at, updated_at \
         FROM slack_interaction_connections \
         WHERE org_id = $1 \
         ORDER BY name \
         LIMIT 100",
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

pub async fn get_slack_interaction_connection(
    pool: &PgPool,
    org_id: &str,
    id: &str,
) -> Result<Option<SlackInteractionConnectionRow>, sqlx::Error> {
    sqlx::query_as::<_, SlackInteractionConnectionRow>(
        "SELECT id, org_id, name, team_id, signing_credential_name, user_mappings, \
                enabled, created_by, created_at, updated_at \
         FROM slack_interaction_connections \
         WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(pool)
    .await
}

pub struct NewSlackInteractionConnection<'a> {
    pub id: &'a str,
    pub org_id: &'a str,
    pub name: &'a str,
    pub team_id: &'a str,
    pub signing_credential_name: &'a str,
    pub user_mappings: &'a serde_json::Value,
    pub enabled: bool,
    pub created_by: &'a str,
}

pub async fn insert_slack_interaction_connection(
    pool: &PgPool,
    params: NewSlackInteractionConnection<'_>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO slack_interaction_connections \
            (id, org_id, name, team_id, signing_credential_name, user_mappings, enabled, created_by) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(params.id)
    .bind(params.org_id)
    .bind(params.name)
    .bind(params.team_id)
    .bind(params.signing_credential_name)
    .bind(Json(params.user_mappings))
    .bind(params.enabled)
    .bind(params.created_by)
    .execute(pool)
    .await?;
    Ok(())
}

pub struct UpdateSlackInteractionConnection<'a> {
    pub org_id: &'a str,
    pub id: &'a str,
    pub name: &'a str,
    pub team_id: &'a str,
    pub signing_credential_name: &'a str,
    pub user_mappings: &'a serde_json::Value,
    pub enabled: bool,
}

pub async fn update_slack_interaction_connection(
    pool: &PgPool,
    params: UpdateSlackInteractionConnection<'_>,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "UPDATE slack_interaction_connections \
         SET name = $3, team_id = $4, signing_credential_name = $5, user_mappings = $6, \
             enabled = $7, updated_at = now() \
         WHERE org_id = $1 AND id = $2",
    )
    .bind(params.org_id)
    .bind(params.id)
    .bind(params.name)
    .bind(params.team_id)
    .bind(params.signing_credential_name)
    .bind(Json(params.user_mappings))
    .bind(params.enabled)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

pub async fn delete_slack_interaction_connection(
    pool: &PgPool,
    org_id: &str,
    id: &str,
) -> Result<u64, sqlx::Error> {
    let res =
        sqlx::query("DELETE FROM slack_interaction_connections WHERE org_id = $1 AND id = $2")
            .bind(org_id)
            .bind(id)
            .execute(pool)
            .await?;
    Ok(res.rows_affected())
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct CredentialByKindRow {
    pub id: String,
    pub secret_ref: String,
}

pub async fn get_credential_by_name_and_kind(
    pool: &PgPool,
    org_id: &str,
    kind: &str,
    name: &str,
) -> Result<Option<CredentialByKindRow>, sqlx::Error> {
    sqlx::query_as::<_, CredentialByKindRow>(
        "SELECT id, secret_ref FROM credentials \
         WHERE org_id = $1 AND kind = $2 AND name = $3",
    )
    .bind(org_id)
    .bind(kind)
    .bind(name)
    .fetch_optional(pool)
    .await
}
