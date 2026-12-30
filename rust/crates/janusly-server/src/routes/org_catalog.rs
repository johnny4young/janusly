use std::collections::{HashMap, HashSet};
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::extract::{Extension, Path, State};
use axum::http::header::{self, HeaderValue};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use janusly_core::orgcatalog::{
    CatalogError, DEFAULT_LIST_LIMIT, MAX_COALESCE_KEYS, MAX_LINKS_PER_ENTRY, MAX_LIST_LIMIT,
    MAX_LOOKUP_HOPS, MAX_REPORTED_OWNERS, MAX_SYNC_ENTRIES, decode_sanitized_attributes,
    sanitize_attributes, validate_description, validate_entry_name, validate_external_key,
    validate_lookup_path, validate_relation, validate_slug, validate_source, validate_type_name,
};
use janusly_core::rbac::Role;
use janusly_core::wire::format_rfc3339_nano;
use janusly_db::credentials::{NewAuditLog, insert_audit_log_row_tx};
use janusly_db::org_catalog::{
    self as db_cat, CatalogEntryWithTypeRow, CatalogTypeRow, UpsertCatalogEntryParams,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::auth::{AuthContext, RouteGate};
use crate::response::{OpResult, write_versioned};
use crate::routes::{authenticate_and_gate, query_first, query_pairs};
use crate::{AppState, RequestId};

const TYPE_BODY_LIMIT: usize = 32 << 10;
const SYNC_BODY_LIMIT: usize = 1 << 20;
const SYNC_ATTEMPTS: usize = 3;

const CATALOG_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("workflows.read"),
};

const CATALOG_WRITE_GATE: RouteGate = RouteGate {
    role: Some(Role::Admin),
    permission: Some("org.config.write"),
};

pub async fn list_types(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, CATALOG_READ_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_versioned(&req_id, list_types_core(&state, &ctx).await)
}

pub async fn upsert_type(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(slug): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, CATALOG_WRITE_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_versioned(&req_id, upsert_type_core(&state, &ctx, &slug, body).await)
}

pub async fn list_entries(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(slug): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, CATALOG_READ_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_versioned(&req_id, list_entries_core(&state, &ctx, &slug, &uri).await)
}

pub async fn sync_entries(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(slug): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, CATALOG_WRITE_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    let (res, retry_after) = sync_entries_core(&state, &ctx, &slug, body).await;
    let mut response = write_versioned(&req_id, res);
    if let Some(secs) = retry_after
        && let Ok(val) = HeaderValue::from_str(&secs.to_string())
    {
        response.headers_mut().insert(header::RETRY_AFTER, val);
    }
    response
}

pub async fn lookup(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, CATALOG_READ_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_versioned(&req_id, lookup_core(&state, &ctx, &uri).await)
}

fn catalog_type_wire(row: &CatalogTypeRow, entry_count: i64) -> Value {
    serde_json::json!({
        "createdAt": format_rfc3339_nano(row.created_at),
        "description": row.description,
        "entryCount": entry_count,
        "id": row.id,
        "name": row.name,
        "slug": row.slug,
        "updatedAt": format_rfc3339_nano(row.updated_at),
    })
}

