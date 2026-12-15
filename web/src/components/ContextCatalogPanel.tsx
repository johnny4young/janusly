/**
 * Organization context catalog surface inside Settings › Organization.
 *
 * Viewers (`workflows.read`) can browse types, inspect entries/links, and run
 * bounded 2-hop lookups. Admin-rank roles with `org.config.write` can also
 * create or update types and run declarative JSON entry syncs.
 */

import { type FormEvent, useEffect, useState } from 'react'
import { BookMarked, Pencil, Plus, RefreshCw, Search, X } from 'lucide-react'

import { Button } from '@/components/ui/Button'
import { FormActions, FormField, TextAreaControl, TextInput } from '@/components/ui/Form'
import { currentSessionOrganization } from '../identity-context'
import { tApiError, useT } from '../i18n'
import type { Translate } from '../i18n/resources'
import { isRecord } from '../lib/guards'
import {
  CATALOG_DEFAULT_SOURCE,
  CATALOG_SLUG_PATTERN,
  catalogSourceConflict,
  listCatalogEntries,
  listCatalogTypes,
  lookupCatalog,
  parseSyncEntriesJson,
  syncCatalogEntries,
  upsertCatalogType,
  type CatalogEntry,
  type CatalogLookupResponse,
  type CatalogSyncEntryInput,
  type CatalogSyncResult,
  type CatalogType,
  type SyncEntriesParseError,
} from '../lib/org-catalog'
import { PLATFORM_TAG, useInvalidationNonce } from '../lib/query-cache'
import { useWorkflowStore } from '../store'
import { useConfirm } from './ConfirmDialog'
import { EmptyState } from './EmptyState'
import { LoadingSkeleton } from './LoadingSkeleton'
import './ContextCatalogPanel.css'

const CATALOG_TAGS = [PLATFORM_TAG, 'org-catalog'] as const
const CATALOG_MUTATION_TAGS = ['org-catalog'] as const

const SYNC_PLACEHOLDER = `[
  {
    "externalKey": "payments",
    "name": "Payments API",
    "attributes": { "tier": "tier-1" },
    "links": [{ "relation": "owned_by", "targetType": "team", "targetKey": "checkout" }]
  }
]`

function formatScalar(value: unknown): string {
  if (typeof value === 'string') return value
  if (typeof value === 'number' || typeof value === 'boolean') return String(value)
  if (value === null) return 'null'
  try {
    return JSON.stringify(value)
  } catch {
    return String(value)
  }
}

function summarizeAttributes(attributes: unknown): Array<[string, string]> {
  if (!isRecord(attributes)) return []
  return Object.entries(attributes).map(([key, value]) => [key, formatScalar(value)])
}

function formatLookupValue(value: unknown): string {
  if (typeof value === 'string') return value
  if (typeof value === 'number' || typeof value === 'boolean') return String(value)
  if (value === null || value === undefined) return 'null'
  try {
    return JSON.stringify(value, null, 2)
  } catch {
    return String(value)
  }
}

function formatSyncParseError(error: SyncEntriesParseError, t: Translate): string {
  switch (error.code) {
    case 'invalid_json':
      return t('contextCatalog.sync.error.invalidJson', { detail: error.detail })
    case 'not_array':
      return t('contextCatalog.sync.error.notArray')
    case 'invalid_entry':
      return t('contextCatalog.sync.error.invalidEntry', { index: error.index + 1 })
    case 'invalid_attributes':
      return t('contextCatalog.sync.error.invalidAttributes', { index: error.index + 1 })
    case 'invalid_link':
      return t('contextCatalog.sync.error.invalidLink', {
        index: error.index + 1,
        linkIndex: error.linkIndex + 1,
      })
  }
}

