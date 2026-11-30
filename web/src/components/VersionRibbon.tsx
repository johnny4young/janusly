import { lazy, Suspense, useCallback, useEffect, useRef, useState } from 'react'
import { useT } from '../i18n'
import { actorFromView, actorName, JANUSLY_AI, type Actor } from '../lib/actors'
import { currentSavedWorkflowAuthority, ownCanvas, ownsScope } from '../lib/canvas-authority'
import { readWorkflowVersionPage, type WorkflowVersionRow } from '../lib/list-contract'
import { useResourceRefresh } from '../lib/query-cache'
import { useWorkflowStore } from '../store'
import { useProposalPreview } from './proposal-preview'
import { Button } from './ui/Button'
import './VersionRibbon.css'
import { togglePick, useCanvasCompare, useOpenedVersion, useOpenVersion, VERSION_TAGS, VersionSavedBy, versionActor } from './version-canvas'

// The canvas chunk loads the comparison itself rather than reaching into the authoring chunk's loader.
const VersionCanvasCompare = lazy(() => import('./VersionCanvasCompare'))

const RIBBON_SIZE = 3
const DRAFT = 'draft'

type Chip = { row: WorkflowVersionRow; gapBefore: boolean }

/** The latest saved versions, plus the one on the canvas when it is older, oldest first. */
export function ribbonChips(latest: readonly WorkflowVersionRow[], onCanvas: WorkflowVersionRow | null): Chip[] {
  const rows = onCanvas && !latest.some(row => row.id === onCanvas.id) ? [...latest, onCanvas] : [...latest]
  rows.sort((left, right) => left.version - right.version)
  return rows.map((row, index) => ({ row, gapBefore: index > 0 && row.version - rows[index - 1].version > 1 }))
}

/** Saved versions along the bottom of the canvas: who saved each, how, and which one the canvas holds. */
export function VersionRibbon({ active }: { active: boolean }) {
  const scope = useWorkflowStore(currentSavedWorkflowAuthority)
  const saved = useWorkflowStore(state => state.currentWorkflowSaved)
  return saved ? <ScopedVersionRibbon key={scope} scope={scope} active={active} /> : null
}

