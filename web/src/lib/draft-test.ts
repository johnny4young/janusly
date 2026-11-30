import { api } from '../api'
import { tApiError } from '../i18n'
import { t } from '../i18n/runtime'
import { useWorkflowStore } from '../store'
import type { RunSummary } from '../types'
import { asRecord } from './guards'
import { testDataFor } from './test-data'

// The server refuses stand-ins where a person decides or a router picks a branch.
export const NO_STAND_IN = new Set(['approval', 'human_form', 'router', 'router_llm'])

/** Whether the run on screen ran this same workflow, and its input, so a test can reuse it. */
export function sameWorkflowRun(runId: string | null, runDetail: RunSummary | null | undefined, workflowId: string): { same: boolean; input: unknown } {
  const runInput = asRecord(runDetail?.inputJson)
  const runWorkflowId = asRecord(runInput?.workflow)?.id ?? runDetail?.workflowId
  const same = Boolean(runId && runDetail?.id === runId && runWorkflowId === workflowId)
  return { same, input: same ? runInput?.input : undefined }
}

/** Run the unsaved canvas, or one step of it, in validation mode: writes are skipped and pinned or mocked data stands in. */
export async function startDraftTest(stepNodeId?: string): Promise<string | null> {
  const store = useWorkflowStore.getState()
  const workflowId = store.currentWorkflowId
  const workflow = store.getWorkflowJson()
  const accepts = new Set(workflow.nodes.filter(item => !NO_STAND_IN.has(item.type)).map(item => item.id))
  const standIns = Object.fromEntries(Object.entries(testDataFor(workflowId))
    .filter(([id]) => accepts.has(id))
    .map(([id, datum]) => [id, datum.kind === 'pinned' ? { sourceRunId: datum.sourceRunId } : { mock: datum.output }]))
  const { input } = sameWorkflowRun(store.runId, store.runDetail, workflowId)
  try {
    const { runId } = await api('/runs/draft-test', {
      method: 'POST',
      body: JSON.stringify({ workflow, pins: standIns, ...(stepNodeId ? { stepNodeId } : {}), ...(input !== undefined ? { input } : {}) }),
    }) as { runId: string }
    store.setRunId(runId)
    store.setRunDetail({ id: runId, workflowId, status: 'running', replayMode: 'validation', inputJson: { workflow, draftTest: { pins: standIns } } })
    store.bumpPlatformVersion()
    store.addToast(t('testData.started', { run: runId.slice(0, 8) }), 'success')
    return runId
  } catch (error) {
    store.addToast(tApiError(error), 'error')
    return null
  }
}