export function ContextCatalogPanel() {
  const { t } = useT()
  const confirm = useConfirm()
  const organization = useWorkflowStore((state) => currentSessionOrganization(state.identityContext))
  // Mirrors the write routes (admin rank and org.config.write); closed until the session loads.
  const canWrite = organization?.roleBase === 'admin' && organization.permissions.includes('org.config.write')
  const platformVersion = useInvalidationNonce(CATALOG_TAGS)
  const bumpPlatformVersion = useWorkflowStore((state) => state.bumpPlatformVersion)
  const addToast = useWorkflowStore((state) => state.addToast)

  const [types, setTypes] = useState<CatalogType[]>([])
  const [typesLoading, setTypesLoading] = useState(true)
  const [typesError, setTypesError] = useState<string | null>(null)
  const [selectedSlug, setSelectedSlug] = useState<string | null>(null)

  const [entries, setEntries] = useState<CatalogEntry[]>([])
  const [entriesLoading, setEntriesLoading] = useState(false)
  const [entriesError, setEntriesError] = useState<string | null>(null)

  // Admin create / update type form.
  const [showTypeForm, setShowTypeForm] = useState(false)
  const [editingSlug, setEditingSlug] = useState<string | null>(null)
  const [typeSlugInput, setTypeSlugInput] = useState('')
  const [typeNameInput, setTypeNameInput] = useState('')
  const [typeDescInput, setTypeDescInput] = useState('')
  const [typeSlugTouched, setTypeSlugTouched] = useState(false)
  const [typeSaving, setTypeSaving] = useState(false)
  const [typeFormError, setTypeFormError] = useState<string | null>(null)

  // Admin declarative sync form.
  const [showSyncForm, setShowSyncForm] = useState(false)
  const [syncJson, setSyncJson] = useState('')
  const [syncSource, setSyncSource] = useState('')
  const [pruneMissing, setPruneMissing] = useState(false)
  const [syncValidationError, setSyncValidationError] = useState<string | null>(null)
  const [syncSubmitting, setSyncSubmitting] = useState(false)
  const [syncSummary, setSyncSummary] = useState<CatalogSyncResult | null>(null)

  // 2-hop lookup tester (viewers + admins).
  // Follows the selected type until the user types their own.
  const [lookupTypeOverride, setLookupTypeOverride] = useState<string | null>(null)
  const [lookupKey, setLookupKey] = useState('')
  const [lookupPath, setLookupPath] = useState('')
  const [lookupRunning, setLookupRunning] = useState(false)
  const [lookupError, setLookupError] = useState<string | null>(null)
  const [lookupResult, setLookupResult] = useState<CatalogLookupResponse | null>(null)

  useEffect(() => {
    const controller = new AbortController()
    setTypesLoading(true)
    setTypesError(null)
    listCatalogTypes(controller.signal)
      .then((response) => {
        if (controller.signal.aborted) return
        setTypes(response.types)
        setSelectedSlug((current) => {
          if (current && response.types.some((item) => item.slug === current)) return current
          return response.types[0]?.slug ?? null
        })
      })
      .catch((err) => {
        if (controller.signal.aborted) return
        setTypesError(tApiError(err) || t('contextCatalog.error.loadTypes'))
      })
      .finally(() => {
        if (!controller.signal.aborted) setTypesLoading(false)
      })
    return () => controller.abort()
  }, [platformVersion, t])

  useEffect(() => {
    if (!selectedSlug) {
      setEntries([])
      setEntriesError(null)
      setEntriesLoading(false)
      return undefined
    }
    const controller = new AbortController()
    setEntriesLoading(true)
    setEntriesError(null)
    listCatalogEntries(selectedSlug, controller.signal)
      .then((response) => {
        if (controller.signal.aborted) return
        setEntries(response.entries)
      })
      .catch((err) => {
        if (controller.signal.aborted) return
        setEntries([])
        setEntriesError(tApiError(err) || t('contextCatalog.error.loadEntries'))
      })
      .finally(() => {
        if (!controller.signal.aborted) setEntriesLoading(false)
      })
    return () => controller.abort()
  }, [selectedSlug, platformVersion, t])

  const lookupType = lookupTypeOverride ?? selectedSlug ?? ''
  const selectedType = types.find((item) => item.slug === selectedSlug) ?? null
  const trimmedSlug = typeSlugInput.trim()
  const slugValid = CATALOG_SLUG_PATTERN.test(trimmedSlug)
  // PUT upserts, so creating an existing slug would silently overwrite it.
  const slugTaken = editingSlug === null && types.some((item) => item.slug === trimmedSlug)
  const slugError = typeSlugTouched && trimmedSlug.length > 0 && !slugValid
    ? t('contextCatalog.typeForm.slugInvalid')
    : slugTaken
      ? t('contextCatalog.typeForm.slugTaken')
      : undefined
  const canSaveType = slugValid && !slugTaken && typeNameInput.trim().length > 0 && !typeSaving

  function openCreateType() {
    setEditingSlug(null)
    setTypeSlugInput('')
    setTypeNameInput('')
    setTypeDescInput('')
    setTypeSlugTouched(false)
    setTypeFormError(null)
    setShowTypeForm(true)
  }

  function openEditType(type: CatalogType) {
    setEditingSlug(type.slug)
    setTypeSlugInput(type.slug)
    setTypeNameInput(type.name)
    setTypeDescInput(type.description)
    setTypeSlugTouched(false)
    setTypeFormError(null)
    setShowTypeForm(true)
  }

  function closeTypeForm() {
    setShowTypeForm(false)
    setEditingSlug(null)
    setTypeFormError(null)
  }

  async function submitType(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    setTypeSlugTouched(true)
    if (!canSaveType) return
    setTypeSaving(true)
    setTypeFormError(null)
    try {
      const result = await upsertCatalogType(trimmedSlug, {
        name: typeNameInput.trim(),
        description: typeDescInput.trim(),
      })
      addToast(t('contextCatalog.toast.typeSaved'), 'success')
      if (result.type.slug !== selectedSlug) selectType(result.type.slug)
      closeTypeForm()
      bumpPlatformVersion(CATALOG_MUTATION_TAGS)
    } catch (err) {
      const message = tApiError(err) || t('contextCatalog.error.saveType')
      setTypeFormError(message)
      addToast(message, 'error')
    } finally {
      setTypeSaving(false)
    }
  }

  function toggleSyncForm() {
    setShowSyncForm((open) => !open)
    setSyncValidationError(null)
    setSyncSummary(null)
  }

  function selectType(slug: string) {
    setSelectedSlug(slug)
    setShowSyncForm(false)
    setSyncJson('')
    setSyncSource('')
    setPruneMissing(false)
    setSyncSummary(null)
    setSyncValidationError(null)
  }

  /** Confirm copy for a pruning sync; without a known count it still warns. */
  function describePrune(batch: CatalogSyncEntryInput[], source: string): string {
    const batchKeys = new Set(batch.map((entry) => entry.externalKey))
    const removable = entries.filter((entry) => entry.source === source && !batchKeys.has(entry.externalKey)).length
    const unseen = Math.max(0, (selectedType?.entryCount ?? 0) - entries.length)
    const params = { source, type: selectedSlug ?? '' }
    if (unseen > 0) return t('contextCatalog.prune.bodyUpTo', { ...params, count: removable + unseen })
    return removable > 0
      ? t('contextCatalog.prune.body', { ...params, count: removable })
      : t('contextCatalog.prune.bodyUnknown', params)
  }

  async function submitSync(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (!selectedSlug || syncSubmitting) return
    const parsed = parseSyncEntriesJson(syncJson)
    if (!parsed.ok) {
      setSyncValidationError(formatSyncParseError(parsed.error, t))
      setSyncSummary(null)
      return
    }
    if (pruneMissing && parsed.entries.length === 0) {
      setSyncValidationError(t('contextCatalog.sync.error.emptyPrune'))
      setSyncSummary(null)
      return
    }
    const trimmedSource = syncSource.trim()
    const request = {
      entries: parsed.entries,
      pruneMissing,
      ...(trimmedSource ? { source: trimmedSource } : {}),
    }
    const prunePrompt = pruneMissing
      ? describePrune(parsed.entries, trimmedSource || CATALOG_DEFAULT_SOURCE)
      : null
    if (prunePrompt && !(await confirm({
      title: t('contextCatalog.prune.title'),
      body: prunePrompt,
      confirmLabel: t('contextCatalog.prune.confirm'),
      tone: 'danger',
    }))) return
    setSyncValidationError(null)
    setSyncSubmitting(true)
    try {
      let result: CatalogSyncResult
      try {
        result = await syncCatalogEntries(selectedSlug, request)
      } catch (err) {
        const conflict = catalogSourceConflict(err)
        if (!conflict || !(await confirm({
          title: t('contextCatalog.conflict.title'),
          body: t('contextCatalog.conflict.body', { count: conflict.total }),
          details: (
            <ul>
              {conflict.owners.map((owner) => (
                <li key={owner.externalKey}>{owner.externalKey} ({owner.source})</li>
              ))}
              {conflict.total > conflict.owners.length && (
                <li>{t('contextCatalog.conflict.more', { count: conflict.total - conflict.owners.length })}</li>
              )}
            </ul>
          ),
          confirmLabel: t('contextCatalog.conflict.confirm'),
        }))) throw err
        result = await syncCatalogEntries(selectedSlug, { ...request, reassignSource: true })
      }
      setSyncSummary(result)
      addToast(t('contextCatalog.toast.synced'), 'success')
      bumpPlatformVersion(CATALOG_MUTATION_TAGS)
    } catch (err) {
      const conflict = catalogSourceConflict(err)
      const message = conflict
        ? t('contextCatalog.conflict.body', { count: conflict.total })
        : tApiError(err) || t('contextCatalog.error.sync')
      setSyncValidationError(message)
      addToast(message, 'error')
    } finally {
      setSyncSubmitting(false)
    }
  }

  async function submitLookup(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    const targetType = lookupType.trim()
    const targetKey = lookupKey.trim()
    const targetPath = lookupPath.trim()
    if (!targetType || !targetKey || lookupRunning) return
    setLookupRunning(true)
    setLookupError(null)
    try {
      const result = await lookupCatalog({
        type: targetType,
        key: targetKey,
        ...(targetPath ? { path: targetPath } : {}),
      })
      setLookupResult(result)
    } catch (err) {
      setLookupResult(null)
      setLookupError(tApiError(err) || t('contextCatalog.error.lookup'))
    } finally {
      setLookupRunning(false)
    }
  }

  return (
    <section
      className="we-card we-catalog"
      aria-labelledby="context-catalog-heading"
      data-testid="context-catalog-panel"
    >
      <div className="we-card__header">
        <div>
          <div className="section-kicker">{t('contextCatalog.kicker')}</div>
          <h3 id="context-catalog-heading" className="we-catalog__title">
            <BookMarked size={16} aria-hidden="true" />
            <span>{t('contextCatalog.title')}</span>
          </h3>
        </div>
        {canWrite && (
          <div className="we-catalog__header-actions">
            <Button
              variant="secondary"
              size="sm"
              leadingIcon={showTypeForm ? <X size={14} /> : <Plus size={14} />}
              onClick={() => (showTypeForm ? closeTypeForm() : openCreateType())}
              data-testid="catalog-new-type-button"
            >
              {showTypeForm ? t('common.cancel') : t('contextCatalog.action.newType')}
            </Button>
          </div>
        )}
      </div>

      {canWrite && showTypeForm && (
        <form
          className="we-catalog__form"
          onSubmit={(event) => void submitType(event)}
          data-testid="catalog-type-form"
        >
          <div className="we-catalog__form-header">
            <h4>
              {editingSlug
                ? t('contextCatalog.typeForm.editTitle')
                : t('contextCatalog.typeForm.createTitle')}
            </h4>
          </div>
          <div className="we-catalog__form-grid">
            <FormField
              label={t('contextCatalog.typeForm.slug')}
              required
              error={slugError}
            >
              {(controlProps) => (
                <TextInput
                  {...controlProps}
                  value={typeSlugInput}
                  disabled={editingSlug !== null}
                  onChange={(event) => {
                    setTypeSlugInput(event.target.value)
                    setTypeSlugTouched(true)
                  }}
                  placeholder="service"
                  maxLength={64}
                  autoComplete="off"
                />
              )}
            </FormField>
            <FormField label={t('contextCatalog.typeForm.name')} required>
              {(controlProps) => (
                <TextInput
                  {...controlProps}
                  value={typeNameInput}
                  onChange={(event) => setTypeNameInput(event.target.value)}
                  placeholder="Services"
                  maxLength={120}
                />
              )}
            </FormField>
          </div>
          <FormField label={t('contextCatalog.typeForm.description')}>
            {(controlProps) => (
              <TextInput
                {...controlProps}
                value={typeDescInput}
                onChange={(event) => setTypeDescInput(event.target.value)}
                maxLength={500}
              />
            )}
          </FormField>
          {typeFormError && (
            <p className="helper-text helper-text--error" role="alert">{typeFormError}</p>
          )}
          <FormActions>
            <Button variant="ghost" size="sm" onClick={closeTypeForm}>
              {t('common.cancel')}
            </Button>
            <Button
              type="submit"
              variant="primary"
              size="sm"
              loading={typeSaving}
              loadingLabel={t('contextCatalog.action.saving')}
              disabled={!canSaveType}
              data-testid="catalog-save-type-button"
            >
              {t('contextCatalog.action.saveType')}
            </Button>
          </FormActions>
        </form>
      )}

      {typesLoading && <LoadingSkeleton rows={3} />}
      {typesError && (
        <p className="helper-text helper-text--error" role="alert">{typesError}</p>
      )}

      {!typesLoading && !typesError && types.length === 0 && (
        <EmptyState
          icon={<BookMarked />}
          kicker={t('contextCatalog.types.emptyKicker')}
          body={canWrite ? t('contextCatalog.types.emptyBody') : t('contextCatalog.types.emptyReadOnly')}
          testId="catalog-types-empty"
        />
      )}

      {!typesLoading && types.length > 0 && (
        <>
          <div
            className="we-catalog__types"
            role="group"
            aria-label={t('contextCatalog.types.navLabel')}
            data-testid="catalog-types-list"
          >
            {types.map((type) => {
              const active = type.slug === selectedSlug
              return (
                <button
                  key={type.id}
                  type="button"
                  className="we-catalog__type-tab"
                  aria-pressed={active}
                  data-testid={`catalog-type-${type.slug}`}
                  onClick={() => selectType(type.slug)}
                >
                  <span>{type.name}</span>
                  <span className="we-catalog__type-count">{type.entryCount}</span>
                </button>
              )
            })}
          </div>

          {selectedType && (
            <div className="we-catalog__type-bar">
              <div className="we-catalog__type-meta">
                <strong>{selectedType.name}</strong>
                <code>{selectedType.slug}</code>
                {selectedType.description && (
                  <span className="we-catalog__muted">{selectedType.description}</span>
                )}
              </div>
              {canWrite && (
                <div className="we-catalog__type-actions">
                  <Button
                    variant="ghost"
                    size="sm"
                    leadingIcon={<Pencil size={13} />}
                    onClick={() => openEditType(selectedType)}
                    data-testid="catalog-edit-type-button"
                  >
                    {t('contextCatalog.action.editType')}
                  </Button>
                  <Button
                    variant="secondary"
                    size="sm"
                    leadingIcon={showSyncForm ? <X size={13} /> : <RefreshCw size={13} />}
                    onClick={toggleSyncForm}
                    data-testid="catalog-sync-toggle-button"
                  >
                    {showSyncForm ? t('common.cancel') : t('contextCatalog.action.sync')}
                  </Button>
                </div>
              )}
            </div>
          )}

          {canWrite && selectedType && showSyncForm && (
            <form
              className="we-catalog__sync"
              onSubmit={(event) => void submitSync(event)}
              data-testid="catalog-sync-form"
            >
              <div className="we-catalog__form-header">
                <h4>{t('contextCatalog.sync.title', { slug: selectedType.slug })}</h4>
              </div>
              <FormField
                label={t('contextCatalog.sync.entriesLabel')}
                required
                error={syncValidationError ?? undefined}
              >
                {(controlProps) => (
                  <TextAreaControl
                    {...controlProps}
                    className="we-catalog__sync-textarea"
                    value={syncJson}
                    onChange={(event) => {
                      setSyncJson(event.target.value)
                      if (syncValidationError) setSyncValidationError(null)
                    }}
                    placeholder={SYNC_PLACEHOLDER}
                    spellCheck={false}
                    data-testid="catalog-sync-json-input"
                  />
                )}
              </FormField>
              <div className="we-catalog__sync-options">
                <FormField label={t('contextCatalog.sync.sourceLabel')}>
                  {(controlProps) => (
                    <TextInput
                      {...controlProps}
                      value={syncSource}
                      onChange={(event) => setSyncSource(event.target.value)}
                      placeholder="api"
                      maxLength={64}
                      autoComplete="off"
                    />
                  )}
                </FormField>
                <label className="we-catalog__checkbox">
                  <input
                    type="checkbox"
                    checked={pruneMissing}
                    onChange={(event) => setPruneMissing(event.target.checked)}
                    data-testid="catalog-sync-prune-checkbox"
                  />
                  {t('contextCatalog.sync.pruneMissing')}
                </label>
              </div>
              <FormActions>
                <Button variant="ghost" size="sm" onClick={toggleSyncForm}>
                  {t('common.cancel')}
                </Button>
                <Button
                  type="submit"
                  variant="primary"
                  size="sm"
                  loading={syncSubmitting}
                  loadingLabel={t('contextCatalog.action.syncing')}
                  disabled={syncJson.trim().length === 0 || syncSubmitting || entriesLoading}
                  data-testid="catalog-sync-submit-button"
                >
                  {t('contextCatalog.action.runSync')}
                </Button>
              </FormActions>
            </form>
          )}

          {syncSummary && (
            <div className="we-catalog__sync-summary" role="status" data-testid="catalog-sync-summary">
              <span>
                {syncSummary.links > 0
                  ? t('contextCatalog.sync.summaryWithDetails', {
                      slug: syncSummary.typeSlug,
                      upserted: syncSummary.upserted,
                      pruned: syncSummary.pruned,
                      links: syncSummary.links,
                    })
                  : t('contextCatalog.sync.summary', {
                      slug: syncSummary.typeSlug,
                      upserted: syncSummary.upserted,
                      pruned: syncSummary.pruned,
                    })}
              </span>
              {syncSummary.reassigned > 0 && (
                <span>{t('contextCatalog.sync.reassigned', { count: syncSummary.reassigned })}</span>
              )}
              {syncSummary.prunedInboundLinks > 0 && (
                <span>{t('contextCatalog.sync.prunedInboundLinks', { count: syncSummary.prunedInboundLinks })}</span>
              )}
              {syncSummary.redactedFields > 0 && (
                <span>{t('contextCatalog.sync.redactedNotice', { count: syncSummary.redactedFields })}</span>
              )}
            </div>
          )}

          {entriesLoading && <LoadingSkeleton rows={3} />}
          {entriesError && (
            <p className="helper-text helper-text--error" role="alert">{entriesError}</p>
          )}
          {!entriesLoading && !entriesError && selectedType && entries.length === 0 && (
            <EmptyState
              icon={<BookMarked />}
              kicker={t('contextCatalog.entries.emptyKicker', { name: selectedType.name })}
              body={canWrite ? t('contextCatalog.entries.emptyBody') : t('contextCatalog.entries.emptyReadOnly')}
              testId="catalog-entries-empty"
            />
          )}
          {!entriesLoading && !entriesError && selectedType && entries.length < selectedType.entryCount && entries.length > 0 && (
            <p className="helper-text" role="status" data-testid="catalog-entries-truncated">
              {t('contextCatalog.entries.truncated', { shown: entries.length, total: selectedType.entryCount })}
            </p>
          )}
          {!entriesLoading && !entriesError && selectedType && entries.length > 0 && (
            <div
              className="we-catalog__table-wrap"
              tabIndex={0}
              role="region"
              aria-label={t('contextCatalog.entries.tableLabel', { name: selectedType.name })}
              data-testid="catalog-entries-table"
            >
              <table className="we-catalog__table">
                <thead>
                  <tr>
                    <th scope="col">{t('contextCatalog.entries.col.key')}</th>
                    <th scope="col">{t('contextCatalog.entries.col.name')}</th>
                    <th scope="col">{t('contextCatalog.entries.col.attributes')}</th>
                    <th scope="col">{t('contextCatalog.entries.col.links')}</th>
                    <th scope="col">{t('contextCatalog.entries.col.source')}</th>
                  </tr>
                </thead>
                <tbody>
                  {entries.map((entry) => {
                    const attrPairs = summarizeAttributes(entry.attributes)
                    return (
                      <tr key={entry.id} data-testid={`catalog-entry-${entry.externalKey}`}>
                        <td><code>{entry.externalKey}</code></td>
                        <td>{entry.name}</td>
                        <td>
                          {attrPairs.length > 0 ? (
                            <div className="we-catalog__attr-list">
                              {attrPairs.map(([key, value]) => (
                                <span key={key} className="we-catalog__attr-chip">
                                  {key}={value}
                                </span>
                              ))}
                            </div>
                          ) : (
                            <span className="we-catalog__muted">—</span>
                          )}
                        </td>
                        <td>
                          {entry.links.length > 0 ? (
                            <div className="we-catalog__link-list">
                              {entry.links.map((link) => (
                                <span
                                  key={`${link.relation}:${link.targetType}:${link.targetKey}`}
                                  className="we-catalog__link-chip"
                                >
                                  {link.relation} → {link.targetType}:{link.targetKey}
                                </span>
                              ))}
                            </div>
                          ) : (
                            <span className="we-catalog__muted">—</span>
                          )}
                        </td>
                        <td>
                          <span className="we-pill" data-tone="neutral">{entry.source}</span>
                        </td>
                      </tr>
                    )
                  })}
                </tbody>
              </table>
            </div>
          )}
        </>
      )}

      <div className="we-catalog__lookup" data-testid="catalog-lookup-tester">
        <div className="we-catalog__form-header">
          <h4>{t('contextCatalog.lookup.title')}</h4>
        </div>
        <form className="we-catalog__lookup-form" onSubmit={(event) => void submitLookup(event)}>
          <FormField label={t('contextCatalog.lookup.type')} required>
            {(controlProps) => (
              <TextInput
                {...controlProps}
                value={lookupType}
                onChange={(event) => setLookupTypeOverride(event.target.value)}
                placeholder="service"
                autoComplete="off"
                data-testid="catalog-lookup-type-input"
              />
            )}
          </FormField>
          <FormField label={t('contextCatalog.lookup.key')} required>
            {(controlProps) => (
              <TextInput
                {...controlProps}
                value={lookupKey}
                onChange={(event) => setLookupKey(event.target.value)}
                placeholder="payments"
                autoComplete="off"
                data-testid="catalog-lookup-key-input"
              />
            )}
          </FormField>
          <FormField label={t('contextCatalog.lookup.path')}>
            {(controlProps) => (
              <TextInput
                {...controlProps}
                value={lookupPath}
                onChange={(event) => setLookupPath(event.target.value)}
                placeholder="owned_by.slack_channel"
                autoComplete="off"
                data-testid="catalog-lookup-path-input"
              />
            )}
          </FormField>
          <Button
            type="submit"
            variant="secondary"
            size="md"
            leadingIcon={<Search size={14} />}
            loading={lookupRunning}
            loadingLabel={t('contextCatalog.action.lookingUp')}
            disabled={lookupType.trim().length === 0 || lookupKey.trim().length === 0 || lookupRunning}
            data-testid="catalog-lookup-submit-button"
          >
            {t('contextCatalog.action.lookup')}
          </Button>
        </form>

        {lookupError && (
          <p className="helper-text helper-text--error" role="alert">{lookupError}</p>
        )}

        {lookupResult && (
          <div className="we-catalog__lookup-result" role="status" data-testid="catalog-lookup-result">
            <div className="we-catalog__lookup-badges">
              <span className="we-pill" data-tone={lookupResult.found ? 'success' : 'neutral'}>
                {t(lookupResult.found ? 'contextCatalog.lookup.found' : 'contextCatalog.lookup.notFound')}
              </span>
              <span className="we-pill" data-tone="neutral">
                {t('contextCatalog.lookup.hops', { count: lookupResult.hops })}
              </span>
              {lookupResult.cycleDetected && (
                <span className="we-pill" data-tone="warning" data-testid="catalog-lookup-cycle">
                  {t('contextCatalog.lookup.cycleDetected')}
                </span>
              )}
            </div>

            {lookupResult.found ? (
              <>
                <pre
                  className="we-catalog__lookup-value"
                  aria-label={t('contextCatalog.lookup.resolvedValue')}
                  data-testid="catalog-lookup-value"
                >
                  {formatLookupValue(lookupResult.value)}
                </pre>
                {lookupResult.entry && (
                  <div className="we-catalog__lookup-meta">
                    <span>
                      {t('contextCatalog.lookup.resolvedEntry')}:{' '}
                      <strong>{lookupResult.entry.name}</strong>{' '}
                      <code>{lookupResult.entry.type}:{lookupResult.entry.externalKey}</code>
                    </span>
                  </div>
                )}
              </>
            ) : (
              <span className="we-catalog__muted">
                {lookupResult.path
                  ? t('contextCatalog.lookup.noMatchPath', {
                      path: lookupResult.path,
                      type: lookupResult.type,
                      key: lookupResult.key,
                    })
                  : t('contextCatalog.lookup.noMatch', {
                      type: lookupResult.type,
                      key: lookupResult.key,
                    })}
              </span>
            )}
          </div>
        )}
      </div>
    </section>
  )
}
