use chrono::{DateTime, Utc};
use sqlx::{FromRow, PgPool};

#[derive(Debug, Clone, FromRow)]
pub struct ScimDirectoryRow {
    pub id: String,
    pub org_id: String,
    pub provider_directory_id: String,
    pub directory_type: Option<String>,
    pub default_role: String,
    pub status: String,
    pub last_synced_at: Option<DateTime<Utc>>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct ScimUserStateRow {
    pub id: String,
    pub org_id: String,
    pub scim_directory_id: String,
    pub provider_user_id: String,
    pub email: String,
    pub first_name: Option<String>,
    pub last_name: Option<String>,
    pub active: bool,
    pub last_event_id: Option<String>,
    pub last_event_timestamp: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct ActiveScimUserRow {
    pub provider_user_id: String,
    pub email: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct ScimGroupStateRow {
    pub id: String,
    pub org_id: String,
    pub scim_directory_id: String,
    pub provider_group_id: String,
    pub name: String,
    pub last_synced_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct ScimGroupRoleMappingRow {
    pub id: String,
    pub org_id: String,
    pub scim_directory_id: String,
    pub provider_group_id: String,
    pub role: String,
    pub created_by: Option<String>,
    pub updated_by: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct NamedScimGroupRoleMappingRow {
    pub id: String,
    pub org_id: String,
    pub scim_directory_id: String,
    pub provider_group_id: String,
    pub role: String,
    pub created_by: Option<String>,
    pub updated_by: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
    pub group_name: Option<String>,
}

#[derive(Debug, Clone, FromRow)]
pub struct ScimMemberRow {
    pub id: String,
    pub user_id: String,
    pub role: String,
    pub invited_by: Option<String>,
}

pub async fn get_scim_directory_by_org_id(
    pool: &PgPool,
    org_id: &str,
) -> Result<Option<ScimDirectoryRow>, sqlx::Error> {
    sqlx::query_as::<_, ScimDirectoryRow>(
        r#"
        SELECT id, org_id, provider_directory_id, directory_type, default_role,
               status, last_synced_at, created_at, updated_at
        FROM scim_directories
        WHERE org_id = $1
        "#,
    )
    .bind(org_id)
    .fetch_optional(pool)
    .await
}

pub async fn get_scim_directory_by_provider_directory_id(
    pool: &PgPool,
    provider_directory_id: &str,
) -> Result<Option<ScimDirectoryRow>, sqlx::Error> {
    sqlx::query_as::<_, ScimDirectoryRow>(
        r#"
        SELECT id, org_id, provider_directory_id, directory_type, default_role,
               status, last_synced_at, created_at, updated_at
        FROM scim_directories
        WHERE provider_directory_id = $1
        "#,
    )
    .bind(provider_directory_id)
    .fetch_optional(pool)
    .await
}

pub async fn list_scim_directories(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<ScimDirectoryRow>, sqlx::Error> {
    sqlx::query_as::<_, ScimDirectoryRow>(
        r#"
        SELECT id, org_id, provider_directory_id, directory_type, default_role,
               status, last_synced_at, created_at, updated_at
        FROM scim_directories
        WHERE org_id = $1
        ORDER BY created_at ASC
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

pub async fn insert_scim_directory(
    pool: &PgPool,
    id: &str,
    org_id: &str,
    provider_directory_id: &str,
    directory_type: Option<&str>,
    default_role: &str,
) -> Result<ScimDirectoryRow, sqlx::Error> {
    sqlx::query_as::<_, ScimDirectoryRow>(
        r#"
        INSERT INTO scim_directories (id, org_id, provider_directory_id, directory_type, default_role)
        VALUES ($1, $2, $3, $4, $5)
        RETURNING id, org_id, provider_directory_id, directory_type, default_role,
                  status, last_synced_at, created_at, updated_at
        "#,
    )
    .bind(id)
    .bind(org_id)
    .bind(provider_directory_id)
    .bind(directory_type)
    .bind(default_role)
    .fetch_one(pool)
    .await
}

pub async fn update_scim_directory_default_role(
    pool: &PgPool,
    id: &str,
    org_id: &str,
    default_role: &str,
) -> Result<Option<ScimDirectoryRow>, sqlx::Error> {
    sqlx::query_as::<_, ScimDirectoryRow>(
        r#"
        UPDATE scim_directories SET default_role = $3, updated_at = now()
        WHERE id = $1 AND org_id = $2
        RETURNING id, org_id, provider_directory_id, directory_type, default_role,
                  status, last_synced_at, created_at, updated_at
        "#,
    )
    .bind(id)
    .bind(org_id)
    .bind(default_role)
    .fetch_optional(pool)
    .await
}

pub async fn revoke_scim_directory(
    pool: &PgPool,
    id: &str,
    org_id: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query("DELETE FROM scim_directories WHERE id = $1 AND org_id = $2")
        .bind(id)
        .bind(org_id)
        .execute(pool)
        .await?;
    Ok(res.rows_affected())
}

pub async fn record_scim_directory_sync(
    pool: &PgPool,
    id: &str,
    org_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE scim_directories SET last_synced_at = now(), updated_at = now() WHERE id = $1 AND org_id = $2",
    )
    .bind(id)
    .bind(org_id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn record_scim_processed_event(
    pool: &PgPool,
    event_id: &str,
    org_id: &str,
    scim_directory_id: &str,
    event_type: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        INSERT INTO scim_processed_events (event_id, org_id, scim_directory_id, event_type)
        VALUES ($1, $2, $3, $4)
        ON CONFLICT (event_id) DO NOTHING
        "#,
    )
    .bind(event_id)
    .bind(org_id)
    .bind(scim_directory_id)
    .bind(event_type)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

pub async fn delete_scim_processed_event(
    pool: &PgPool,
    event_id: &str,
    org_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM scim_processed_events WHERE event_id = $1 AND org_id = $2")
        .bind(event_id)
        .bind(org_id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn get_scim_user_state(
    pool: &PgPool,
    scim_directory_id: &str,
    provider_user_id: &str,
) -> Result<Option<ScimUserStateRow>, sqlx::Error> {
    sqlx::query_as::<_, ScimUserStateRow>(
        r#"
        SELECT id, org_id, scim_directory_id, provider_user_id, email, first_name,
               last_name, active, last_event_id, last_event_timestamp
        FROM scim_user_state
        WHERE scim_directory_id = $1 AND provider_user_id = $2
        "#,
    )
    .bind(scim_directory_id)
    .bind(provider_user_id)
    .fetch_optional(pool)
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn upsert_scim_user_state(
    pool: &PgPool,
    id: &str,
    org_id: &str,
    scim_directory_id: &str,
    provider_user_id: &str,
    email: &str,
    first_name: Option<&str>,
    last_name: Option<&str>,
    last_event_id: &str,
    last_event_timestamp: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        INSERT INTO scim_user_state (
            id, org_id, scim_directory_id, provider_user_id, email,
            first_name, last_name, active, last_event_id, last_event_timestamp
        )
        VALUES ($1, $2, $3, $4, $5, $6, $7, true, $8, $9)
        ON CONFLICT (scim_directory_id, provider_user_id) DO UPDATE SET
            email = excluded.email,
            first_name = excluded.first_name,
            last_name = excluded.last_name,
            active = true,
            last_event_id = excluded.last_event_id,
            last_event_timestamp = excluded.last_event_timestamp,
            updated_at = now()
        "#,
    )
    .bind(id)
    .bind(org_id)
    .bind(scim_directory_id)
    .bind(provider_user_id)
    .bind(email)
    .bind(first_name)
    .bind(last_name)
    .bind(last_event_id)
    .bind(last_event_timestamp)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn mark_scim_user_inactive(
    pool: &PgPool,
    id: &str,
    last_event_id: &str,
    last_event_timestamp: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        UPDATE scim_user_state
        SET active = false, last_event_id = $2, last_event_timestamp = $3, updated_at = now()
        WHERE id = $1
        "#,
    )
    .bind(id)
    .bind(last_event_id)
    .bind(last_event_timestamp)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn list_active_scim_user_state(
    pool: &PgPool,
    org_id: &str,
    scim_directory_id: &str,
    limit: i64,
) -> Result<Vec<ActiveScimUserRow>, sqlx::Error> {
    sqlx::query_as::<_, ActiveScimUserRow>(
        r#"
        SELECT provider_user_id, email
        FROM scim_user_state
        WHERE org_id = $1 AND scim_directory_id = $2 AND active = true
        ORDER BY email ASC
        LIMIT $3
        "#,
    )
    .bind(org_id)
    .bind(scim_directory_id)
    .bind(limit)
    .fetch_all(pool)
    .await
}

pub async fn get_scim_group_state(
    pool: &PgPool,
    scim_directory_id: &str,
    provider_group_id: &str,
) -> Result<Option<ScimGroupStateRow>, sqlx::Error> {
    sqlx::query_as::<_, ScimGroupStateRow>(
        r#"
        SELECT id, org_id, scim_directory_id, provider_group_id, name, last_synced_at
        FROM scim_group_state
        WHERE scim_directory_id = $1 AND provider_group_id = $2
        "#,
    )
    .bind(scim_directory_id)
    .bind(provider_group_id)
    .fetch_optional(pool)
    .await
}

pub async fn upsert_scim_group_state(
    pool: &PgPool,
    id: &str,
    org_id: &str,
    scim_directory_id: &str,
    provider_group_id: &str,
    name: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        INSERT INTO scim_group_state (id, org_id, scim_directory_id, provider_group_id, name)
        VALUES ($1, $2, $3, $4, $5)
        ON CONFLICT (scim_directory_id, provider_group_id) DO UPDATE SET
            name = excluded.name,
            last_synced_at = now()
        "#,
    )
    .bind(id)
    .bind(org_id)
    .bind(scim_directory_id)
    .bind(provider_group_id)
    .bind(name)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn delete_scim_group_state(pool: &PgPool, id: &str) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM scim_group_state WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn list_scim_group_state(
    pool: &PgPool,
    org_id: &str,
    scim_directory_id: &str,
    limit: i64,
) -> Result<Vec<ScimGroupStateRow>, sqlx::Error> {
    sqlx::query_as::<_, ScimGroupStateRow>(
        r#"
        SELECT id, org_id, scim_directory_id, provider_group_id, name, last_synced_at
        FROM scim_group_state
        WHERE org_id = $1 AND scim_directory_id = $2
        ORDER BY name ASC
        LIMIT $3
        "#,
    )
    .bind(org_id)
    .bind(scim_directory_id)
    .bind(limit)
    .fetch_all(pool)
    .await
}

pub async fn list_scim_group_role_mappings(
    pool: &PgPool,
    org_id: &str,
    scim_directory_id: &str,
) -> Result<Vec<ScimGroupRoleMappingRow>, sqlx::Error> {
    sqlx::query_as::<_, ScimGroupRoleMappingRow>(
        r#"
        SELECT id, org_id, scim_directory_id, provider_group_id, role,
               created_by, updated_by, created_at, updated_at
        FROM scim_group_role_mappings
        WHERE org_id = $1 AND scim_directory_id = $2
        ORDER BY created_at ASC
        "#,
    )
    .bind(org_id)
    .bind(scim_directory_id)
    .fetch_all(pool)
    .await
}

pub async fn list_named_scim_group_role_mappings(
    pool: &PgPool,
    org_id: &str,
    scim_directory_id: &str,
) -> Result<Vec<NamedScimGroupRoleMappingRow>, sqlx::Error> {
    sqlx::query_as::<_, NamedScimGroupRoleMappingRow>(
        r#"
        SELECT m.id, m.org_id, m.scim_directory_id, m.provider_group_id, m.role,
               m.created_by, m.updated_by, m.created_at, m.updated_at,
               g.name AS group_name
        FROM scim_group_role_mappings m
        LEFT JOIN scim_group_state g
          ON g.org_id = m.org_id
         AND g.scim_directory_id = m.scim_directory_id
         AND g.provider_group_id = m.provider_group_id
        WHERE m.org_id = $1 AND m.scim_directory_id = $2
        ORDER BY m.created_at ASC
        "#,
    )
    .bind(org_id)
    .bind(scim_directory_id)
    .fetch_all(pool)
    .await
}

pub async fn get_scim_group_role_mapping_by_id(
    pool: &PgPool,
    id: &str,
    org_id: &str,
) -> Result<Option<ScimGroupRoleMappingRow>, sqlx::Error> {
    sqlx::query_as::<_, ScimGroupRoleMappingRow>(
        r#"
        SELECT id, org_id, scim_directory_id, provider_group_id, role,
               created_by, updated_by, created_at, updated_at
        FROM scim_group_role_mappings
        WHERE id = $1 AND org_id = $2
        "#,
    )
    .bind(id)
    .bind(org_id)
    .fetch_optional(pool)
    .await
}

pub async fn find_scim_group_role_mapping_by_group(
    pool: &PgPool,
    org_id: &str,
    scim_directory_id: &str,
    provider_group_id: &str,
) -> Result<Option<ScimGroupRoleMappingRow>, sqlx::Error> {
    sqlx::query_as::<_, ScimGroupRoleMappingRow>(
        r#"
        SELECT id, org_id, scim_directory_id, provider_group_id, role,
               created_by, updated_by, created_at, updated_at
        FROM scim_group_role_mappings
        WHERE org_id = $1 AND scim_directory_id = $2 AND provider_group_id = $3
        "#,
    )
    .bind(org_id)
    .bind(scim_directory_id)
    .bind(provider_group_id)
    .fetch_optional(pool)
    .await
}

pub async fn insert_scim_group_role_mapping(
    pool: &PgPool,
    id: &str,
    org_id: &str,
    scim_directory_id: &str,
    provider_group_id: &str,
    role: &str,
    created_by: Option<&str>,
) -> Result<ScimGroupRoleMappingRow, sqlx::Error> {
    sqlx::query_as::<_, ScimGroupRoleMappingRow>(
        r#"
        INSERT INTO scim_group_role_mappings (
            id, org_id, scim_directory_id, provider_group_id, role, created_by
        )
        VALUES ($1, $2, $3, $4, $5, $6)
        RETURNING id, org_id, scim_directory_id, provider_group_id, role,
                  created_by, updated_by, created_at, updated_at
        "#,
    )
    .bind(id)
    .bind(org_id)
    .bind(scim_directory_id)
    .bind(provider_group_id)
    .bind(role)
    .bind(created_by)
    .fetch_one(pool)
    .await
}

pub async fn update_scim_group_role_mapping_role(
    pool: &PgPool,
    id: &str,
    org_id: &str,
    role: &str,
    updated_by: Option<&str>,
) -> Result<Option<ScimGroupRoleMappingRow>, sqlx::Error> {
    sqlx::query_as::<_, ScimGroupRoleMappingRow>(
        r#"
        UPDATE scim_group_role_mappings
        SET role = $3, updated_by = $4, updated_at = now()
        WHERE id = $1 AND org_id = $2
        RETURNING id, org_id, scim_directory_id, provider_group_id, role,
                  created_by, updated_by, created_at, updated_at
        "#,
    )
    .bind(id)
    .bind(org_id)
    .bind(role)
    .bind(updated_by)
    .fetch_optional(pool)
    .await
}

pub async fn delete_scim_group_role_mapping(
    pool: &PgPool,
    id: &str,
    org_id: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query("DELETE FROM scim_group_role_mappings WHERE id = $1 AND org_id = $2")
        .bind(id)
        .bind(org_id)
        .execute(pool)
        .await?;
    Ok(res.rows_affected())
}

pub async fn list_scim_user_group_ids(
    pool: &PgPool,
    org_id: &str,
    scim_directory_id: &str,
    provider_user_id: &str,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        r#"
        SELECT provider_group_id FROM scim_user_groups
        WHERE org_id = $1 AND scim_directory_id = $2 AND provider_user_id = $3
        "#,
    )
    .bind(org_id)
    .bind(scim_directory_id)
    .bind(provider_user_id)
    .fetch_all(pool)
    .await
}

pub async fn list_scim_user_ids_for_group(
    pool: &PgPool,
    org_id: &str,
    scim_directory_id: &str,
    provider_group_id: &str,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        r#"
        SELECT provider_user_id FROM scim_user_groups
        WHERE org_id = $1 AND scim_directory_id = $2 AND provider_group_id = $3
        "#,
    )
    .bind(org_id)
    .bind(scim_directory_id)
    .bind(provider_group_id)
    .fetch_all(pool)
    .await
}

pub async fn add_scim_user_group(
    pool: &PgPool,
    id: &str,
    org_id: &str,
    scim_directory_id: &str,
    provider_user_id: &str,
    provider_group_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        INSERT INTO scim_user_groups (
            id, org_id, scim_directory_id, provider_user_id, provider_group_id
        )
        VALUES ($1, $2, $3, $4, $5)
        ON CONFLICT (scim_directory_id, provider_user_id, provider_group_id) DO NOTHING
        "#,
    )
    .bind(id)
    .bind(org_id)
    .bind(scim_directory_id)
    .bind(provider_user_id)
    .bind(provider_group_id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn remove_scim_user_group(
    pool: &PgPool,
    org_id: &str,
    scim_directory_id: &str,
    provider_user_id: &str,
    provider_group_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        DELETE FROM scim_user_groups
        WHERE org_id = $1 AND scim_directory_id = $2
          AND provider_user_id = $3 AND provider_group_id = $4
        "#,
    )
    .bind(org_id)
    .bind(scim_directory_id)
    .bind(provider_user_id)
    .bind(provider_group_id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn delete_scim_user_groups_for_user(
    pool: &PgPool,
    org_id: &str,
    scim_directory_id: &str,
    provider_user_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        DELETE FROM scim_user_groups
        WHERE org_id = $1 AND scim_directory_id = $2 AND provider_user_id = $3
        "#,
    )
    .bind(org_id)
    .bind(scim_directory_id)
    .bind(provider_user_id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn delete_scim_user_groups_for_group(
    pool: &PgPool,
    org_id: &str,
    scim_directory_id: &str,
    provider_group_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        DELETE FROM scim_user_groups
        WHERE org_id = $1 AND scim_directory_id = $2 AND provider_group_id = $3
        "#,
    )
    .bind(org_id)
    .bind(scim_directory_id)
    .bind(provider_group_id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn find_scim_member_by_email(
    pool: &PgPool,
    org_id: &str,
    email: &str,
) -> Result<Option<ScimMemberRow>, sqlx::Error> {
    sqlx::query_as::<_, ScimMemberRow>(
        r#"
        SELECT id, user_id, role, invited_by
        FROM org_members
        WHERE org_id = $1 AND (email = $2 OR lower(user_id) = $2)
        "#,
    )
    .bind(org_id)
    .bind(email)
    .fetch_optional(pool)
    .await
}

pub async fn update_scim_membership_by_email(
    pool: &PgPool,
    id: &str,
    org_id: &str,
    email: &str,
    role: &str,
    invited_by: Option<&str>,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        UPDATE org_members
        SET email = $3, role = $4, invited_by = coalesce($5, invited_by)
        WHERE id = $1 AND org_id = $2
        "#,
    )
    .bind(id)
    .bind(org_id)
    .bind(email)
    .bind(role)
    .bind(invited_by)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

pub async fn insert_scim_membership(
    pool: &PgPool,
    id: &str,
    org_id: &str,
    email: &str,
    role: &str,
    invited_by: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        INSERT INTO org_members (id, org_id, user_id, email, role, invited_by)
        VALUES ($1, $2, $3, $3, $4, $5)
        "#,
    )
    .bind(id)
    .bind(org_id)
    .bind(email)
    .bind(role)
    .bind(invited_by)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn delete_scim_membership_by_email(
    pool: &PgPool,
    org_id: &str,
    email: &str,
    invited_by: &str,
) -> Result<u64, sqlx::Error> {
    let res =
        sqlx::query("DELETE FROM org_members WHERE org_id = $1 AND email = $2 AND invited_by = $3")
            .bind(org_id)
            .bind(email)
            .bind(invited_by)
            .execute(pool)
            .await?;
    Ok(res.rows_affected())
}
