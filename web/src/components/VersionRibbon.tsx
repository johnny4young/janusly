import { lazy, Suspense, useCallback, useEffect, useRef, useState } from 'react'
import { useT } from '../i18n'
import type { Translate } from '../i18n/resources'
import { actorFromView, actorName, JANUSLY_AI, type Actor } from '../lib/actors'
import { currentSavedHistoryAuthority, ownCanvas } from '../lib/canvas-authority'
import { readWorkflowVersionPage, type WorkflowVersionRow } from '../lib/list-contract'
import { PLATFORM_TAG, useResourceRefresh } from '../lib/query-cache'
import { useWorkflowStore } from '../store'
import { useProposalPreview } from './proposal-preview'
import { ActorGlyph } from './ui/ActorGlyph'
import { Button } from './ui/Button'
import './VersionRibbon.css'
import { setCanvasCompareOpen, useCanvasCompareOwner, useOpenVersion } from './version-canvas'

const VersionCanvasCompare = lazy(() => import('./VersionCanvasCompare'))

const RIBBON_TAGS = [PLATFORM_TAG, 'workflows', 'versions', 'rollouts'] as const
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
export function VersionRibbon() {
  const scope = useWorkflowStore(currentSavedHistoryAuthority)
  const saved = useWorkflowStore(state => state.currentWorkflowSaved)
  return saved ? <ScopedVersionRibbon key={scope} scope={scope} /> : null
}

