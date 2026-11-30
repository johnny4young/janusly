import { useCallback } from 'react'
import { create } from 'zustand'
import { useT } from '../i18n'
import type { WorkflowVersionRow } from '../lib/list-contract'
import { useWorkflowStore } from '../store'
import { useConfirm } from './ConfirmDialog'

type CompareOwner = 'history' | 'ribbon'

/** Which surface draws its comparison over the canvas; opening one closes the other. */
export const useCanvasCompareOwner = create<{ owner: CompareOwner | null }>(() => ({ owner: null }))

export function setCanvasCompareOpen(owner: CompareOwner, open: boolean) {
  useCanvasCompareOwner.setState(state => open
    ? { owner }
    : { owner: state.owner === owner ? null : state.owner })
}

/** Loads a saved version onto the canvas behind the unsaved-work guard. */
export function useOpenVersion() {
  const { t } = useT()
  const confirm = useConfirm()
  return useCallback(async (version: WorkflowVersionRow, stillOwns: () => boolean) => {
    const revision = useWorkflowStore.getState().workflowRevision
    if (!stillOwns()) return
    if (useWorkflowStore.getState().workflowDirty) {
      const proceed = await confirm({
        title: t('unsavedGuard.title'),
        body: t('unsavedGuard.body'),
        confirmLabel: t('unsavedGuard.discard'),
        tone: 'danger',
      })
      if (!proceed) return
    }
    const { currentWorkflowId, hydrateWorkflow, addToast, workflowRevision } = useWorkflowStore.getState()
    if (!stillOwns() || workflowRevision !== revision) return
    hydrateWorkflow({ ...version.dagJson, id: currentWorkflowId }, { version: { id: version.id, version: version.version } })
    addToast(t('versionHistory.loaded', { version: version.version }), 'success')
  }, [confirm, t])
}