async fn list_types_core(state: &AppState, ctx: &AuthContext) -> OpResult {
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    let rows = match db_cat::list_catalog_types(pool, &ctx.org_id).await {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    };
    let counts: HashMap<String, i64> =
        match db_cat::count_catalog_entries_by_type(pool, &ctx.org_id).await {
            Ok(c) => c.into_iter().map(|r| (r.type_id, r.entry_count)).collect(),
            Err(_) => return OpResult::internal_error(),
        };
    let types: Vec<Value> = rows
        .iter()
        .map(|row| catalog_type_wire(row, counts.get(&row.id).copied().unwrap_or(0)))
        .collect();
    OpResult::ok(&serde_json::json!({ "types": types }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpsertCatalogTypeRequest {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

async fn upsert_type_core(state: &AppState, ctx: &AuthContext, slug: &str, body: Body) -> OpResult {
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    let bytes = match read_bounded_body(body, TYPE_BODY_LIMIT).await {
        Ok(b) => b,
        Err(BodyReadError::TooLarge) => {
            return OpResult::error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "server_request_failed",
                "Request body too large",
                None,
            );
        }
        Err(BodyReadError::ReadFailed) => {
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "catalog_type_invalid",
                "Invalid JSON body",
                None,
            );
        }
    };
    let Ok(parsed) = serde_json::from_slice::<UpsertCatalogTypeRequest>(&bytes) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "catalog_type_invalid",
            "Invalid JSON body",
            None,
        );
    };

    if let Err(err) = validate_slug(slug) {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "catalog_type_invalid",
            err.to_string(),
            None,
        );
    }
    let name = match validate_type_name(parsed.name.as_deref().unwrap_or("")) {
        Ok(n) => n,
        Err(err) => {
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "catalog_type_invalid",
                err.to_string(),
                None,
            );
        }
    };
    let description = match validate_description(parsed.description.as_deref().unwrap_or("")) {
        Ok(d) => d,
        Err(err) => {
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "catalog_type_invalid",
                err.to_string(),
                None,
            );
        }
    };

    let Ok(mut tx) = pool.begin().await else {
        return OpResult::internal_error();
    };
    let new_id = Uuid::new_v4().to_string();
    let row = match db_cat::upsert_catalog_type_tx(
        &mut tx,
        &new_id,
        &ctx.org_id,
        slug,
        &name,
        &description,
    )
    .await
    {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    };
    let counts = match db_cat::count_catalog_entries_by_type_tx(&mut tx, &ctx.org_id).await {
        Ok(c) => c,
        Err(_) => return OpResult::internal_error(),
    };
    let entry_count = counts
        .into_iter()
        .find(|c| c.type_id == row.id)
        .map_or(0, |c| c.entry_count);

    let audit_id = Uuid::new_v4().to_string();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let meta = serde_json::json!({
        "name": row.name,
        "slug": row.slug,
    });
    if insert_audit_log_row_tx(
        &mut tx,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "catalog.type.upserted",
            target_type: Some("catalog_type"),
            target_id: Some(&row.slug),
            metadata: &meta,
        },
    )
    .await
    .is_err()
    {
        return OpResult::internal_error();
    }

    if tx.commit().await.is_err() {
        return OpResult::internal_error();
    }
    OpResult::ok(&serde_json::json!({
        "type": catalog_type_wire(&row, entry_count),
    }))
}