function ScopedVersionRibbon({ scope }: { scope: string }) {
  const { t } = useT()
  const [refreshNonce, refresh] = useResourceRefresh(RIBBON_TAGS)
  const [latest, setLatest] = useState<WorkflowVersionRow[]>([])
  const [olderOnCanvas, setOlderOnCanvas] = useState<WorkflowVersionRow | null>(null)
  const [comparing, setComparing] = useState(false)
  const [picked, setPicked] = useState<string[]>([])
  const owner = useRef<AbortController | null>(null)
  const ribbon = useRef<HTMLElement | null>(null)
  const onCanvas = useWorkflowStore(state => state.currentWorkflowVersion)
  const dirty = useWorkflowStore(state => state.workflowDirty)
  const saveSource = useWorkflowStore(state => state.currentWorkflowSaveSource)
  const proposal = useProposalPreview(state => state.proposal)
  const compareOpen = useCanvasCompareOwner(state => state.owner === 'ribbon')
  const openVersion = useOpenVersion()
  const current = useCallback((request: AbortController | null): request is AbortController =>
    request !== null && !request.signal.aborted && currentSavedHistoryAuthority() === scope, [scope])

  useEffect(() => {
    const request = ownCanvas(refresh, currentSavedHistoryAuthority)
    owner.current = request
    const { currentWorkflowId } = useWorkflowStore.getState()
    readWorkflowVersionPage(currentWorkflowId, { limit: RIBBON_SIZE }, request.signal)
      .then(rows => { if (current(request)) setLatest(rows) })
      // Version History reports the failure; the ribbon only hides.
      .catch(() => { if (current(request)) setLatest([]) })
    return () => request.abort()
  }, [current, refresh, refreshNonce])

  const missing = onCanvas && latest.length > 0 && !latest.some(row => row.id === onCanvas.id) ? onCanvas : null
  const missingId = missing?.id
  const missingVersion = missing?.version
  useEffect(() => {
    setOlderOnCanvas(null)
    const request = owner.current
    if (missingId === undefined || missingVersion === undefined || !current(request)) return
    const { currentWorkflowId } = useWorkflowStore.getState()
    readWorkflowVersionPage(currentWorkflowId, { version: missingVersion, limit: 1 }, request.signal)
      .then(([row]) => { if (current(request) && row?.id === missingId) setOlderOnCanvas(row) })
      .catch(() => undefined)
  }, [current, missingId, missingVersion])

  useEffect(() => () => setCanvasCompareOpen('ribbon', false), [])

  // The canvas controls sit above the ribbon however many rows it wraps to.
  const shown = latest.length > 0
  useEffect(() => {
    const node = ribbon.current
    const frame = node?.parentElement
    if (!node || !frame || typeof ResizeObserver === 'undefined') return
    const observer = new ResizeObserver(() => frame.style.setProperty('--version-ribbon-clearance', `${node.offsetHeight + 24}px`))
    observer.observe(node)
    return () => {
      observer.disconnect()
      frame.style.removeProperty('--version-ribbon-clearance')
    }
  }, [shown])

  const chips = ribbonChips(latest, olderOnCanvas)
  const showDraft = dirty || proposal !== null
  const draftPickable = dirty
  const pickable = chips.length + (draftPickable ? 1 : 0)
  const versionOf = (id: string) => chips.find(chip => chip.row.id === id)?.row

  const stopComparing = useCallback(() => {
    setCanvasCompareOpen('ribbon', false)
    setComparing(false)
    setPicked([])
  }, [])
  // A saved draft can no longer be one side of the comparison.
  useEffect(() => {
    if (!draftPickable) setPicked(ids => ids.filter(id => id !== DRAFT))
  }, [draftPickable])

  if (chips.length === 0) return null

  const pick = (id: string) => {
    const next = picked.includes(id) ? picked.filter(known => known !== id) : [...picked, id].slice(-2)
    setPicked(next)
    setCanvasCompareOpen('ribbon', next.length === 2)
  }
  const onChip = (row: WorkflowVersionRow) => {
    if (comparing) pick(row.id)
    else void openVersion(row, () => current(owner.current))
  }

  const draftActor: Actor = proposal || saveSource === 'ai_apply'
    ? JANUSLY_AI
    : selfActor(t)
  const pairRows = picked.map(versionOf).filter((row): row is WorkflowVersionRow => row !== undefined)
    .sort((left, right) => left.version - right.version)
  const comparison = picked.length !== 2 ? null
    : pairRows.length === 2
      ? { pair: [pairRows[0], pairRows[1]] as const, history: pairRows }
      : pairRows.length === 1 && picked.includes(DRAFT) ? { pair: null, history: pairRows } : null

  return (
    <nav ref={ribbon} className="version-ribbon" aria-label={t('canvas.versions.aria')} data-testid="version-ribbon" data-comparing={comparing || undefined}>
      <span className="version-ribbon__label">{t('canvas.versions.label')}</span>
      <ol className="version-ribbon__list">
        {chips.map(({ row, gapBefore }) => {
          const actor = actorFromView(row.actor, useWorkflowStore.getState().userId, t)
          const source = t(`versionHistory.source.${row.source}`)
          const isCurrent = row.id === onCanvas?.id
          return (
            <li key={row.id} data-gap-before={gapBefore || undefined}>
              <button
                type="button"
                className="version-ribbon__chip"
                data-testid="version-ribbon-chip"
                data-version={row.version}
                data-current={isCurrent || undefined}
                aria-current={isCurrent ? 'true' : undefined}
                aria-pressed={comparing ? picked.includes(row.id) : undefined}
                aria-label={t('canvas.versions.chipAria', { version: row.version, actor: actorName(actor, t), source })}
                onClick={() => onChip(row)}
              >
                <b>v{row.version}</b>
                <ActorGlyph actor={actor} size="sm" withName />
                <span className="version-ribbon__source">· {source}</span>
              </button>
            </li>
          )
        })}
        {showDraft && (
          <li>
            <DraftChip
              actor={draftActor}
              pressed={comparing && draftPickable ? picked.includes(DRAFT) : undefined}
              onPick={comparing && draftPickable ? () => pick(DRAFT) : undefined}
            />
          </li>
        )}
      </ol>
      {comparing && picked.length < 2 && (
        <span className="version-ribbon__hint" role="status">{t('versionHistory.pickPair')}</span>
      )}
      {pickable >= 2 && (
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
          <VersionCanvasCompare pair={comparison.pair} history={comparison.history} onClose={stopComparing} />
        </Suspense>
      )}
    </nav>
  )
}

function DraftChip({ actor, pressed, onPick }: { actor: Actor; pressed: boolean | undefined; onPick: (() => void) | undefined }) {
  const { t } = useT()
  const body = (
    <>
      <b>{t('canvas.versions.draft')}</b>
      <ActorGlyph actor={actor} size="sm" withName />
      <span className="version-ribbon__source">· {t('canvas.versions.notSaved')}</span>
    </>
  )
  if (!onPick) {
    return <span className="version-ribbon__chip" data-draft="true" data-testid="version-ribbon-draft">{body}</span>
  }
  return (
    <button type="button" className="version-ribbon__chip" data-draft="true" data-testid="version-ribbon-draft" aria-pressed={pressed} onClick={onPick}>
      {body}
    </button>
  )
}

function selfActor(t: Translate): Actor {
  const { userId, identityContext } = useWorkflowStore.getState()
  const email = identityContext?.profile.email ?? identityContext?.identity.email ?? null
  return actorFromView({ kind: 'person', id: userId, name: email }, userId, t)
}
