use chrono::{DateTime, Utc};
use serde_json::value::RawValue;
use sqlx::types::Json;
use sqlx::{FromRow, PgConnection, PgPool};

use crate::auth::{OrgMembershipRow, OrgRoleRow};

#[derive(Debug, Clone, FromRow)]
pub struct OrgMemberListRow {
    pub id: String,
    pub org_id: String,
    pub user_id: String,
    pub email: Option<String>,
    pub role: String,
    pub invited_by: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub is_owner: bool,
}

#[derive(Debug, Clone, FromRow)]
pub struct OrgInvitationRow {
    pub id: String,
    pub org_id: String,
    pub email: String,
    pub role: String,
    pub invited_by: Option<String>,
    pub status: String,
    pub accepted_at: Option<DateTime<Utc>>,
    pub created_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct InvitationLockTargetRow {
    pub org_id: String,
    pub email: String,
}

pub async fn list_org_roles(pool: &PgPool, org_id: &str) -> Result<Vec<OrgRoleRow>, sqlx::Error> {
    sqlx::query_as::<_, OrgRoleRow>(
        r#"
        SELECT id, org_id, name, inherits_from, description, is_builtin, granted_permissions
        FROM org_roles
        WHERE org_id = $1
        ORDER BY name
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn insert_org_role_tx(
    conn: &mut PgConnection,
    id: &str,
    org_id: &str,
    name: &str,
    inherits_from: &str,
    description: Option<&str>,
    is_builtin: bool,
    granted_permissions: Option<&serde_json::Value>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        INSERT INTO org_roles (id, org_id, name, inherits_from, description, is_builtin, granted_permissions)
        VALUES ($1, $2, $3, $4, $5, $6, $7)
        "#,
    )
    .bind(id)
    .bind(org_id)
    .bind(name)
    .bind(inherits_from)
    .bind(description)
    .bind(is_builtin)
    .bind(granted_permissions.map(Json))
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn update_org_role_tx(
    conn: &mut PgConnection,
    org_id: &str,
    name: &str,
    granted_permissions: Option<&serde_json::Value>,
    description: Option<&str>,
    inherits_from: Option<&str>,
) -> Result<OrgRoleRow, sqlx::Error> {
    sqlx::query_as::<_, OrgRoleRow>(
        r#"
        UPDATE org_roles
        SET granted_permissions = COALESCE($3, granted_permissions),
            description = COALESCE($4, description),
            inherits_from = COALESCE($5, inherits_from)
        WHERE org_id = $1 AND name = $2
        RETURNING id, org_id, name, inherits_from, description, is_builtin, granted_permissions
        "#,
    )
    .bind(org_id)
    .bind(name)
    .bind(granted_permissions.map(Json))
    .bind(description)
    .bind(inherits_from)
    .fetch_one(conn)
    .await
}

pub async fn delete_org_role_tx(
    conn: &mut PgConnection,
    org_id: &str,
    name: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        DELETE FROM org_roles WHERE org_id = $1 AND name = $2
        "#,
    )
    .bind(org_id)
    .bind(name)
    .execute(conn)
    .await?;
    Ok(res.rows_affected())
}

pub async fn count_members_in_role(
    pool: &PgPool,
    org_id: &str,
    role: &str,
) -> Result<i32, sqlx::Error> {
    sqlx::query_scalar::<_, i32>(
        r#"
        SELECT count(*)::int FROM org_members WHERE org_id = $1 AND role = $2
        "#,
    )
    .bind(org_id)
    .bind(role)
    .fetch_one(pool)
    .await
}

pub async fn list_org_members(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<OrgMemberListRow>, sqlx::Error> {
    sqlx::query_as::<_, OrgMemberListRow>(
        r#"
        SELECT member.id, member.org_id, member.user_id, member.email, member.role,
          member.invited_by, member.created_at,
          coalesce(organization.owner_user_id = member.user_id, false) AS is_owner
        FROM org_members member
        LEFT JOIN organizations organization ON organization.id = member.org_id
        WHERE member.org_id = $1
        ORDER BY member.created_at, member.id
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

pub async fn list_org_invitations(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<OrgInvitationRow>, sqlx::Error> {
    sqlx::query_as::<_, OrgInvitationRow>(
        r#"
        SELECT id, org_id, email, role, invited_by, status, accepted_at, created_at
        FROM invitations
        WHERE org_id = $1
        ORDER BY created_at DESC, id
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

pub async fn lock_invitation_lifecycle_tx(
    conn: &mut PgConnection,
    lock_key: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1::text, 0))")
        .bind(lock_key)
        .execute(conn)
        .await?;
    Ok(())
}

pub async fn find_org_member_row_by_email_tx(
    conn: &mut PgConnection,
    org_id: &str,
    email: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>("SELECT id FROM org_members WHERE org_id = $1 AND email = $2")
        .bind(org_id)
        .bind(email)
        .fetch_optional(conn)
        .await
}

pub async fn create_or_reactivate_invitation_tx(
    conn: &mut PgConnection,
    id: &str,
    org_id: &str,
    email: &str,
    role: &str,
    invited_by: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        INSERT INTO invitations (id, org_id, email, role, invited_by)
        VALUES ($1, $2, $3, $4, $5)
        ON CONFLICT (org_id, email) DO UPDATE
        SET id = EXCLUDED.id,
            role = EXCLUDED.role,
            invited_by = EXCLUDED.invited_by,
            status = 'pending',
            accepted_at = NULL,
            created_at = now()
        WHERE invitations.status <> 'pending'
        "#,
    )
    .bind(id)
    .bind(org_id)
    .bind(email)
    .bind(role)
    .bind(invited_by)
    .execute(conn)
    .await?;
    Ok(res.rows_affected())
}

pub async fn get_org_invitation_lock_target_tx(
    conn: &mut PgConnection,
    id: &str,
    org_id: &str,
) -> Result<Option<InvitationLockTargetRow>, sqlx::Error> {
    sqlx::query_as::<_, InvitationLockTargetRow>(
        "SELECT org_id, email FROM invitations WHERE id = $1 AND org_id = $2",
    )
    .bind(id)
    .bind(org_id)
    .fetch_optional(conn)
    .await
}

pub async fn revoke_pending_invitation_tx(
    conn: &mut PgConnection,
    id: &str,
    org_id: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "UPDATE invitations SET status = 'revoked' WHERE id = $1 AND org_id = $2 AND status = 'pending'",
    )
    .bind(id)
    .bind(org_id)
    .execute(conn)
    .await?;
    Ok(res.rows_affected())
}

pub async fn lock_organization_owner_tx(
    conn: &mut PgConnection,
    org_id: &str,
) -> Result<String, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        "SELECT coalesce((SELECT owner_user_id FROM organizations WHERE id = $1 FOR UPDATE), '')::text AS owner_user_id",
    )
    .bind(org_id)
    .fetch_one(conn)
    .await
}

pub async fn get_org_membership_tx(
    conn: &mut PgConnection,
    org_id: &str,
    user_id: &str,
) -> Result<Option<OrgMembershipRow>, sqlx::Error> {
    sqlx::query_as::<_, OrgMembershipRow>(
        "SELECT id, org_id, user_id, role FROM org_members WHERE org_id = $1 AND user_id = $2",
    )
    .bind(org_id)
    .bind(user_id)
    .fetch_optional(conn)
    .await
}

pub async fn update_org_member_role_tx(
    conn: &mut PgConnection,
    org_id: &str,
    user_id: &str,
    role: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        UPDATE org_members SET role = $3
        WHERE org_id = $1 AND user_id = $2
          AND user_id <> coalesce((SELECT owner_user_id FROM organizations WHERE id = $1), '')
        "#,
    )
    .bind(org_id)
    .bind(user_id)
    .bind(role)
    .execute(conn)
    .await?;
    Ok(res.rows_affected())
}

pub async fn delete_org_member_tx(
    conn: &mut PgConnection,
    org_id: &str,
    user_id: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        DELETE FROM org_members WHERE org_id = $1 AND user_id = $2
          AND user_id <> coalesce((SELECT owner_user_id FROM organizations WHERE id = $1), '')
        "#,
    )
    .bind(org_id)
    .bind(user_id)
    .execute(conn)
    .await?;
    Ok(res.rows_affected())
}

pub async fn transfer_organization_owner_tx(
    conn: &mut PgConnection,
    org_id: &str,
    current_owner_user_id: &str,
    new_owner_user_id: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        UPDATE organizations SET owner_user_id = $3::text
        WHERE id = $1::text AND owner_user_id = $2::text
        "#,
    )
    .bind(org_id)
    .bind(current_owner_user_id)
    .bind(new_owner_user_id)
    .execute(conn)
    .await?;
    Ok(res.rows_affected())
}

pub async fn get_org_config_value(
    pool: &PgPool,
    org_id: &str,
    key: &str,
) -> Result<Option<Json<Box<RawValue>>>, sqlx::Error> {
    sqlx::query_scalar::<_, Json<Box<RawValue>>>(
        "SELECT value_json FROM org_configs WHERE org_id = $1 AND key = $2",
    )
    .bind(org_id)
    .bind(key)
    .fetch_optional(pool)
    .await
}
