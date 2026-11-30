/**
 * Workflow version history list. Resource invalidation refreshes the owned
 * history snapshot. Two modes:
 *
 *   - **Default**: clicking a version row hydrates the canvas with that
 *     DAG. Same behaviour the panel always had.
 *   - **Compare**: toggled via the "Compare" button. Each row gets a
 *     checkbox; picking two rows expands a `<WorkflowDiffView>` panel
 *     inline below the list. Older version is rendered on the left
 *     regardless of click order. The pair, or the draft against its source
 *     version, can also open as a marked graph over the canvas.
 *
 * Used by `RightPanel.tsx` (Inspector tab → version history).
 */

import { lazy, Suspense, useCallback, useEffect, useRef, useState } from 'react'
import { GitCompare, History, RotateCcw, Sparkles, X } from 'lucide-react'
import { api } from '../api'
import { readWorkflowVersionPage, type WorkflowVersionRow } from '../lib/list-contract'
import { useWorkflowStore } from '../store'
import type { WorkflowDefinition } from '../types'
import { RollbackConfirmDialog } from './RollbackConfirmDialog'
import { WorkflowDiffView } from './WorkflowDiffView'
import { EmptyState } from './EmptyState'
import { useConfirm } from './ConfirmDialog'
import { getResolvedLocale, useT } from '../i18n'
import { t as runtimeT } from '../i18n/runtime'
import { sessionCan } from '../identity-context'
import { currentSavedHistoryAuthority, ownCanvas } from '../lib/canvas-authority'
import './VersionHistoryPanel.css'
import { PLATFORM_TAG, useResourceRefresh } from '../lib/query-cache'
import { Button } from './ui/Button'
import { ActorGlyph } from './ui/ActorGlyph'
import { actorFromView } from '../lib/actors'
import { loadVersionCanvasCompare } from './version-compare-loader'

const AuthoringExperienceRegistry = lazy(() => import('./AuthoringExperienceRegistry'))
const VersionCanvasCompare = lazy(loadVersionCanvasCompare)

const VERSION_HISTORY_TAGS = [PLATFORM_TAG, 'workflows', 'versions', 'rollouts'] as const

type VersionRow = WorkflowVersionRow

/**
 * Improvement suggestion as the API returns it. Mirrors the helper's
 * `SuggestImprovementItem` after the route's per-suggestion validation
 * + sanitisation pass — every workflow here is already engine-valid.
 */
type ImprovementSuggestion = {
  workflow: WorkflowDefinition
  rationale: string
  approachLabel: string
  confidence: number
}

function improvementConfidencePercent(value: number): number {
  if (!Number.isFinite(value)) return 0
  return Math.round(Math.min(1, Math.max(0, value)) * 100)
}

/**
 * State machine for the "Suggest improvement" affordance. The button
 * lives in Compare mode below the diff and is only available to
 * editors / admins. Each terminal state renders a different cluster of
 * UI: idle shows just the button; loading disables it; ai mounts a
 * second `<WorkflowDiffView>` with chips to switch between angles;
 * fallback shows a ribbon with the AI error and the original workflow
 * left untouched.
 */
type ImprovementState =
  | { kind: 'idle' }
  | { kind: 'loading' }
  | {
      kind: 'ai'
      suggestions: ImprovementSuggestion[]
      activeIdx: number
      base: VersionRow
    }
  | { kind: 'fallback'; aiError: string }

// The history is a keyset page, newest first; the next page starts below
// the oldest version already shown.
const VERSIONS_PAGE_SIZE = 50

function approachLabelText(label: string): string {
  return runtimeT(`versionHistory.approach.${label}`, { defaultValue: label })
}

/** Render the version-history list for the active workflow with click-to-hydrate. */
export function VersionHistoryPanel() {
  const scope = useWorkflowStore(historyScope)
  return <ScopedVersionHistory key={scope} scope={scope} />
}

const historyScope = currentSavedHistoryAuthority

