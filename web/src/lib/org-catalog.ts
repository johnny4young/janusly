/** Typed client for the organization context catalog (`/v1/catalog/*`). */
import { ApiError, contractApi } from '../api'
import { isGetCatalogLookupResponse } from './api-guards/operations/GetCatalogLookup'
import { isGetCatalogTypesResponse } from './api-guards/operations/GetCatalogTypes'
import { isGetCatalogTypesSlugEntriesResponse } from './api-guards/operations/GetCatalogTypesSlugEntries'
import { isPutCatalogTypesSlugResponse } from './api-guards/operations/PutCatalogTypesSlug'
import { isPutCatalogTypesSlugEntriesSyncResponse } from './api-guards/operations/PutCatalogTypesSlugEntriesSync'
import type {
  ApiResponse,
  CatalogEntry,
  CatalogLookupResponse,
  CatalogSyncEntryInput,
  CatalogSyncLinkInput,
  CatalogSyncRequest,
  CatalogSyncResult,
  CatalogType,
  CatalogTypeUpsertRequest,
} from './api-types.generated'
import { isNonNegativeSafeInteger, isRecord } from './guards'

export type {
  CatalogEntry,
  CatalogLookupResponse,
  CatalogSyncEntryInput,
  CatalogSyncResult,
  CatalogType,
}

export const CATALOG_SLUG_PATTERN = /^[a-z0-9][a-z0-9_-]{0,63}$/

/** Mirrors `orgcatalog.MaxListLimit`; the server defaults to 100 without it. */
export const CATALOG_ENTRY_LIST_LIMIT = 500

/** Source the server assigns when a sync names none (`orgcatalog.ValidateSource`). */
export const CATALOG_DEFAULT_SOURCE = 'api'

export type CatalogSourceConflict = {
  owners: Array<{ externalKey: string; source: string }>
  total: number
}

/** Owners and total from a 409 `catalog_source_conflict`, or null for any other error. */
export function catalogSourceConflict(error: unknown): CatalogSourceConflict | null {
  if (!(error instanceof ApiError) || error.code !== 'catalog_source_conflict') return null
  const { owners, total } = error.params ?? {}
  if (!Array.isArray(owners) || !isNonNegativeSafeInteger(total)) return null
  return {
    owners: owners.flatMap((owner) => (
      isRecord(owner) && typeof owner.externalKey === 'string' && typeof owner.source === 'string'
        ? [{ externalKey: owner.externalKey, source: owner.source }]
        : []
    )),
    total,
  }
}

export function listCatalogTypes(
  signal?: AbortSignal,
): Promise<ApiResponse<'GET /catalog/types'>> {
  return contractApi('GET /catalog/types', '/v1/catalog/types', undefined, {
    signal,
    guard: isGetCatalogTypesResponse,
  })
}

export function upsertCatalogType(
  slug: string,
  body: CatalogTypeUpsertRequest,
): Promise<ApiResponse<'PUT /catalog/types/{slug}'>> {
  return contractApi(
    'PUT /catalog/types/{slug}',
    `/v1/catalog/types/${encodeURIComponent(slug)}`,
    body,
    { guard: isPutCatalogTypesSlugResponse },
  )
}

export function listCatalogEntries(
  slug: string,
  signal?: AbortSignal,
): Promise<ApiResponse<'GET /catalog/types/{slug}/entries'>> {
  return contractApi(
    'GET /catalog/types/{slug}/entries',
    `/v1/catalog/types/${encodeURIComponent(slug)}/entries?limit=${CATALOG_ENTRY_LIST_LIMIT}`,
    undefined,
    { signal, guard: isGetCatalogTypesSlugEntriesResponse },
  )
}

export function syncCatalogEntries(
  slug: string,
  body: CatalogSyncRequest,
): Promise<CatalogSyncResult> {
  return contractApi(
    'PUT /catalog/types/{slug}/entries/sync',
    `/v1/catalog/types/${encodeURIComponent(slug)}/entries/sync`,
    body,
    { guard: isPutCatalogTypesSlugEntriesSyncResponse },
  )
}

export function lookupCatalog(
  params: { type: string; key: string; path?: string },
  signal?: AbortSignal,
): Promise<CatalogLookupResponse> {
  const query = new URLSearchParams({ type: params.type, key: params.key })
  if (params.path) query.set('path', params.path)
  return contractApi(
    'GET /catalog/lookup',
    `/v1/catalog/lookup?${query.toString()}`,
    undefined,
    { signal, guard: isGetCatalogLookupResponse },
  )
}

export type SyncEntriesParseError =
  | { code: 'invalid_json'; detail: string }
  | { code: 'not_array' }
  | { code: 'invalid_entry'; index: number }
  | { code: 'invalid_attributes'; index: number }
  | { code: 'invalid_link'; index: number; linkIndex: number }

export type SyncEntriesParseResult =
  | { ok: true; entries: CatalogSyncEntryInput[] }
  | { ok: false; error: SyncEntriesParseError }

/** Validate and normalize a pasted JSON array of declarative sync entries before submit. */
export function parseSyncEntriesJson(raw: string): SyncEntriesParseResult {
  let parsed: unknown
  try {
    parsed = JSON.parse(raw)
  } catch (err) {
    return {
      ok: false,
      error: {
        code: 'invalid_json',
        detail: err instanceof Error ? err.message : String(err),
      },
    }
  }
  if (!Array.isArray(parsed)) {
    return { ok: false, error: { code: 'not_array' } }
  }

  const entries: CatalogSyncEntryInput[] = []
  for (let index = 0; index < parsed.length; index += 1) {
    const item = parsed[index]
    if (!isRecord(item)) {
      return { ok: false, error: { code: 'invalid_entry', index } }
    }
    const externalKey = typeof item.externalKey === 'string' ? item.externalKey.trim() : ''
    const name = typeof item.name === 'string' ? item.name.trim() : ''
    if (!externalKey || !name) {
      return { ok: false, error: { code: 'invalid_entry', index } }
    }

    let attributes: Record<string, unknown> | undefined
    if (item.attributes !== undefined) {
      if (!isRecord(item.attributes)) {
        return { ok: false, error: { code: 'invalid_attributes', index } }
      }
      attributes = item.attributes
    }

    let links: CatalogSyncLinkInput[] | undefined
    if (item.links !== undefined) {
      if (!Array.isArray(item.links)) {
        return { ok: false, error: { code: 'invalid_link', index, linkIndex: 0 } }
      }
      links = []
      for (let linkIndex = 0; linkIndex < item.links.length; linkIndex += 1) {
        const link = item.links[linkIndex]
        if (!isRecord(link)) {
          return { ok: false, error: { code: 'invalid_link', index, linkIndex } }
        }
        const relation = typeof link.relation === 'string' ? link.relation.trim() : ''
        const targetType = typeof link.targetType === 'string' ? link.targetType.trim() : ''
        const targetKey = typeof link.targetKey === 'string' ? link.targetKey.trim() : ''
        if (!relation || !targetType || !targetKey) {
          return { ok: false, error: { code: 'invalid_link', index, linkIndex } }
        }
        links.push({ relation, targetType, targetKey })
      }
    }

    entries.push({
      externalKey,
      name,
      ...(attributes !== undefined ? { attributes } : {}),
      ...(links !== undefined ? { links } : {}),
    })
  }
  return { ok: true, entries }
}
