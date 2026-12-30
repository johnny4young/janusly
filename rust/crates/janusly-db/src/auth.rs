use chrono::{DateTime, Utc};
use serde_json::value::RawValue;
use sqlx::types::Json;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

#[derive(Debug, Clone, FromRow)]
pub struct AuthSessionRow {
    pub id: String,
    pub user_id: String,
    pub email: String,
    pub org_id: String,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct OrgMembershipRow {
    pub id: String,
    pub org_id: String,
    pub user_id: String,
    pub role: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct OrgRoleRow {
    pub id: String,
    pub org_id: String,
    pub name: String,
    pub inherits_from: String,
    pub description: Option<String>,
    pub is_builtin: bool,
    pub granted_permissions: Option<Json<Box<RawValue>>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct IdentityMembershipRow {
    pub org_id: String,
    pub role: String,
    pub organization_name: Option<String>,
    pub organization_plan: Option<String>,
    pub is_owner: bool,
}

#[derive(Debug, Clone, FromRow)]
pub struct UserProfileRow {
    pub id: String,
    pub name: Option<String>,
    pub email: Option<String>,
}

#[derive(Debug, Clone, FromRow)]
pub struct IdentityInvitationRow {
    pub id: String,
    pub org_id: String,
    pub role: String,
    pub organization_name: Option<String>,
}

#[derive(Debug, Clone, FromRow)]
pub struct SsoConnectionRow {
    pub id: String,
    pub org_id: String,
    pub status: String,
    pub enforced_sso: bool,
}

#[derive(Debug, Clone, FromRow)]
pub struct AuthPolicyConfigRow {
    pub key: String,
    pub value_json: Json<Box<RawValue>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct AuthRequestSnapshotRow {
    pub membership_role: Option<String>,
    pub allowed_email_domains_json: Option<Json<Box<RawValue>>>,
    pub active_enforced_sso: bool,
    pub role_name: Option<String>,
    pub role_inherits_from: Option<String>,
    pub role_granted_permissions: Option<Json<Box<RawValue>>>,
}

/// Fetches membership, auth policy (allowed domains + enforced WorkOS SSO), and
/// effective org role override in a single PostgreSQL round-trip.
pub async fn load_auth_request_snapshot(
    pool: &PgPool,
    org_id: &str,
    user_id: &str,
    fallback_role: Option<&str>,
) -> Result<AuthRequestSnapshotRow, sqlx::Error> {
    sqlx::query_as::<_, AuthRequestSnapshotRow>(
        r#"
        WITH member AS (
          SELECT role
          FROM org_members
          WHERE org_id = $1 AND user_id = $2
          LIMIT 1
        ),
        effective AS (
          SELECT COALESCE(NULLIF((SELECT role FROM member), ''), $3::text) AS role_name
        ),
        role_row AS (
          SELECT r.name, r.inherits_from, r.granted_permissions
          FROM org_roles r, effective e
          WHERE r.org_id = $1 AND e.role_name IS NOT NULL AND r.name = e.role_name
          LIMIT 1
        )
        SELECT
          (SELECT role FROM member) AS membership_role,
          (SELECT value_json
           FROM org_configs
           WHERE org_id = $1 AND key = 'auth.allowedEmailDomains'
           LIMIT 1) AS allowed_email_domains_json,
          EXISTS (
            SELECT 1
            FROM sso_connections
            WHERE org_id = $1 AND provider = 'workos'
              AND status = 'active' AND enforced_sso = true
          ) AS active_enforced_sso,
          (SELECT name FROM role_row) AS role_name,
          (SELECT inherits_from FROM role_row) AS role_inherits_from,
          (SELECT granted_permissions FROM role_row) AS role_granted_permissions
        "#,
    )
    .bind(org_id)
    .bind(user_id)
    .bind(fallback_role)
    .fetch_one(pool)
    .await
}

#[derive(Debug, Clone, FromRow)]
pub struct MemberEmailRow {
    pub user_id: String,
    pub email: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct AgentClientNameRow {
    pub id: String,
    pub name: String,
}

pub async fn get_active_auth_session(
    pool: &PgPool,
    session_id: &str,
) -> Result<Option<AuthSessionRow>, sqlx::Error> {
    sqlx::query_as::<_, AuthSessionRow>(
        r#"
        SELECT id, user_id, email, org_id, expires_at
        FROM auth_sessions
        WHERE id = $1
          AND revoked_at IS NULL
          AND expires_at > now()
        "#,
    )
    .bind(session_id)
    .fetch_optional(pool)
    .await
}

pub async fn get_org_membership(
    pool: &PgPool,
    org_id: &str,
    user_id: &str,
) -> Result<Option<OrgMembershipRow>, sqlx::Error> {
    sqlx::query_as::<_, OrgMembershipRow>(
        r#"
        SELECT id, org_id, user_id, role
        FROM org_members
        WHERE org_id = $1 AND user_id = $2
        "#,
    )
    .bind(org_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await
}

pub async fn find_org_member_by_email(
    pool: &PgPool,
    org_id: &str,
    email: &str,
) -> Result<Option<OrgMembershipRow>, sqlx::Error> {
    sqlx::query_as::<_, OrgMembershipRow>(
        r#"
        SELECT id, org_id, user_id, role
        FROM org_members
        WHERE org_id = $1 AND lower(email) = lower($2)
        "#,
    )
    .bind(org_id)
    .bind(email)
    .fetch_optional(pool)
    .await
}

pub async fn migrate_org_member_user_id(
    pool: &PgPool,
    id: &str,
    org_id: &str,
    user_id: &str,
) -> Result<u64, sqlx::Error> {
    let result = sqlx::query(
        r#"
        UPDATE org_members SET user_id = $3
        WHERE id = $1 AND org_id = $2
        "#,
    )
    .bind(id)
    .bind(org_id)
    .bind(user_id)
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

pub async fn list_org_memberships_for_user(
    pool: &PgPool,
    user_id: &str,
) -> Result<Vec<OrgMembershipRow>, sqlx::Error> {
    sqlx::query_as::<_, OrgMembershipRow>(
        r#"
        SELECT id, org_id, user_id, role
        FROM org_members
        WHERE user_id = $1
        ORDER BY created_at, id
        "#,
    )
    .bind(user_id)
    .fetch_all(pool)
    .await
}

pub async fn get_org_role(
    pool: &PgPool,
    org_id: &str,
    name: &str,
) -> Result<Option<OrgRoleRow>, sqlx::Error> {
    sqlx::query_as::<_, OrgRoleRow>(
        r#"
        SELECT id, org_id, name, inherits_from, description, is_builtin, granted_permissions
        FROM org_roles
        WHERE org_id = $1 AND name = $2
        "#,
    )
    .bind(org_id)
    .bind(name)
    .fetch_optional(pool)
    .await
}

pub async fn list_identity_memberships(
    pool: &PgPool,
    user_id: &str,
) -> Result<Vec<IdentityMembershipRow>, sqlx::Error> {
    sqlx::query_as::<_, IdentityMembershipRow>(
        r#"
        SELECT m.org_id, m.role, o.name AS organization_name, o.plan AS organization_plan,
          coalesce(o.owner_user_id = m.user_id, false) AS is_owner
        FROM org_members m
        LEFT JOIN organizations o ON o.id = m.org_id
        WHERE m.user_id = $1
        ORDER BY o.name, m.org_id
        LIMIT 201
        "#,
    )
    .bind(user_id)
    .fetch_all(pool)
    .await
}

pub async fn get_user_profile(
    pool: &PgPool,
    user_id: &str,
) -> Result<Option<UserProfileRow>, sqlx::Error> {
    sqlx::query_as::<_, UserProfileRow>(
        r#"
        SELECT id, name, email FROM users WHERE id = $1
        "#,
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await
}

pub async fn list_identity_invitations(
    pool: &PgPool,
    email: &str,
) -> Result<Vec<IdentityInvitationRow>, sqlx::Error> {
    sqlx::query_as::<_, IdentityInvitationRow>(
        r#"
        SELECT i.id, i.org_id, i.role, o.name AS organization_name
        FROM invitations i
        LEFT JOIN organizations o ON o.id = i.org_id
        WHERE lower(i.email) = lower($1::text) AND i.status = 'pending'
        ORDER BY i.created_at, i.id
        LIMIT 51
        "#,
    )
    .bind(email)
    .fetch_all(pool)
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

pub async fn find_sso_connection_for_org(
    pool: &PgPool,
    org_id: &str,
) -> Result<Option<SsoConnectionRow>, sqlx::Error> {
    sqlx::query_as::<_, SsoConnectionRow>(
        r#"
        SELECT id, org_id, status, enforced_sso
        FROM sso_connections
        WHERE org_id = $1 AND provider = 'workos'
        LIMIT 1
        "#,
    )
    .bind(org_id)
    .fetch_optional(pool)
    .await
}

pub async fn list_member_emails(
    pool: &PgPool,
    org_id: &str,
    user_ids: &[String],
) -> Result<Vec<MemberEmailRow>, sqlx::Error> {
    sqlx::query_as::<_, MemberEmailRow>(
        r#"
        SELECT user_id, coalesce(email, '')::text AS email
        FROM org_members
        WHERE org_id = $1 AND user_id = ANY($2::text[])
        "#,
    )
    .bind(org_id)
    .bind(user_ids)
    .fetch_all(pool)
    .await
}

pub async fn list_agent_client_names(
    pool: &PgPool,
    org_id: &str,
    ids: &[String],
) -> Result<Vec<AgentClientNameRow>, sqlx::Error> {
    sqlx::query_as::<_, AgentClientNameRow>(
        r#"
        SELECT id, name
        FROM agent_clients
        WHERE org_id = $1 AND id = ANY($2::text[])
        "#,
    )
    .bind(org_id)
    .bind(ids)
    .fetch_all(pool)
    .await
}

pub async fn write_audit_log_best_effort(
    pool: &PgPool,
    org_id: &str,
    user_id: &str,
    action: &str,
    target_type: Option<&str>,
    target_id: Option<&str>,
    metadata: &serde_json::Value,
) {
    let id = Uuid::new_v4().to_string();
    let _ = sqlx::query(
        r#"
        INSERT INTO audit_logs (id, org_id, user_id, action, target_type, target_id, metadata)
        VALUES ($1, $2, $3, $4, $5, $6, $7)
        "#,
    )
    .bind(id)
    .bind(org_id)
    .bind(user_id)
    .bind(action)
    .bind(target_type)
    .bind(target_id)
    .bind(Json(metadata))
    .execute(pool)
    .await;
}