function ScopedVersionHistory({ scope }: { scope: string }) {
  const { t } = useT()
  const confirm = useConfirm()
  // The keyed wrapper subscribes to every contextual value used here.
  const { currentWorkflowId, currentWorkflowSaved, identityContext, hydrateWorkflow, addToast, userId } = useWorkflowStore.getState()
  const [refreshNonce, refresh] = useResourceRefresh(VERSION_HISTORY_TAGS)
  const [versions, setVersions] = useState<VersionRow[]>([])
  const [hasMoreVersions, setHasMoreVersions] = useState(false)
  const [loadingMore, setLoadingMore] = useState(false)
  const [compareMode, setCompareMode] = useState(false)
  const [selectedIds, setSelectedIds] = useState<string[]>([])
  // Retain the exact diff the operator opened; refresh clears this pair.
  const [rollbackPair, setRollbackPair] = useState<{ current: VersionRow; target: VersionRow } | null>(null)
  const [improvement, setImprovement] = useState<ImprovementState>({ kind: 'idle' })
  const [canvasOpen, setCanvasOpen] = useState(false)
  const workflowDirty = useWorkflowStore(state => state.workflowDirty)
  const [loadState, setLoadState] = useState<'loading' | 'ready' | 'error'>('loading')
  const owner = useRef<AbortController | null>(null)
  const suggestion = useRef<AbortController | null>(null)
  const current = useCallback((request: AbortController | null): request is AbortController =>
    request !== null && !request.signal.aborted && historyScope(useWorkflowStore.getState()) === scope, [scope])

  useEffect(() => {
    // Expire at the first change, including a batched return before React paints.
    const request = ownCanvas(refresh, historyScope)
    owner.current = request
    setVersions([])
    setHasMoreVersions(false)
    setLoadingMore(false)
    setRollbackPair(null)
    setImprovement({ kind: 'idle' })
    setLoadState('loading')
    const loadVersions = async () => {
      if (!currentWorkflowId || !currentWorkflowSaved) {
        setLoadState('ready')
        return
      }
      try {
        const rows = await readWorkflowVersionPage(currentWorkflowId, { limit: VERSIONS_PAGE_SIZE }, request.signal)
        if (!current(request)) return
        setVersions(rows)
        setLoadState('ready')
        setHasMoreVersions(rows.length >= VERSIONS_PAGE_SIZE)
        setSelectedIds(prev => prev.filter(id => rows.some(version => version.id === id)))
        if (rows.length < 2) setCompareMode(false)
      } catch (error) {
        if (!current(request)) return
        setLoadState('error')
        addToast(error instanceof Error ? error.message : t('versionHistory.loadFailed'), 'error')
      }
    }
    void loadVersions()
    return () => {
      request.abort()
      suggestion.current?.abort()
    }
  }, [addToast, current, currentWorkflowId, currentWorkflowSaved, refresh, refreshNonce, t])

  const canRollback = sessionCan(identityContext, 'workflows.write')
  const canSuggest = sessionCan(identityContext, 'ai.write')

  // Resolve the two selected rows; sort by version asc so the older one
  // is always on the left regardless of click order.
  const selectedVersions = versions.filter(version => selectedIds.includes(version.id))
    .sort((left, right) => left.version - right.version)
  const comparePair = selectedVersions.length === 2 ? selectedVersions as [VersionRow, VersionRow] : null

  const onRowClick = async (version: VersionRow) => {
    if (compareMode) {
      toggleSelected(version.id)
      return
    }
    const request = owner.current
    const revision = useWorkflowStore.getState().workflowRevision
    if (!current(request)) return
    // Loading an old version replaces the canvas — same unsaved-work guard
    // as the App-level hydrate paths.
    if (useWorkflowStore.getState().workflowDirty) {
      const proceed = await confirm({
        title: t('unsavedGuard.title'),
        body: t('unsavedGuard.body'),
        confirmLabel: t('unsavedGuard.discard'),
        tone: 'danger',
      })
      if (!proceed) return
    }
    if (!current(request) || useWorkflowStore.getState().workflowRevision !== revision) return
    hydrateWorkflow({ ...version.dagJson, id: currentWorkflowId }, { version: { id: version.id, version: version.version } })
    addToast(t('versionHistory.loaded', { version: version.version }), 'success')
  }

  const toggleSelected = (id: string) => {
    setSelectedIds((prev) => {
      if (prev.includes(id)) return prev.filter((existing) => existing !== id)
      // Cap at 2 — drop the oldest selection so the operator's most recent
      // two clicks are the ones that count.
      const next = [...prev, id]
      return next.length <= 2 ? next : next.slice(-2)
    })
  }

  const onLoadMoreVersions = async () => {
    const request = owner.current
    if (!current(request) || !currentWorkflowId || loadingMore || versions.length === 0) return
    const oldest = versions[versions.length - 1].version
    setLoadingMore(true)
    try {
      const rows = await readWorkflowVersionPage(currentWorkflowId, { limit: VERSIONS_PAGE_SIZE, beforeVersion: oldest }, request.signal)
      if (!current(request)) return
      setVersions((prev) => [...prev, ...rows.filter((row) => !prev.some((known) => known.id === row.id))])
      setHasMoreVersions(rows.length >= VERSIONS_PAGE_SIZE)
    } catch (error) {
      if (current(request)) addToast(error instanceof Error ? error.message : t('versionHistory.loadFailed'), 'error')
    } finally {
      if (current(request)) setLoadingMore(false)
    }
  }

  const onResetImprovement = useCallback(() => {
    suggestion.current?.abort()
    setImprovement({ kind: 'idle' })
  }, [])

  const onToggleCompare = () => {
    onResetImprovement()
    setCanvasOpen(false)
    if (compareMode) setSelectedIds([])
    setCompareMode(!compareMode)
  }

  useEffect(onResetImprovement, [onResetImprovement, selectedIds])

  const onSuggestImprovement = async () => {
    const history = owner.current
    if (!current(history) || !canSuggest || !comparePair || improvement.kind === 'loading') return
    suggestion.current?.abort()
    const request = new AbortController()
    suggestion.current = request
    const newer = comparePair[1]
    setImprovement({ kind: 'loading' })
    try {
      const data = await api('/ai/suggest-improvement', {
        method: 'POST', signal: request.signal,
        body: JSON.stringify({ workflow: newer.dagJson }),
      }) as {
        mode?: 'ai' | 'fallback'
        suggestions?: ImprovementSuggestion[]
        aiError?: string
        }
      if (!current(history) || request.signal.aborted) return
      if (data.mode === 'ai' && Array.isArray(data.suggestions) && data.suggestions.length > 0) {
        setImprovement({
          kind: 'ai',
          suggestions: data.suggestions,
          activeIdx: 0,
          base: newer,
        })
      } else {
        setImprovement({
          kind: 'fallback',
          aiError: data.aiError ?? (t('versionHistory.aiUnavailableDefault')),
        })
      }
    } catch (error) {
      if (!current(history) || request.signal.aborted) return
      setImprovement({
        kind: 'fallback',
        aiError: error instanceof Error ? error.message : (t('versionHistory.aiRequestFailed')),
      })
    }
  }

  const showSuggestButton =
    compareMode &&
    Boolean(comparePair) &&
    canSuggest &&
    improvement.kind !== 'ai' &&
    improvement.kind !== 'fallback'
  const activeSuggestion = improvement.kind === 'ai' ? improvement.suggestions[improvement.activeIdx] : undefined
  const canCompareOnCanvas = compareMode ? comparePair : workflowDirty && versions.length > 0

  return (
    <div className="we-card">
      <div className="version-history__head">
        <div className="section-kicker">
          <History size={11} aria-hidden="true" style={{ marginRight: 4, verticalAlign: '-1px' }} />
          {t('versionHistory.heading')}
        </div>
        {versions.length >= 2 && (
          <Button
            size="sm"
            aria-pressed={compareMode}
            onClick={onToggleCompare}
            leadingIcon={<GitCompare size={12} />}
          >
            {compareMode ? t('common.cancel') : t('versionHistory.compare')}
          </Button>
        )}
      </div>

      {loadState === 'loading' && <p role="status">{t('common.loading')}</p>}
      {loadState === 'error' && <div role="alert"><p>{t('versionHistory.loadFailed')}</p>
        <Button onClick={refresh}>{t('common.retry')}</Button></div>}
      {loadState === 'ready' && versions.length === 0 && (
        <EmptyState
          icon={<History />}
          kicker={t('versionHistory.emptyKicker')}
          body={t('versionHistory.empty')}
          testId="version-history-empty"
        />
      )}

      {versions.map((version, index) => {
        const isSelected = selectedIds.includes(version.id)
        const isLatest = index === 0
        // Rolling back to the latest version is a no-op; in compare-mode the
        // row's checkbox owns the click. Hide the Rollback button in both
        // cases. With only one version there's nothing to roll back to.
        const showRollback = canRollback && !compareMode && index !== 0
        return (
          <div
            key={version.id}
            className="version-row"
            data-latest={isLatest ? 'true' : undefined}
          >
            <button
              type="button"
              onClick={() => onRowClick(version)}
              className={`version-button${compareMode && isSelected ? ' version-button--selected' : ''}`}
              aria-pressed={compareMode ? isSelected : undefined}
            >
              <span className="version-button__line">
                {compareMode && (
                  <span className={`version-button__check${isSelected ? ' version-button__check--on' : ''}`} aria-hidden="true">
                    {isSelected ? '✓' : ''}
                  </span>
                )}
                <b>v{version.version}</b>
                {isLatest && <span className="we-list-row__pill we-list-row__pill--cobalt">{t('versionHistory.latest')}</span>}
                <span className="version-button__time">{version.createdAt ? new Date(version.createdAt).toLocaleString(getResolvedLocale()) : ''}</span>
              </span>
              <span className="version-button__line version-button__saved-by" data-testid="version-row-saved-by">
                <ActorGlyph actor={actorFromView(version.actor, userId, t)} size="sm" withName />
                <span className="version-button__source" data-source={version.source}>· {t(`versionHistory.source.${version.source}`)}</span>
              </span>
            </button>
            {showRollback && (
              <Button size="icon" variant="ghost"
                className="version-row__rollback"
                onClick={() => setRollbackPair({ current: versions[0], target: version })}
                aria-label={t('versionHistory.rollbackAria', { version: version.version })}
                title={t('versionHistory.rollbackAria', { version: version.version })}
              >
                <RotateCcw size={12} aria-hidden="true" />
              </Button>
            )}
          </div>
        )
      })}
      {hasMoreVersions && (
        <Button
          size="sm"
          onClick={onLoadMoreVersions}
          disabled={loadingMore}
          data-testid="version-history-load-more"
        >
          {t('versionHistory.loadMore')}
        </Button>
      )}

      {loadState === 'ready' && versions.length > 0 && canRollback && canSuggest && (
        <Suspense fallback={null}><AuthoringExperienceRegistry versions={versions} /></Suspense>
      )}

      {canCompareOnCanvas && (
        <Button
          size="sm"
          aria-pressed={canvasOpen}
          onClick={() => setCanvasOpen(!canvasOpen)}
          data-testid="version-compare-open"
        >
          {t(compareMode ? 'versionCompare.open' : 'versionCompare.compareDraft')}
        </Button>
      )}

      {canvasOpen && canCompareOnCanvas && (
        <Suspense fallback={null}>
          <VersionCanvasCompare pair={comparePair} history={versions} onClose={() => setCanvasOpen(false)} />
        </Suspense>
      )}

      {compareMode && comparePair && (
        <WorkflowDiffView
          before={comparePair[0].dagJson}
          after={comparePair[1].dagJson}
          beforeLabel={`v${comparePair[0].version}`}
          afterLabel={`v${comparePair[1].version}`}
        />
      )}

      {compareMode && !comparePair && (
        <p className="helper-text" aria-live="polite">
          {t('versionHistory.pickPair')}
        </p>
      )}

      {showSuggestButton && (
        <div className="we-suggest-actions">
          <Button
            size="sm"
            onClick={onSuggestImprovement}
            disabled={improvement.kind === 'loading'}
          >
            <Sparkles size={12} aria-hidden="true" />{' '}
            {improvement.kind === 'loading' ? t('versionHistory.generating') : t('versionHistory.suggest')}
          </Button>
          <p className="helper-text we-suggest-hint">
            {t('versionHistory.suggestHint', { version: comparePair![1].version })}
          </p>
        </div>
      )}

      {improvement.kind === 'ai' && comparePair && activeSuggestion && (
        <div className="we-suggest-result" aria-label={t('versionHistory.aiSuggestionsAria')}>
          <div className="we-suggest-header">
            <span className="section-kicker">
              <Sparkles size={11} aria-hidden="true" style={{ marginRight: 4, verticalAlign: '-1px' }} />
              {t('versionHistory.aiHeader', { baseLabel: `v${improvement.base.version}` })}
            </span>
            <Button size="icon" variant="ghost"
              onClick={onResetImprovement}
              aria-label={t('versionHistory.dismissAi')}
              title={t('versionHistory.dismissShort')}
            >
              <X size={12} aria-hidden="true" />
            </Button>
          </div>
          {improvement.suggestions.length > 1 && (
            <div className="we-suggest-chips" role="group" aria-label={t('versionHistory.anglesAria')}>
              {improvement.suggestions.map((suggestion, idx) => (
                <Button size="sm"
                  key={`${suggestion.approachLabel}:${idx}`}
                  aria-pressed={idx === improvement.activeIdx}
                  onClick={() => setImprovement({ ...improvement, activeIdx: idx })}
                >
                  {approachLabelText(suggestion.approachLabel)} · {improvementConfidencePercent(suggestion.confidence)}%
                </Button>
              ))}
            </div>
          )}
          <WorkflowDiffView
            before={improvement.base.dagJson}
            after={activeSuggestion.workflow}
            beforeLabel={`v${improvement.base.version}`}
            afterLabel={t('versionHistory.suggested', { approach: approachLabelText(activeSuggestion.approachLabel) })}
            aiPatchRationale={activeSuggestion.rationale}
          />
        </div>
      )}

      {improvement.kind === 'fallback' && (
        <div className="we-suggest-fallback" role="status" aria-live="polite">
          <span className="we-suggest-fallback__title">{t('versionHistory.aiUnavailable')}</span>
          <span className="we-suggest-fallback__detail">{improvement.aiError}</span>
          <Button size="icon" variant="ghost"
            className="we-suggest-fallback__close"
            onClick={onResetImprovement}
            aria-label={t('versionHistory.dismissFallback')}
          >
            <X size={12} aria-hidden="true" />
          </Button>
        </div>
      )}

      {rollbackPair && (
        <RollbackConfirmDialog
          workflowId={currentWorkflowId}
          current={rollbackPair.current}
          target={rollbackPair.target}
          onClose={() => setRollbackPair(null)}
        />
      )}
    </div>
  )
}
