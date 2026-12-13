-- name: ListCatalogTypes :many
SELECT * FROM catalog_types
WHERE org_id = $1
ORDER BY slug ASC;

-- name: GetCatalogTypeBySlug :one
SELECT * FROM catalog_types
WHERE org_id = $1 AND slug = $2;

-- name: LockCatalogTypeBySlug :one
-- Serializes declarative syncs of one type.
SELECT * FROM catalog_types
WHERE org_id = $1 AND slug = $2
FOR UPDATE;

-- name: UpsertCatalogType :one
INSERT INTO catalog_types (id, org_id, slug, name, description, created_at, updated_at)
VALUES ($1, $2, $3, $4, $5, now(), now())
ON CONFLICT (org_id, slug) DO UPDATE
SET name = EXCLUDED.name,
    description = EXCLUDED.description,
    updated_at = now()
RETURNING *;

-- name: CountCatalogEntriesByType :many
SELECT type_id, count(*)::bigint AS entry_count
FROM catalog_entries
WHERE org_id = $1
GROUP BY type_id;

-- name: ListCatalogEntriesByType :many
SELECT * FROM catalog_entries
WHERE org_id = $1 AND type_id = $2
ORDER BY external_key ASC
LIMIT $3 OFFSET $4;

-- name: GetCatalogEntryByKey :one
SELECT e.id, e.org_id, e.type_id, t.slug AS type_slug, e.external_key, e.name, e.attributes_json, e.source, e.created_at, e.updated_at
FROM catalog_entries e
JOIN catalog_types t ON t.id = e.type_id AND t.org_id = e.org_id
WHERE e.org_id = $1 AND t.slug = $2 AND e.external_key = $3;

-- name: UpsertCatalogEntry :one
INSERT INTO catalog_entries (id, org_id, type_id, external_key, name, attributes_json, source, created_at, updated_at)
VALUES ($1, $2, $3, $4, $5, $6, $7, now(), now())
ON CONFLICT (org_id, type_id, external_key) DO UPDATE
SET name = EXCLUDED.name,
    attributes_json = EXCLUDED.attributes_json,
    source = EXCLUDED.source,
    updated_at = now()
RETURNING *;

-- name: ListCatalogEntriesOwnedByOtherSources :many
SELECT external_key, source FROM catalog_entries
WHERE org_id = @org_id AND type_id = @type_id AND source <> @source
  AND external_key = ANY(COALESCE(@keys::text[], ARRAY[]::text[]))
ORDER BY external_key ASC;

-- name: LockPrunableCatalogEntries :many
-- Locks the source's omitted entries FOR UPDATE before counting inbound links
-- so concurrent cross-type link inserts settle before the count snapshot.
SELECT id FROM catalog_entries
WHERE org_id = @org_id AND type_id = @type_id AND source = @source
  AND NOT (external_key = ANY(COALESCE(@keys::text[], ARRAY[]::text[])))
ORDER BY id ASC
FOR UPDATE;

-- name: DeleteCatalogEntriesAndCountInboundLinks :one
-- Deletes already-locked entry IDs and counts the links the FK cascade drops
-- from entries outside the batch; the batch replaces its own links anyway.
WITH inbound AS (
    SELECT count(*)::bigint AS n
    FROM catalog_links l
    WHERE l.org_id = @org_id
      AND l.to_entry_id = ANY(@ids::text[])
      AND NOT (l.from_entry_id = ANY(@ids::text[]))
      AND NOT (l.from_entry_id = ANY(COALESCE(@batch_ids::text[], ARRAY[]::text[])))
), deleted AS (
    DELETE FROM catalog_entries e
    WHERE e.org_id = @org_id AND e.id = ANY(@ids::text[])
    RETURNING e.id
)
SELECT (SELECT count(*) FROM deleted)::bigint AS pruned,
       (SELECT n FROM inbound)::bigint AS inbound_links;

-- name: DeleteCatalogLinksFromEntry :exec
DELETE FROM catalog_links
WHERE org_id = $1 AND from_entry_id = $2;

-- name: InsertCatalogLink :exec
INSERT INTO catalog_links (id, org_id, from_entry_id, relation, to_entry_id, created_at)
VALUES ($1, $2, $3, $4, $5, now())
ON CONFLICT (org_id, from_entry_id, relation, to_entry_id) DO NOTHING;

-- name: ListCatalogLinksFromEntries :many
SELECT l.from_entry_id, l.relation, t.slug AS to_type_slug, e.external_key AS to_external_key, e.name AS to_name
FROM catalog_links l
JOIN catalog_entries e ON e.id = l.to_entry_id AND e.org_id = l.org_id
JOIN catalog_types t ON t.id = e.type_id AND t.org_id = e.org_id
WHERE l.org_id = $1 AND l.from_entry_id = ANY($2::text[])
ORDER BY l.from_entry_id ASC, l.relation ASC, t.slug ASC, e.external_key ASC;

-- name: ListCatalogLinksByRelation :many
SELECT e.id, e.org_id, e.type_id, t.slug AS type_slug, e.external_key, e.name, e.attributes_json, e.source, e.created_at, e.updated_at
FROM catalog_links l
JOIN catalog_entries e ON e.id = l.to_entry_id AND e.org_id = l.org_id
JOIN catalog_types t ON t.id = e.type_id AND t.org_id = e.org_id
WHERE l.org_id = $1 AND l.from_entry_id = $2 AND l.relation = $3
ORDER BY t.slug ASC, e.external_key ASC
LIMIT 50;
