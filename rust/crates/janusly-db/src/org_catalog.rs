use chrono::{DateTime, Utc};
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool, Postgres, Transaction};

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct CatalogTypeRow {
    pub id: String,
    pub org_id: String,
    pub slug: String,
    pub name: String,
    pub description: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct CatalogTypeCountRow {
    pub type_id: String,
    pub entry_count: i64,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct CatalogEntryRow {
    pub id: String,
    pub org_id: String,
    pub type_id: String,
    pub external_key: String,
    pub name: String,
    pub attributes_json: Json<serde_json::Value>,
    pub source: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct CatalogEntryWithTypeRow {
    pub id: String,
    pub org_id: String,
    pub type_id: String,
    pub type_slug: String,
    pub external_key: String,
    pub name: String,
    pub attributes_json: Json<serde_json::Value>,
    pub source: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct CatalogLinkFromEntryRow {
    pub from_entry_id: String,
    pub relation: String,
    pub to_type_slug: String,
    pub to_external_key: String,
    pub to_name: String,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct CatalogSourceOwnerRow {
    pub external_key: String,
    pub source: String,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct CatalogPruneResultRow {
    pub pruned: i64,
    pub inbound_links: i64,
}

pub async fn list_catalog_types(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<CatalogTypeRow>, sqlx::Error> {
    sqlx::query_as::<_, CatalogTypeRow>(
        "SELECT id, org_id, slug, name, description, created_at, updated_at \
         FROM catalog_types WHERE org_id = $1 ORDER BY slug ASC",
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

pub async fn get_catalog_type_by_slug(
    pool: &PgPool,
    org_id: &str,
    slug: &str,
) -> Result<Option<CatalogTypeRow>, sqlx::Error> {
    sqlx::query_as::<_, CatalogTypeRow>(
        "SELECT id, org_id, slug, name, description, created_at, updated_at \
         FROM catalog_types WHERE org_id = $1 AND slug = $2",
    )
    .bind(org_id)
    .bind(slug)
    .fetch_optional(pool)
    .await
}

pub async fn lock_catalog_type_by_slug_tx(
    tx: &mut Transaction<'_, Postgres>,
    org_id: &str,
    slug: &str,
) -> Result<Option<CatalogTypeRow>, sqlx::Error> {
    sqlx::query_as::<_, CatalogTypeRow>(
        "SELECT id, org_id, slug, name, description, created_at, updated_at \
         FROM catalog_types WHERE org_id = $1 AND slug = $2 FOR UPDATE",
    )
    .bind(org_id)
    .bind(slug)
    .fetch_optional(&mut **tx)
    .await
}

pub async fn upsert_catalog_type_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: &str,
    org_id: &str,
    slug: &str,
    name: &str,
    description: &str,
) -> Result<CatalogTypeRow, sqlx::Error> {
    sqlx::query_as::<_, CatalogTypeRow>(
        "INSERT INTO catalog_types (id, org_id, slug, name, description, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, $5, now(), now()) \
         ON CONFLICT (org_id, slug) DO UPDATE \
         SET name = EXCLUDED.name, description = EXCLUDED.description, updated_at = now() \
         RETURNING id, org_id, slug, name, description, created_at, updated_at",
    )
    .bind(id)
    .bind(org_id)
    .bind(slug)
    .bind(name)
    .bind(description)
    .fetch_one(&mut **tx)
    .await
}

pub async fn count_catalog_entries_by_type(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<CatalogTypeCountRow>, sqlx::Error> {
    sqlx::query_as::<_, CatalogTypeCountRow>(
        "SELECT type_id, count(*)::bigint AS entry_count \
         FROM catalog_entries WHERE org_id = $1 GROUP BY type_id",
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

pub async fn count_catalog_entries_by_type_tx(
    tx: &mut Transaction<'_, Postgres>,
    org_id: &str,
) -> Result<Vec<CatalogTypeCountRow>, sqlx::Error> {
    sqlx::query_as::<_, CatalogTypeCountRow>(
        "SELECT type_id, count(*)::bigint AS entry_count \
         FROM catalog_entries WHERE org_id = $1 GROUP BY type_id",
    )
    .bind(org_id)
    .fetch_all(&mut **tx)
    .await
}

pub async fn list_catalog_entries_by_type(
    pool: &PgPool,
    org_id: &str,
    type_id: &str,
    limit: i32,
    offset: i32,
) -> Result<Vec<CatalogEntryRow>, sqlx::Error> {
    sqlx::query_as::<_, CatalogEntryRow>(
        "SELECT id, org_id, type_id, external_key, name, attributes_json, source, created_at, updated_at \
         FROM catalog_entries \
         WHERE org_id = $1 AND type_id = $2 \
         ORDER BY external_key ASC \
         LIMIT $3 OFFSET $4",
    )
    .bind(org_id)
    .bind(type_id)
    .bind(i64::from(limit))
    .bind(i64::from(offset))
    .fetch_all(pool)
    .await
}

pub async fn get_catalog_entry_by_key(
    conn: &mut PgConnection,
    org_id: &str,
    slug: &str,
    external_key: &str,
) -> Result<Option<CatalogEntryWithTypeRow>, sqlx::Error> {
    sqlx::query_as::<_, CatalogEntryWithTypeRow>(
        "SELECT e.id, e.org_id, e.type_id, t.slug AS type_slug, e.external_key, e.name, \
                e.attributes_json, e.source, e.created_at, e.updated_at \
         FROM catalog_entries e \
         JOIN catalog_types t ON t.id = e.type_id AND t.org_id = e.org_id \
         WHERE e.org_id = $1 AND t.slug = $2 AND e.external_key = $3",
    )
    .bind(org_id)
    .bind(slug)
    .bind(external_key)
    .fetch_optional(conn)
    .await
}

pub async fn get_catalog_entry_by_key_tx(
    tx: &mut Transaction<'_, Postgres>,
    org_id: &str,
    slug: &str,
    external_key: &str,
) -> Result<Option<CatalogEntryWithTypeRow>, sqlx::Error> {
    sqlx::query_as::<_, CatalogEntryWithTypeRow>(
        "SELECT e.id, e.org_id, e.type_id, t.slug AS type_slug, e.external_key, e.name, \
                e.attributes_json, e.source, e.created_at, e.updated_at \
         FROM catalog_entries e \
         JOIN catalog_types t ON t.id = e.type_id AND t.org_id = e.org_id \
         WHERE e.org_id = $1 AND t.slug = $2 AND e.external_key = $3",
    )
    .bind(org_id)
    .bind(slug)
    .bind(external_key)
    .fetch_optional(&mut **tx)
    .await
}

pub async fn list_catalog_entries_owned_by_other_sources_tx(
    tx: &mut Transaction<'_, Postgres>,
    org_id: &str,
    type_id: &str,
    source: &str,
    keys: &[String],
) -> Result<Vec<CatalogSourceOwnerRow>, sqlx::Error> {
    sqlx::query_as::<_, CatalogSourceOwnerRow>(
        "SELECT external_key, source FROM catalog_entries \
         WHERE org_id = $1 AND type_id = $2 AND source <> $3 \
           AND external_key = ANY(COALESCE($4::text[], ARRAY[]::text[])) \
         ORDER BY external_key ASC",
    )
    .bind(org_id)
    .bind(type_id)
    .bind(source)
    .bind(keys)
    .fetch_all(&mut **tx)
    .await
}

pub struct UpsertCatalogEntryParams<'a> {
    pub id: &'a str,
    pub org_id: &'a str,
    pub type_id: &'a str,
    pub external_key: &'a str,
    pub name: &'a str,
    pub attributes_json: &'a serde_json::Value,
    pub source: &'a str,
}

pub async fn upsert_catalog_entry_tx(
    tx: &mut Transaction<'_, Postgres>,
    params: UpsertCatalogEntryParams<'_>,
) -> Result<CatalogEntryRow, sqlx::Error> {
    sqlx::query_as::<_, CatalogEntryRow>(
        "INSERT INTO catalog_entries \
            (id, org_id, type_id, external_key, name, attributes_json, source, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, now(), now()) \
         ON CONFLICT (org_id, type_id, external_key) DO UPDATE \
         SET name = EXCLUDED.name, attributes_json = EXCLUDED.attributes_json, \
             source = EXCLUDED.source, updated_at = now() \
         RETURNING id, org_id, type_id, external_key, name, attributes_json, source, created_at, updated_at",
    )
    .bind(params.id)
    .bind(params.org_id)
    .bind(params.type_id)
    .bind(params.external_key)
    .bind(params.name)
    .bind(Json(params.attributes_json))
    .bind(params.source)
    .fetch_one(&mut **tx)
    .await
}

pub async fn lock_prunable_catalog_entries_tx(
    tx: &mut Transaction<'_, Postgres>,
    org_id: &str,
    type_id: &str,
    source: &str,
    keys: &[String],
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        "SELECT id FROM catalog_entries \
         WHERE org_id = $1 AND type_id = $2 AND source = $3 \
           AND NOT (external_key = ANY(COALESCE($4::text[], ARRAY[]::text[]))) \
         ORDER BY id ASC \
         FOR UPDATE",
    )
    .bind(org_id)
    .bind(type_id)
    .bind(source)
    .bind(keys)
    .fetch_all(&mut **tx)
    .await
}

pub async fn delete_catalog_entries_and_count_inbound_links_tx(
    tx: &mut Transaction<'_, Postgres>,
    org_id: &str,
    ids: &[String],
    batch_ids: &[String],
) -> Result<CatalogPruneResultRow, sqlx::Error> {
    sqlx::query_as::<_, CatalogPruneResultRow>(
        "WITH inbound AS ( \
            SELECT count(*)::bigint AS n \
            FROM catalog_links l \
            WHERE l.org_id = $1 \
              AND l.to_entry_id = ANY($2::text[]) \
              AND NOT (l.from_entry_id = ANY($2::text[])) \
              AND NOT (l.from_entry_id = ANY(COALESCE($3::text[], ARRAY[]::text[]))) \
         ), deleted AS ( \
            DELETE FROM catalog_entries e \
            WHERE e.org_id = $1 AND e.id = ANY($2::text[]) \
            RETURNING e.id \
         ) \
         SELECT (SELECT count(*) FROM deleted)::bigint AS pruned, \
                (SELECT n FROM inbound)::bigint AS inbound_links",
    )
    .bind(org_id)
    .bind(ids)
    .bind(batch_ids)
    .fetch_one(&mut **tx)
    .await
}

pub async fn delete_catalog_links_from_entry_tx(
    tx: &mut Transaction<'_, Postgres>,
    org_id: &str,
    from_entry_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM catalog_links WHERE org_id = $1 AND from_entry_id = $2")
        .bind(org_id)
        .bind(from_entry_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub async fn insert_catalog_link_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: &str,
    org_id: &str,
    from_entry_id: &str,
    relation: &str,
    to_entry_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO catalog_links (id, org_id, from_entry_id, relation, to_entry_id, created_at) \
         VALUES ($1, $2, $3, $4, $5, now()) \
         ON CONFLICT (org_id, from_entry_id, relation, to_entry_id) DO NOTHING",
    )
    .bind(id)
    .bind(org_id)
    .bind(from_entry_id)
    .bind(relation)
    .bind(to_entry_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn list_catalog_links_from_entries(
    pool: &PgPool,
    org_id: &str,
    entry_ids: &[String],
) -> Result<Vec<CatalogLinkFromEntryRow>, sqlx::Error> {
    if entry_ids.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_as::<_, CatalogLinkFromEntryRow>(
        "SELECT l.from_entry_id, l.relation, t.slug AS to_type_slug, \
                e.external_key AS to_external_key, e.name AS to_name \
         FROM catalog_links l \
         JOIN catalog_entries e ON e.id = l.to_entry_id AND e.org_id = l.org_id \
         JOIN catalog_types t ON t.id = e.type_id AND t.org_id = e.org_id \
         WHERE l.org_id = $1 AND l.from_entry_id = ANY($2::text[]) \
         ORDER BY l.from_entry_id ASC, l.relation ASC, t.slug ASC, e.external_key ASC",
    )
    .bind(org_id)
    .bind(entry_ids)
    .fetch_all(pool)
    .await
}

pub async fn list_catalog_links_by_relation(
    conn: &mut PgConnection,
    org_id: &str,
    from_entry_id: &str,
    relation: &str,
) -> Result<Vec<CatalogEntryWithTypeRow>, sqlx::Error> {
    sqlx::query_as::<_, CatalogEntryWithTypeRow>(
        "SELECT e.id, e.org_id, e.type_id, t.slug AS type_slug, e.external_key, e.name, \
                e.attributes_json, e.source, e.created_at, e.updated_at \
         FROM catalog_links l \
         JOIN catalog_entries e ON e.id = l.to_entry_id AND e.org_id = l.org_id \
         JOIN catalog_types t ON t.id = e.type_id AND t.org_id = e.org_id \
         WHERE l.org_id = $1 AND l.from_entry_id = $2 AND l.relation = $3 \
         ORDER BY t.slug ASC, e.external_key ASC \
         LIMIT 50",
    )
    .bind(org_id)
    .bind(from_entry_id)
    .bind(relation)
    .fetch_all(conn)
    .await
}