async fn list_entries_core(state: &AppState, ctx: &AuthContext, slug: &str, uri: &Uri) -> OpResult {
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    let pairs = query_pairs(uri);
    let mut limit = DEFAULT_LIST_LIMIT;
    if let Some(raw) = query_first(&pairs, "limit")
        && !raw.is_empty()
    {
        match raw.parse::<i32>() {
            Ok(n) if n > 0 => limit = n.min(MAX_LIST_LIMIT),
            _ => {
                return OpResult::error(
                    StatusCode::BAD_REQUEST,
                    "catalog_query_invalid",
                    "limit must be a positive integer",
                    None,
                );
            }
        }
    }
    let mut offset = 0i32;
    if let Some(raw) = query_first(&pairs, "offset")
        && !raw.is_empty()
    {
        match raw.parse::<i32>() {
            Ok(n) if (0..=100_000).contains(&n) => offset = n,
            _ => {
                return OpResult::error(
                    StatusCode::BAD_REQUEST,
                    "catalog_query_invalid",
                    "offset must be a non-negative integer",
                    None,
                );
            }
        }
    }

    if let Err(err) = validate_slug(slug) {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "catalog_type_invalid",
            err.to_string(),
            None,
        );
    }

    let Some(cat_type) = (match db_cat::get_catalog_type_by_slug(pool, &ctx.org_id, slug).await {
        Ok(t) => t,
        Err(_) => return OpResult::internal_error(),
    }) else {
        return OpResult::error(
            StatusCode::NOT_FOUND,
            "catalog_type_not_found",
            "Catalog type not found",
            None,
        );
    };

    let counts = match db_cat::count_catalog_entries_by_type(pool, &ctx.org_id).await {
        Ok(c) => c,
        Err(_) => return OpResult::internal_error(),
    };
    let entry_count = counts
        .into_iter()
        .find(|c| c.type_id == cat_type.id)
        .map_or(0, |c| c.entry_count);

    let rows =
        match db_cat::list_catalog_entries_by_type(pool, &ctx.org_id, &cat_type.id, limit, offset)
            .await
        {
            Ok(r) => r,
            Err(_) => return OpResult::internal_error(),
        };

    let entry_ids: Vec<String> = rows.iter().map(|r| r.id.clone()).collect();
    let link_rows =
        match db_cat::list_catalog_links_from_entries(pool, &ctx.org_id, &entry_ids).await {
            Ok(l) => l,
            Err(_) => return OpResult::internal_error(),
        };
    let mut links_by_entry: HashMap<String, Vec<Value>> = HashMap::new();
    for link in link_rows {
        links_by_entry
            .entry(link.from_entry_id)
            .or_default()
            .push(serde_json::json!({
                "relation": link.relation,
                "targetKey": link.to_external_key,
                "targetName": link.to_name,
                "targetType": link.to_type_slug,
            }));
    }

    let entries: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            let links = links_by_entry.remove(&row.id).unwrap_or_default();
            let attrs = decode_sanitized_attributes(&row.attributes_json.0);
            serde_json::json!({
                "attributes": attrs,
                "createdAt": format_rfc3339_nano(row.created_at),
                "externalKey": row.external_key,
                "id": row.id,
                "links": links,
                "name": row.name,
                "source": row.source,
                "type": cat_type.slug,
                "updatedAt": format_rfc3339_nano(row.updated_at),
            })
        })
        .collect();

    OpResult::ok(&serde_json::json!({
        "entries": entries,
        "type": catalog_type_wire(&cat_type, entry_count),
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SyncLinkInput {
    #[serde(default)]
    relation: Option<String>,
    #[serde(default)]
    target_type: Option<String>,
    #[serde(default)]
    target_key: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SyncEntryInput {
    #[serde(default)]
    external_key: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    attributes: Option<Map<String, Value>>,
    #[serde(default)]
    links: Option<Vec<SyncLinkInput>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SyncCatalogEntriesRequest {
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    prune_missing: Option<bool>,
    #[serde(default)]
    allow_empty_prune: Option<bool>,
    #[serde(default)]
    reassign_source: Option<bool>,
    #[serde(default)]
    entries: Option<Vec<SyncEntryInput>>,
}

struct PreparedLink {
    relation: String,
    target_type: String,
    target_key: String,
}

struct PreparedEntry {
    external_key: String,
    name: String,
    attrs_json: Value,
    links: Vec<PreparedLink>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SourceOwnerWire {
    external_key: String,
    source: String,
}

enum SyncAttemptError {
    TypeNotFound,
    SourceConflict {
        source: String,
        owners: Vec<SourceOwnerWire>,
        total: usize,
    },
    UnknownLinkTarget(String),
    Contended,
    Internal,
}

struct SyncOutcome {
    type_slug: String,
    upserted: usize,
    pruned: i64,
    pruned_inbound_links: i64,
    reassigned: usize,
    links: usize,
    redacted_fields: usize,
}

async fn sync_entries_core(
    state: &AppState,
    ctx: &AuthContext,
    slug: &str,
    body: Body,
) -> (OpResult, Option<u64>) {
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return (OpResult::internal_error(), None);
    };
    let bytes = match read_bounded_body(body, SYNC_BODY_LIMIT).await {
        Ok(b) => b,
        Err(BodyReadError::TooLarge) => {
            return (
                OpResult::error(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "server_request_failed",
                    "Request body too large",
                    None,
                ),
                None,
            );
        }
        Err(BodyReadError::ReadFailed) => {
            return (
                OpResult::error(
                    StatusCode::BAD_REQUEST,
                    "catalog_sync_invalid",
                    "Invalid JSON body",
                    None,
                ),
                None,
            );
        }
    };
    let Ok(parsed) = serde_json::from_slice::<SyncCatalogEntriesRequest>(&bytes) else {
        return (
            OpResult::error(
                StatusCode::BAD_REQUEST,
                "catalog_sync_invalid",
                "Invalid JSON body",
                None,
            ),
            None,
        );
    };
    let Some(raw_entries) = parsed.entries else {
        return (
            OpResult::error(
                StatusCode::BAD_REQUEST,
                "catalog_sync_invalid",
                "entries is required",
                None,
            ),
            None,
        );
    };

    let prune_missing = parsed.prune_missing.unwrap_or(false);
    let allow_empty_prune = parsed.allow_empty_prune.unwrap_or(false);
    let reassign_source = parsed.reassign_source.unwrap_or(false);

    let (source, mut prepared, redacted_fields) = match prepare_sync_batch(
        slug,
        parsed.source.as_deref().unwrap_or(""),
        prune_missing,
        allow_empty_prune,
        raw_entries,
    ) {
        Ok(v) => v,
        Err(msg) => {
            return (
                OpResult::error(StatusCode::BAD_REQUEST, "catalog_sync_invalid", msg, None),
                None,
            );
        }
    };

    prepared.sort_by(|a, b| a.external_key.cmp(&b.external_key));

    let mut delay = Duration::from_millis(25);
    for attempt in 1..=SYNC_ATTEMPTS {
        match run_sync_tx(
            pool,
            ctx,
            slug,
            &source,
            prune_missing,
            allow_empty_prune,
            reassign_source,
            &prepared,
            redacted_fields,
        )
        .await
        {
            Ok(outcome) => {
                return (
                    OpResult::ok(&serde_json::json!({
                        "links": outcome.links,
                        "pruned": outcome.pruned,
                        "prunedInboundLinks": outcome.pruned_inbound_links,
                        "reassigned": outcome.reassigned,
                        "redactedFields": outcome.redacted_fields,
                        "typeSlug": outcome.type_slug,
                        "upserted": outcome.upserted,
                    })),
                    None,
                );
            }
            Err(SyncAttemptError::Contended) if attempt < SYNC_ATTEMPTS => {
                tokio::time::sleep(delay).await;
                delay *= 2;
            }
            Err(SyncAttemptError::Contended) => {
                return (
                    OpResult::error(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "catalog_sync_contended",
                        "Catalog sync collided with a concurrent sync; retry",
                        None,
                    ),
                    Some(1),
                );
            }
            Err(SyncAttemptError::TypeNotFound) => {
                return (
                    OpResult::error(
                        StatusCode::NOT_FOUND,
                        "catalog_type_not_found",
                        "Catalog type not found",
                        None,
                    ),
                    None,
                );
            }
            Err(SyncAttemptError::SourceConflict {
                source,
                owners,
                total,
            }) => {
                let parts: Vec<String> = owners
                    .iter()
                    .map(|o| format!("{} ({})", o.external_key, o.source))
                    .collect();
                let mut msg = format!("entries owned by another source: {}", parts.join(", "));
                let extra = total.saturating_sub(owners.len());
                if extra > 0 {
                    msg.push_str(&format!(" and {extra} more"));
                }
                msg.push_str(&format!("; set reassignSource to move them to {source:?}"));
                let mut params = Map::new();
                params.insert("owners".to_owned(), serde_json::json!(owners));
                params.insert("total".to_owned(), Value::from(total));
                return (
                    OpResult::error(
                        StatusCode::CONFLICT,
                        "catalog_source_conflict",
                        msg,
                        Some(params),
                    ),
                    None,
                );
            }
            Err(SyncAttemptError::UnknownLinkTarget(msg)) => {
                return (
                    OpResult::error(StatusCode::BAD_REQUEST, "catalog_sync_invalid", msg, None),
                    None,
                );
            }
            Err(SyncAttemptError::Internal) => {
                return (OpResult::internal_error(), None);
            }
        }
    }

    (OpResult::internal_error(), None)
}

fn prepare_sync_batch(
    slug: &str,
    raw_source: &str,
    prune_missing: bool,
    allow_empty_prune: bool,
    entries: Vec<SyncEntryInput>,
) -> Result<(String, Vec<PreparedEntry>, usize), String> {
    validate_slug(slug).map_err(|e| e.to_string())?;
    let source = validate_source(raw_source).map_err(|e| e.to_string())?;
    if prune_missing && entries.is_empty() && !allow_empty_prune {
        return Err(format!(
            "invalid catalog input: pruneMissing with no entries deletes every entry from source {source:?}; set allowEmptyPrune to confirm"
        ));
    }
    if entries.len() > MAX_SYNC_ENTRIES {
        return Err(format!(
            "invalid catalog input: batch size {} exceeds maximum {MAX_SYNC_ENTRIES} entries",
            entries.len()
        ));
    }

    let mut seen_keys = HashSet::with_capacity(entries.len());
    let mut prepared = Vec::with_capacity(entries.len());
    let mut total_redacted = 0usize;

    for (i, entry) in entries.into_iter().enumerate() {
        let external_key = entry.external_key.unwrap_or_default();
        validate_external_key(&external_key).map_err(|e| format!("entries[{i}]: {e}"))?;
        if !seen_keys.insert(external_key.clone()) {
            return Err(format!(
                "invalid catalog input: duplicate externalKey {external_key:?} in sync batch"
            ));
        }
        let name = validate_entry_name(entry.name.as_deref().unwrap_or(""))
            .map_err(|e| format!("entries[{i}]: {e}"))?;
        let (clean_attrs, redacted) = sanitize_attributes(entry.attributes.as_ref())
            .map_err(|e| format!("entries[{i}]: {e}"))?;
        total_redacted += redacted;

        let raw_links = entry.links.unwrap_or_default();
        if raw_links.len() > MAX_LINKS_PER_ENTRY {
            return Err(format!(
                "entries[{i}]: invalid catalog input: exceeds maximum {MAX_LINKS_PER_ENTRY} links"
            ));
        }
        let mut links = Vec::with_capacity(raw_links.len());
        for (j, link) in raw_links.into_iter().enumerate() {
            let relation = link.relation.unwrap_or_default();
            let target_type = link.target_type.unwrap_or_default();
            let target_key = link.target_key.unwrap_or_default();
            validate_relation(&relation).map_err(|e| format!("entries[{i}].links[{j}]: {e}"))?;
            validate_slug(&target_type)
                .map_err(|e| format!("entries[{i}].links[{j}]: targetType: {e}"))?;
            validate_external_key(&target_key)
                .map_err(|e| format!("entries[{i}].links[{j}]: targetKey: {e}"))?;
            links.push(PreparedLink {
                relation,
                target_type,
                target_key,
            });
        }

        prepared.push(PreparedEntry {
            external_key,
            name,
            attrs_json: Value::Object(clean_attrs),
            links,
        });
    }

    Ok((source, prepared, total_redacted))
}

#[allow(clippy::too_many_arguments)]
async fn run_sync_tx(
    pool: &PgPool,
    ctx: &AuthContext,
    slug: &str,
    source: &str,
    prune_missing: bool,
    allow_empty_prune: bool,
    reassign_source: bool,
    prepared: &[PreparedEntry],
    redacted_fields: usize,
) -> Result<SyncOutcome, SyncAttemptError> {
    let mut tx = pool.begin().await.map_err(map_sqlx_err)?;
    let Some(cat_type) = db_cat::lock_catalog_type_by_slug_tx(&mut tx, &ctx.org_id, slug)
        .await
        .map_err(map_sqlx_err)?
    else {
        return Err(SyncAttemptError::TypeNotFound);
    };

    let keys: Vec<String> = prepared.iter().map(|e| e.external_key.clone()).collect();
    let owned = db_cat::list_catalog_entries_owned_by_other_sources_tx(
        &mut tx,
        &ctx.org_id,
        &cat_type.id,
        source,
        &keys,
    )
    .await
    .map_err(map_sqlx_err)?;

    if !owned.is_empty() && !reassign_source {
        let owners = owned
            .iter()
            .take(MAX_REPORTED_OWNERS)
            .map(|r| SourceOwnerWire {
                external_key: r.external_key.clone(),
                source: r.source.clone(),
            })
            .collect();
        return Err(SyncAttemptError::SourceConflict {
            source: source.to_owned(),
            owners,
            total: owned.len(),
        });
    }

    let mut entry_ids = Vec::with_capacity(prepared.len());
    for item in prepared {
        let new_id = Uuid::new_v4().to_string();
        let row = db_cat::upsert_catalog_entry_tx(
            &mut tx,
            UpsertCatalogEntryParams {
                id: &new_id,
                org_id: &ctx.org_id,
                type_id: &cat_type.id,
                external_key: &item.external_key,
                name: &item.name,
                attributes_json: &item.attrs_json,
                source,
            },
        )
        .await
        .map_err(map_sqlx_err)?;
        entry_ids.push(row.id);
    }

    let mut pruned_count = 0i64;
    let mut pruned_inbound = 0i64;
    if prune_missing {
        let doomed_ids = db_cat::lock_prunable_catalog_entries_tx(
            &mut tx,
            &ctx.org_id,
            &cat_type.id,
            source,
            &keys,
        )
        .await
        .map_err(map_sqlx_err)?;
        if !doomed_ids.is_empty() {
            let res = db_cat::delete_catalog_entries_and_count_inbound_links_tx(
                &mut tx,
                &ctx.org_id,
                &doomed_ids,
                &entry_ids,
            )
            .await
            .map_err(map_sqlx_err)?;
            pruned_count = res.pruned;
            pruned_inbound = res.inbound_links;
        }
    }

    let mut resolved_targets: HashMap<(String, String), String> = HashMap::new();
    let mut total_links = 0usize;
    for (i, item) in prepared.iter().enumerate() {
        let from_id = &entry_ids[i];
        db_cat::delete_catalog_links_from_entry_tx(&mut tx, &ctx.org_id, from_id)
            .await
            .map_err(map_sqlx_err)?;
        let mut seen_links = HashSet::with_capacity(item.links.len());
        for link in &item.links {
            let tk = (link.target_type.clone(), link.target_key.clone());
            let to_id = if let Some(cached) = resolved_targets.get(&tk) {
                cached.clone()
            } else {
                let Some(target) = db_cat::get_catalog_entry_by_key_tx(
                    &mut tx,
                    &ctx.org_id,
                    &link.target_type,
                    &link.target_key,
                )
                .await
                .map_err(map_sqlx_err)?
                else {
                    return Err(SyncAttemptError::UnknownLinkTarget(format!(
                        "catalog link target not found: {}:{}",
                        link.target_type, link.target_key
                    )));
                };
                resolved_targets.insert(tk, target.id.clone());
                target.id
            };
            let dedupe = format!("{}\0{to_id}", link.relation);
            if !seen_links.insert(dedupe) {
                continue;
            }
            let link_id = Uuid::new_v4().to_string();
            if let Err(err) = db_cat::insert_catalog_link_tx(
                &mut tx,
                &link_id,
                &ctx.org_id,
                from_id,
                &link.relation,
                &to_id,
            )
            .await
            {
                if is_fk_violation(&err) {
                    return Err(SyncAttemptError::UnknownLinkTarget(format!(
                        "catalog link target not found: {}:{}",
                        link.target_type, link.target_key
                    )));
                }
                return Err(map_sqlx_err(err));
            }
            total_links += 1;
        }
    }

    let audit_id = Uuid::new_v4().to_string();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let meta = serde_json::json!({
        "allowEmptyPrune": allow_empty_prune,
        "links": total_links,
        "pruneMissing": prune_missing,
        "pruned": pruned_count,
        "prunedInboundLinks": pruned_inbound,
        "reassigned": owned.len(),
        "reassignSource": reassign_source,
        "redactedFields": redacted_fields,
        "slug": cat_type.slug,
        "source": source,
        "upserted": prepared.len(),
    });
    insert_audit_log_row_tx(
        &mut tx,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "catalog.entries.synced",
            target_type: Some("catalog_type"),
            target_id: Some(&cat_type.slug),
            metadata: &meta,
        },
    )
    .await
    .map_err(map_sqlx_err)?;

    tx.commit().await.map_err(map_sqlx_err)?;

    Ok(SyncOutcome {
        type_slug: cat_type.slug,
        upserted: prepared.len(),
        pruned: pruned_count,
        pruned_inbound_links: pruned_inbound,
        reassigned: owned.len(),
        links: total_links,
        redacted_fields,
    })
}

async fn lookup_core(state: &AppState, ctx: &AuthContext, uri: &Uri) -> OpResult {
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    let pairs = query_pairs(uri);
    let type_slug = query_first(&pairs, "type").unwrap_or("");
    let key = query_first(&pairs, "key").unwrap_or("");
    let fallback_key = query_first(&pairs, "fallbackKey").unwrap_or("");
    let path = query_first(&pairs, "path").unwrap_or("");

    let mut raw_keys = vec![key];
    if !fallback_key.is_empty() {
        raw_keys.push(fallback_key);
    }

    match lookup_coalesce(pool, &ctx.org_id, type_slug, &raw_keys, path).await {
        Ok(res) => OpResult::ok(&serde_json::json!({
            "cycleDetected": res.cycle_detected,
            "entry": res.entry,
            "found": res.found,
            "hops": res.hops,
            "key": res.key,
            "path": res.path,
            "resolvedKey": res.resolved_key,
            "type": res.type_slug,
            "value": res.value,
        })),
        Err(LookupError::Validation(err)) => OpResult::error(
            StatusCode::BAD_REQUEST,
            "catalog_lookup_invalid",
            err.to_string(),
            None,
        ),
        Err(LookupError::Db) => OpResult::internal_error(),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EntrySummaryWire {
    pub(crate) id: String,
    #[serde(rename = "type")]
    pub(crate) type_slug: String,
    pub(crate) external_key: String,
    pub(crate) name: String,
    pub(crate) attributes: Map<String, Value>,
    pub(crate) source: String,
}

pub(crate) struct LookupOutput {
    pub(crate) found: bool,
    pub(crate) type_slug: String,
    pub(crate) key: String,
    pub(crate) resolved_key: Option<String>,
    pub(crate) path: String,
    pub(crate) hops: usize,
    pub(crate) cycle_detected: bool,
    pub(crate) entry: Option<EntrySummaryWire>,
    pub(crate) value: Value,
}

pub(crate) enum LookupError {
    Validation(CatalogError),
    Db,
}

pub(crate) async fn lookup_coalesce(
    pool: &PgPool,
    org_id: &str,
    type_slug: &str,
    keys: &[&str],
    path: &str,
) -> Result<LookupOutput, LookupError> {
    let mut conn = pool.acquire().await.map_err(|_| LookupError::Db)?;
    lookup_coalesce_on(&mut conn, org_id, type_slug, keys, path).await
}

pub(crate) async fn lookup_coalesce_on(
    conn: &mut PgConnection,
    org_id: &str,
    type_slug: &str,
    keys: &[&str],
    path: &str,
) -> Result<LookupOutput, LookupError> {
    validate_slug(type_slug).map_err(LookupError::Validation)?;
    let segments = validate_lookup_path(path).map_err(LookupError::Validation)?;

    let mut candidates: Vec<&str> = Vec::with_capacity(keys.len());
    let mut seen: HashSet<&str> = HashSet::with_capacity(keys.len());
    for &k in keys {
        if k.is_empty() || !seen.insert(k) {
            continue;
        }
        validate_external_key(k).map_err(LookupError::Validation)?;
        candidates.push(k);
    }
    if candidates.is_empty() {
        return Err(LookupError::Validation(CatalogError::InvalidInput(
            "invalid catalog input: at least one lookup key is required".to_owned(),
        )));
    }
    if candidates.len() > MAX_COALESCE_KEYS {
        return Err(LookupError::Validation(CatalogError::InvalidInput(
            format!(
                "invalid catalog input: at most {MAX_COALESCE_KEYS} candidate keys are allowed"
            ),
        )));
    }

    let mut first_result: Option<LookupOutput> = None;
    for (idx, &candidate) in candidates.iter().enumerate() {
        let mut res = lookup_one(conn, org_id, type_slug, candidate, path, &segments).await?;
        if idx == 0 {
            if res.found {
                res.key = candidates[0].to_owned();
                return Ok(res);
            }
            first_result = Some(res);
            continue;
        }
        if res.found {
            res.key = candidates[0].to_owned();
            return Ok(res);
        }
        if res.cycle_detected
            && let Some(ref mut first) = first_result
        {
            first.cycle_detected = true;
        }
    }

    let mut out = first_result.expect("at least one candidate");
    out.key = candidates[0].to_owned();
    Ok(out)
}

async fn lookup_one(
    conn: &mut PgConnection,
    org_id: &str,
    type_slug: &str,
    key: &str,
    path: &str,
    segments: &[String],
) -> Result<LookupOutput, LookupError> {
    let mut base = LookupOutput {
        found: false,
        type_slug: type_slug.to_owned(),
        key: key.to_owned(),
        resolved_key: None,
        path: path.to_owned(),
        hops: 0,
        cycle_detected: false,
        entry: None,
        value: Value::Null,
    };

    let Some(mut current) = db_cat::get_catalog_entry_by_key(conn, org_id, type_slug, key)
        .await
        .map_err(|_| LookupError::Db)?
    else {
        return Ok(base);
    };

    let resolved_key = current.external_key.clone();
    if segments.is_empty() {
        base.found = true;
        base.resolved_key = Some(resolved_key);
        base.entry = Some(entry_summary(&current));
        base.value = entry_value_map(&current);
        return Ok(base);
    }

    let mut visited = HashSet::new();
    visited.insert(current.id.clone());
    let mut hops = 0usize;

    for (idx, segment) in segments.iter().enumerate() {
        let is_last = idx == segments.len() - 1;
        if hops < MAX_LOOKUP_HOPS && validate_relation(segment).is_ok() {
            let targets =
                db_cat::list_catalog_links_by_relation(conn, org_id, &current.id, segment)
                    .await
                    .map_err(|_| LookupError::Db)?;
            if !targets.is_empty() {
                let next = targets.into_iter().find(|t| !visited.contains(&t.id));
                let Some(next_entry) = next else {
                    base.hops = hops;
                    base.cycle_detected = true;
                    return Ok(base);
                };
                current = next_entry;
                visited.insert(current.id.clone());
                hops += 1;
                if is_last {
                    base.found = true;
                    base.resolved_key = Some(resolved_key);
                    base.hops = hops;
                    base.entry = Some(entry_summary(&current));
                    base.value = entry_value_map(&current);
                    return Ok(base);
                }
                continue;
            }
        }

        if !is_last {
            if hops >= MAX_LOOKUP_HOPS {
                return Err(LookupError::Validation(CatalogError::HopLimitExceeded(
                    "catalog lookup exceeds maximum 2 relation hops".to_owned(),
                )));
            }
            base.hops = hops;
            return Ok(base);
        }

        let attrs = decode_sanitized_attributes(&current.attributes_json.0);
        if let Some(val) = resolve_attribute_or_field(&current, &attrs, segment) {
            base.found = true;
            base.resolved_key = Some(resolved_key);
            base.hops = hops;
            base.entry = Some(entry_summary(&current));
            base.value = val;
            return Ok(base);
        }

        if hops >= MAX_LOOKUP_HOPS && validate_relation(segment).is_ok() {
            let targets =
                db_cat::list_catalog_links_by_relation(conn, org_id, &current.id, segment)
                    .await
                    .map_err(|_| LookupError::Db)?;
            if !targets.is_empty() {
                return Err(LookupError::Validation(CatalogError::HopLimitExceeded(
                    "catalog lookup exceeds maximum 2 relation hops".to_owned(),
                )));
            }
        }

        base.hops = hops;
        return Ok(base);
    }

    Ok(base)
}

fn entry_summary(row: &CatalogEntryWithTypeRow) -> EntrySummaryWire {
    EntrySummaryWire {
        id: row.id.clone(),
        type_slug: row.type_slug.clone(),
        external_key: row.external_key.clone(),
        name: row.name.clone(),
        attributes: decode_sanitized_attributes(&row.attributes_json.0),
        source: row.source.clone(),
    }
}

fn entry_value_map(row: &CatalogEntryWithTypeRow) -> Value {
    let attrs = decode_sanitized_attributes(&row.attributes_json.0);
    serde_json::json!({
        "attributes": attrs,
        "externalKey": row.external_key,
        "id": row.id,
        "name": row.name,
        "source": row.source,
        "type": row.type_slug,
    })
}

fn resolve_attribute_or_field(
    row: &CatalogEntryWithTypeRow,
    attrs: &Map<String, Value>,
    segment: &str,
) -> Option<Value> {
    if let Some(v) = attrs.get(segment) {
        return Some(v.clone());
    }
    match segment {
        "name" => Some(Value::String(row.name.clone())),
        "externalKey" | "external_key" => Some(Value::String(row.external_key.clone())),
        "type" => Some(Value::String(row.type_slug.clone())),
        "source" => Some(Value::String(row.source.clone())),
        _ => None,
    }
}

enum BodyReadError {
    TooLarge,
    ReadFailed,
}

async fn read_bounded_body(body: Body, max_bytes: usize) -> Result<Vec<u8>, BodyReadError> {
    let bytes = to_bytes(body, max_bytes.saturating_add(1))
        .await
        .map_err(|_| BodyReadError::TooLarge)?;
    if bytes.len() > max_bytes {
        return Err(BodyReadError::TooLarge);
    }
    if bytes.is_empty() {
        return Err(BodyReadError::ReadFailed);
    }
    Ok(bytes.to_vec())
}

fn is_fk_violation(err: &sqlx::Error) -> bool {
    matches!(
        err,
        sqlx::Error::Database(db_err) if db_err.code().as_deref() == Some("23503")
    )
}

fn map_sqlx_err(err: sqlx::Error) -> SyncAttemptError {
    if let sqlx::Error::Database(ref db_err) = err
        && matches!(db_err.code().as_deref(), Some("40P01") | Some("40001"))
    {
        return SyncAttemptError::Contended;
    }
    SyncAttemptError::Internal
}