function ScopedVersionRibbon({ scope, active }: { scope: string; active: boolean }) {
  const { t } = useT()
  const [refreshNonce, refresh] = useResourceRefresh(VERSION_TAGS)
  const [latest, setLatest] = useState<WorkflowVersionRow[]>([])
  const [fetchedOlder, setFetchedOlder] = useState<WorkflowVersionRow | null>(null)
  const [comparing, setComparing] = useState(false)
  const [picked, setPicked] = useState<string[]>([])
  const owner = useRef<AbortController | null>(null)
  const onCanvas = useWorkflowStore(state => state.currentWorkflowVersion)
  const dirty = useWorkflowStore(state => state.workflowDirty)
  const saveSource = useWorkflowStore(state => state.currentWorkflowSaveSource)
  const proposal = useProposalPreview(state => state.proposal)
  const opened = useOpenedVersion(state => state.row)
  const [compareOpen, setCompareOpen] = useCanvasCompare('ribbon')
  const openVersion = useOpenVersion()
  const current = useCallback((request: AbortController | null): request is AbortController =>
    ownsScope(request, currentSavedWorkflowAuthority, scope), [scope])

  // A hidden canvas skips refreshes and reads once when it shows again.
  useEffect(() => {
    if (!active) return
    const request = ownCanvas(refresh, currentSavedWorkflowAuthority)
    owner.current = request
    readWorkflowVersionPage(useWorkflowStore.getState().currentWorkflowId, { limit: RIBBON_SIZE }, request.signal)
      .then(rows => { if (current(request)) setLatest(rows) })
      // Version History reports the failure; the ribbon only hides.
      .catch(() => { if (current(request)) setLatest([]) })
    return () => request.abort()
  }, [active, current, refresh, refreshNonce])

  // Only a version older than the latest ones needs its own read; a newer one arrives with the refresh.
  const older = onCanvas && latest.length > 0 && onCanvas.version < latest[latest.length - 1].version ? onCanvas : null
  const knownOlder = older && opened?.id === older.id ? opened : null
  const fetchedId = fetchedOlder?.id
  // Reruns after each latest read, since a refresh aborts the read it shares.
  useEffect(() => {
    const request = owner.current
    if (!older || knownOlder || older.id === fetchedId || !current(request)) return
    readWorkflowVersionPage(useWorkflowStore.getState().currentWorkflowId, { version: older.version, limit: 1 }, request.signal)
      .then(([row]) => { if (current(request) && row?.id === older.id) setFetchedOlder(row) })
      .catch(() => undefined)
  }, [current, fetchedId, knownOlder, latest, older])

  const chips = ribbonChips(latest, knownOlder ?? (older && fetchedId === older.id ? fetchedOlder : null))
  const livePicked = dirty ? picked : picked.filter(id => id !== DRAFT)
  const pairRows = chips.map(chip => chip.row).filter(row => livePicked.includes(row.id))
  const hasDraft = livePicked.includes(DRAFT)
  const comparison = livePicked.length === 2 && pairRows.length === (hasDraft ? 1 : 2)
    ? { pair: hasDraft ? null : [pairRows[0], pairRows[1]] as const, history: pairRows }
    : null

  // The opened row belongs to this organization, viewer and workflow.
  useEffect(() => () => useOpenedVersion.setState({ row: null }), [])

  const stopComparing = useCallback(() => {
    setCompareOpen(false)
    setComparing(false)
    setPicked([])
  }, [setCompareOpen])
  // Version History took the comparison over, or a save or refresh dropped a pick.
  const comparable = comparison !== null
  useEffect(() => {
    if (picked.length === 2 && (!compareOpen || !comparable)) stopComparing()
  }, [comparable, compareOpen, picked.length, stopComparing])

  if (chips.length === 0) return null

  const draftPicking = comparing && dirty
  const pick = (id: string) => {
    const next = togglePick(livePicked, id)
    setPicked(next)
    setCompareOpen(next.length === 2)
  }
  const onChip = (row: WorkflowVersionRow) => {
    if (comparing) pick(row.id)
    else void openVersion(row, () => current(owner.current))
  }

  // A drawn proposal speaks for a clean canvas; your own edits stay yours.
  const draftActor = saveSource === 'ai_apply' || (proposal && !dirty) ? JANUSLY_AI : viewerActor(t)
  const DraftTag = draftPicking ? 'button' : 'span'

  return (
    <nav className="version-ribbon" aria-label={t('canvas.versions.aria')} data-testid="version-ribbon">
      <span className="version-ribbon__label">{t('canvas.versions.label')}</span>
      <ol className="version-ribbon__list">
        {chips.map(({ row, gapBefore }) => {
          const actor = versionActor(row, t)
          const source = t(`versionHistory.source.${row.source}`)
          return (
            <li key={row.id} data-gap-before={gapBefore || undefined}>
              <button
                type="button"
                className="version-ribbon__chip"
                data-testid="version-ribbon-chip"
                data-version={row.version}
                aria-current={row.id === onCanvas?.id ? 'true' : undefined}
                aria-pressed={comparing ? livePicked.includes(row.id) : undefined}
                aria-label={t('canvas.versions.chipAria', { version: row.version, actor: actorName(actor, t), source })}
                onClick={() => onChip(row)}
              >
                <b>v{row.version}</b>
                <VersionSavedBy actor={actor} note={source} source={row.source} />
              </button>
            </li>
          )
        })}
        {(dirty || proposal !== null) && (
          <li>
            <DraftTag
              {...(draftPicking && { type: 'button' as const, 'aria-pressed': hasDraft, onClick: () => pick(DRAFT) })}
              className="version-ribbon__chip"
              data-draft="true"
              data-testid="version-ribbon-draft"
            >
              <b>{t('canvas.versions.draft')}</b>
              <VersionSavedBy actor={draftActor} note={t('canvas.versions.notSaved')} />
            </DraftTag>
          </li>
        )}
      </ol>
      {chips.length + (dirty ? 1 : 0) >= 2 && (
        <Button
          size="sm"
          className="version-ribbon__compare"
          data-testid="version-ribbon-compare"
          aria-pressed={comparing}
          onClick={() => comparing ? stopComparing() : setComparing(true)}
        >
          {t(comparing ? 'common.cancel' : 'canvas.versions.compare')}
        </Button>
      )}
      {compareOpen && comparison && (
        <Suspense fallback={null}>
          <VersionCanvasCompare key={livePicked.join()} pair={comparison.pair} history={comparison.history} onClose={stopComparing} />
        </Suspense>
      )}
    </nav>
  )
}

function viewerActor(t: Parameters<typeof actorName>[1]): Actor {
  const { userId, identityContext } = useWorkflowStore.getState()
  return actorFromView({ kind: 'person', id: userId, name: identityContext?.profile.email ?? identityContext?.identity.email ?? null }, userId, t)
}
