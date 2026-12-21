import { useCallback, useEffect } from 'react'
import { create } from 'zustand'
import { useT } from '../i18n'
import type { Translate } from '../i18n/resources'
import { actorFromView, type Actor } from '../lib/actors'
import type { WorkflowVersionRow } from '../lib/list-contract'
import { PLATFORM_TAG } from '../lib/query-cache'
import { useWorkflowStore } from '../store'
import { useConfirm } from './ConfirmDialog'
import { ActorGlyph } from './ui/ActorGlyph'
import './VersionSavedBy.css'

export const VERSION_TAGS = [PLATFORM_TAG, 'workflows', 'versions', 'rollouts'] as const

type CompareOwner = 'history' | 'ribbon'

/** Which surface draws its comparison over the canvas; opening one closes the other. */
export const useCanvasCompareOwner = create<{ owner: CompareOwner | null }>(() => ({ owner: null }))

export function setCanvasCompareOpen(owner: CompareOwner, open: boolean) {
  useCanvasCompareOwner.setState(state => open
    ? { owner }
    : { owner: state.owner === owner ? null : state.owner })
}

/** Whether this surface owns the canvas comparison; it lets go on unmount. */
export function useCanvasCompare(owner: CompareOwner): [boolean, (open: boolean) => void] {
  const open = useCanvasCompareOwner(state => state.owner === owner)
  const setOpen = useCallback((next: boolean) => setCanvasCompareOpen(owner, next), [owner])
  useEffect(() => () => setCanvasCompareOpen(owner, false), [owner])
  return [open, setOpen]
}

/** Toggles one id in a selection of at most two; a third pick drops the oldest. */
export function togglePick(picked: readonly string[], id: string): string[] {
  return picked.includes(id) ? picked.filter(known => known !== id) : [...picked, id].slice(-2)
}

/** The last saved version opened on the canvas, so the ribbon need not read it again. */
export const useOpenedVersion = create<{ row: WorkflowVersionRow | null }>(() => ({ row: null }))

/** Asks before unsaved canvas edits are replaced. */
export function useConfirmReplaceCanvas() {
  const { t } = useT()
  const confirm = useConfirm()
  return useCallback(async (): Promise<boolean> => {
    if (!useWorkflowStore.getState().workflowDirty) return true
    return confirm({
      title: t('unsavedGuard.title'),
      body: t('unsavedGuard.body'),
      confirmLabel: t('unsavedGuard.discard'),
      tone: 'danger',
    })
  }, [confirm, t])
}

/** Loads a saved version onto the canvas behind the unsaved-work guard. */
export function useOpenVersion() {
  const { t } = useT()
  const confirmReplace = useConfirmReplaceCanvas()
  return useCallback(async (version: WorkflowVersionRow, stillOwns: () => boolean) => {
    const revision = useWorkflowStore.getState().workflowRevision
    if (!stillOwns()) return
    // A clean canvas opens in the same tick, with no dialog to wait for.
    if (useWorkflowStore.getState().workflowDirty && !await confirmReplace()) return
    const { currentWorkflowId, hydrateWorkflow, addToast, workflowRevision } = useWorkflowStore.getState()
    if (!stillOwns() || workflowRevision !== revision) return
    useOpenedVersion.setState({ row: version })
    hydrateWorkflow({ ...version.dagJson, id: currentWorkflowId }, { version: { id: version.id, version: version.version } })
    addToast(t('versionHistory.loaded', { version: version.version }), 'success')
  }, [confirmReplace, t])
}

export function versionActor(row: WorkflowVersionRow, t: Translate): Actor {
  return actorFromView(row.actor, useWorkflowStore.getState().userId, t)
}

/** The signed-in viewer, named the way their saves are. */
export function viewerActor(t: Translate): Actor {
  const { userId, identityContext } = useWorkflowStore.getState()
  return actorFromView({ kind: 'person', id: userId, name: identityContext?.profile.email ?? identityContext?.identity.email ?? null }, userId, t)
}

/** Who saved a version and how: glyph, name, then the save source or another note. */
export function VersionSavedBy({ actor, note, source, testId }: {
  actor: Actor
  note: string
  source?: WorkflowVersionRow['source']
  testId?: string
}) {
  return (
    <span className="version-saved-by" data-testid={testId}>
      <ActorGlyph actor={actor} size="sm" withName short />
      {' '}
      <span className="version-saved-by__note" data-source={source}>· {note}</span>
    </span>
  )
}
