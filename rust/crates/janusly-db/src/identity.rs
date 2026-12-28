use chrono::{DateTime, Utc};
use sqlx::types::Json;
use sqlx::{PgPool, Postgres, Transaction};

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct UpdatedAuthSessionRow {
    pub id: String,
    pub user_id: String,
    pub email: String,
    pub org_id: String,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct UserMembershipRow {
    pub org_id: String,
    pub role: String,
    pub organization_name: String,
    pub plan: Option<String>,
    pub is_owner: bool,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct UserProfileRow {
    pub id: String,
    pub name: Option<String>,
    pub email: Option<String>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct IdentityInvitationLockTargetRow {
    pub org_id: String,
    pub email: String,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct PendingIdentityInvitationRow {
    pub id: String,
    pub org_id: String,
    pub email: String,
    pub role: String,
    pub invited_by: Option<String>,
}

pub async fn revoke_auth_session(pool: &PgPool, session_id: &str) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "UPDATE auth_sessions SET revoked_at = now(), updated_at = now() \
         WHERE id = $1 AND revoked_at IS NULL",
    )
    .bind(session_id)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

pub async fn update_auth_session_organization(
    pool: &PgPool,
    session_id: &str,
    user_id: &str,
    org_id: &str,
) -> Result<Option<UpdatedAuthSessionRow>, sqlx::Error> {
    sqlx::query_as::<_, UpdatedAuthSessionRow>(
        "UPDATE auth_sessions SET org_id = $3, updated_at = now() \
         WHERE id = $1 AND user_id = $2 AND revoked_at IS NULL AND expires_at > now() \
         RETURNING id, user_id, email, org_id, expires_at",
    )
    .bind(session_id)
    .bind(user_id)
    .bind(org_id)
    .fetch_optional(pool)
    .await
}

pub async fn list_user_memberships(
    pool: &PgPool,
    user_id: &str,
) -> Result<Vec<UserMembershipRow>, sqlx::Error> {
    sqlx::query_as::<_, UserMembershipRow>(
        "SELECT m.org_id, m.role, coalesce(o.name, m.org_id) AS organization_name, o.plan, \
                coalesce(o.owner_user_id = m.user_id, false) AS is_owner \
         FROM org_members m \
         LEFT JOIN organizations o ON o.id = m.org_id \
         WHERE m.user_id = $1 \
         ORDER BY m.org_id \
         LIMIT 50",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await
}

pub async fn upsert_user_profile(
    pool: &PgPool,
    user_id: &str,
    name: Option<&str>,
    email: Option<&str>,
) -> Result<UserProfileRow, sqlx::Error> {
    sqlx::query_as::<_, UserProfileRow>(
        "INSERT INTO users (id, name, email) \
         VALUES ($1, $2, $3) \
         ON CONFLICT (id) DO UPDATE \
         SET name = EXCLUDED.name, \
             email = coalesce(EXCLUDED.email, users.email), \
             updated_at = now() \
         RETURNING id, name, email",
    )
    .bind(user_id)
    .bind(name)
    .bind(email)
    .fetch_one(pool)
    .await
}

pub async fn upsert_identity_profile_tx(
    tx: &mut Transaction<'_, Postgres>,
    user_id: &str,
    name: Option<&str>,
    email: Option<&str>,
) -> Result<UserProfileRow, sqlx::Error> {
    sqlx::query_as::<_, UserProfileRow>(
        "INSERT INTO users (id, name, email, updated_at) \
         VALUES ($1, $2, $3, now()) \
         ON CONFLICT (id) DO UPDATE \
         SET name = coalesce(EXCLUDED.name, users.name), \
             email = coalesce(EXCLUDED.email, users.email), \
             updated_at = now() \
         RETURNING id, name, email",
    )
    .bind(user_id)
    .bind(name)
    .bind(email)
    .fetch_one(&mut **tx)
    .await
}

pub async fn insert_identity_organization_tx(
    tx: &mut Transaction<'_, Postgres>,
    org_id: &str,
    owner_user_id: &str,
    name: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO organizations (id, owner_user_id, name, plan) \
         VALUES ($1, $2, $3, 'free')",
    )
    .bind(org_id)
    .bind(owner_user_id)
    .bind(name)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn insert_founder_membership_tx(
    tx: &mut Transaction<'_, Postgres>,
    member_id: &str,
    org_id: &str,
    user_id: &str,
    email: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO org_members (id, org_id, user_id, email, role, invited_by) \
         VALUES ($1, $2, $3, $4, 'admin', NULL)",
    )
    .bind(member_id)
    .bind(org_id)
    .bind(user_id)
    .bind(email)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn get_identity_invitation_lock_target_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: &str,
    email: &str,
) -> Result<Option<IdentityInvitationLockTargetRow>, sqlx::Error> {
    sqlx::query_as::<_, IdentityInvitationLockTargetRow>(
        "SELECT org_id, email FROM invitations \
         WHERE id = $1 AND lower(email) = lower($2::text)",
    )
    .bind(id)
    .bind(email)
    .fetch_optional(&mut **tx)
    .await
}

pub async fn lock_pending_identity_invitation_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: &str,
    email: &str,
) -> Result<Option<PendingIdentityInvitationRow>, sqlx::Error> {
    sqlx::query_as::<_, PendingIdentityInvitationRow>(
        "SELECT id, org_id, email, role, invited_by \
         FROM invitations \
         WHERE id = $1 AND lower(email) = lower($2::text) AND status = 'pending' \
         FOR UPDATE",
    )
    .bind(id)
    .bind(email)
    .fetch_optional(&mut **tx)
    .await
}

pub async fn mark_identity_invitation_accepted_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "UPDATE invitations SET status = 'accepted', accepted_at = now() \
         WHERE id = $1 AND status = 'pending'",
    )
    .bind(id)
    .execute(&mut **tx)
    .await?;
    Ok(res.rows_affected())
}

pub async fn upsert_invited_identity_membership_tx(
    tx: &mut Transaction<'_, Postgres>,
    member_id: &str,
    org_id: &str,
    user_id: &str,
    email: Option<&str>,
    role: &str,
    invited_by: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO org_members (id, org_id, user_id, email, role, invited_by) \
         VALUES ($1, $2, $3, $4, $5, $6) \
         ON CONFLICT (org_id, user_id) DO UPDATE \
         SET email = EXCLUDED.email, role = EXCLUDED.role, invited_by = EXCLUDED.invited_by",
    )
    .bind(member_id)
    .bind(org_id)
    .bind(user_id)
    .bind(email)
    .bind(role)
    .bind(invited_by)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn insert_installed_plugin(
    pool: &PgPool,
    id: &str,
    org_id: &str,
    plugin_id: &str,
    config_json: &serde_json::Value,
    installed_by: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO installed_plugins (id, org_id, plugin_id, config_json, installed_by) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(id)
    .bind(org_id)
    .bind(plugin_id)
    .bind(Json(config_json))
    .bind(installed_by)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn list_installed_plugin_ids(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        "SELECT plugin_id FROM installed_plugins WHERE org_id = $1 ORDER BY plugin_id",
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}
