import { resolveDeadLetterEntry } from '../lib/dead-letter-contract'
import { useCallback } from 'react'
import { api, contractApi } from '../api'
import { useConfirm } from '../components/ConfirmDialog'
import { formatStatusLabel } from '../constants'
import { tApiError } from '../i18n/server-events'
import {
  parseLoopReplayConfirmationError,
  remainingLoopItems,
  type LoopReplayConfirmFlags,
} from '../lib/loop-replay'
import { isRunRequestCurrent } from '../run-transition'
import { useWorkflowStore } from '../store'
import type { ActiveTab } from '../types'
import type { ToolApprovalDecision } from '../run-observability'
import { isTerminalRunStatus } from '@/lib/status'
import { parseRunStatusSnapshot } from '../lib/run-status-contract'
import type { AppCommandsOptions } from './app-command-types'
import { isGetRunResponse } from '../lib/api-guards/operations/GetRun'
import { readRoute, writeRoute } from '../lib/route'

type WorkflowCommands = {
  validateWorkflow: () => Promise<boolean>
}

export function useRunCommands(
  options: AppCommandsOptions,
  workflowCommands: WorkflowCommands,
) {
  const {
    store,
    permissions,
    projectedRuns,
    refreshPlatform,
    projectRunSummary,
    loadStatus,
    runTransitionGuard,
    runPlatformMutation,
    setRunInputOpen,
    setRunInputServerErrors,
    setRunInputSubmitting,
    setActivityRecoveryId,
    t,
  } = options
  const {
    addEvents,
    addToast,
    bumpPlatformVersion,
    currentWorkflowInputs,
    eventsCursor,
    eventsHasMore,
    runId,
    setActiveTab,
    setEvents,
    setEventsPagination,
    setRunDetail,
    setRunId,
    setRunNodes,
  } = store
  const canWriteWorkflows = permissions.includes('workflows.write')
  const canStartRuns = permissions.includes('runs.start')
  const canReadRuns = permissions.includes('runs.read')
  const { validateWorkflow } = workflowCommands
  const confirm = useConfirm()

  const runLoopConfirmableReplay = useCallback(async <T,>(params: {
    request: (flags: LoopReplayConfirmFlags) => Promise<T>
    failureMessage: string
    successToast: { message: string; tone?: 'success' | 'error' | 'info' }
    onSuccess: (value: T) => void | Promise<void>
  }) => {
    try {
      const value = await params.request({})
      await params.onSuccess(value)
      addToast(params.successToast.message, params.successToast.tone)
      return true
    } catch (error) {
      const confirmation = parseLoopReplayConfirmationError(error)
      if (!confirmation) {
        addToast(tApiError(error) || params.failureMessage, 'error')
        return false
      }
      const { reason, loopProgress } = confirmation
      const remaining = remainingLoopItems(loopProgress)
      const bodyKey = reason === 'both'
        ? 'loopReplayConfirm.bodyBoth'
        : reason === 'unknown_items'
          ? 'loopReplayConfirm.bodyUnknown'
          : 'loopReplayConfirm.bodyInputs'
      const confirmed = await confirm({
        title: t('loopReplayConfirm.title'),
        body: t(bodyKey, {
          succeeded: loopProgress.succeededCount,
          total: loopProgress.totalCount,
          unknown: loopProgress.unknownCount,
          remaining,
        }),
        confirmLabel: t('loopReplayConfirm.confirm'),
        tone: 'danger',
      })
      if (!confirmed) return false
      const flags: LoopReplayConfirmFlags = {
        confirmChangedInputs: reason === 'inputs_changed' || reason === 'both',
        confirmUnknownItems: reason === 'unknown_items' || reason === 'both',
      }
      const retryResult = await runPlatformMutation({
        request: () => params.request(flags),
        failureMessage: params.failureMessage,
        successToast: params.successToast,
        onSuccess: params.onSuccess,
      })
      return retryResult.ok
    }
  }, [addToast, confirm, runPlatformMutation, t])

  const startRunWith = useCallback(async (
    input: unknown | undefined,
  ): Promise<{ runId?: string; errors?: string[]; discarded?: true }> => {
    const requestId = runTransitionGuard.begin()
    const current = useWorkflowStore.getState()
    const workflow = current.getWorkflowJson()
    // Only an unchanged canvas may claim an immutable version. The server
    // independently verifies the tenant, parent workflow and canonical DAG;
    // omitting the claim keeps templates and edited drafts explicitly ad hoc.
    const workflowVersionId = !current.workflowDirty
      && current.currentWorkflowVersion
      && current.currentWorkflowId === workflow.id
      ? current.currentWorkflowVersion.id
      : undefined
    const body = {
      workflow,
      ...(workflowVersionId ? { workflowVersionId } : {}),
      ...(input !== undefined ? { input } : {}),
    }
    let result: { runId?: string; errors?: string[] }
    try {
      result = await api('/start', {
        method: 'POST',
        body: JSON.stringify(body),
      }) as { runId?: string; errors?: string[] }
    } catch (error) {
      if (!runTransitionGuard.isCurrent(requestId)) return { discarded: true }
      throw error
    }
    const isCurrentRequest = runTransitionGuard.isCurrent(requestId)
    if (result.errors) return isCurrentRequest ? result : { discarded: true }
    if (!result.runId) {
      if (!isCurrentRequest) return { discarded: true }
      throw new Error(t('toasts.apiNoRunId'))
    }
    if (!isCurrentRequest) {
      bumpPlatformVersion()
      return { discarded: true }
    }
    setRunId(result.runId)
    setRunDetail({
      id: result.runId,
      status: 'running',
      inputJson: { workflow, ...(input !== undefined ? { input } : {}) },
    })
    setActiveTab('runs')
    addToast(t('toasts.runStarted', { runIdShort: result.runId.slice(0, 8) }), 'success')
    bumpPlatformVersion()
    await refreshPlatform()
    return result
  }, [
    addToast,
    bumpPlatformVersion,
    refreshPlatform,
    runTransitionGuard,
    setActiveTab,
    setRunDetail,
    setRunId,
    t,
  ])

  const startWorkflow = useCallback(async () => {
    if (!canStartRuns) return
    if (canWriteWorkflows && !await validateWorkflow()) return
    if (currentWorkflowInputs) {
      setRunInputServerErrors([])
      setRunInputOpen(true)
      return
    }
    try {
      await startRunWith(undefined)
    } catch (error) {
      addToast(error instanceof Error ? error.message : t('toasts.runFailedToStart'), 'error')
    }
  }, [
    addToast,
    canStartRuns,
    canWriteWorkflows,
    currentWorkflowInputs,
    setRunInputOpen,
    setRunInputServerErrors,
    startRunWith,
    t,
    validateWorkflow,
  ])

  const submitRunInput = useCallback(async (input: unknown) => {
    setRunInputSubmitting(true)
    setRunInputServerErrors([])
    try {
      const result = await startRunWith(input)
      if (result.discarded) return
      if (result.errors && result.errors.length > 0) {
        setRunInputServerErrors(result.errors)
        return
      }
      setRunInputOpen(false)
    } catch (error) {
      addToast(error instanceof Error ? error.message : t('toasts.runFailedToStart'), 'error')
    } finally {
      setRunInputSubmitting(false)
    }
  }, [
    addToast,
    setRunInputOpen,
    setRunInputServerErrors,
    setRunInputSubmitting,
    startRunWith,
    t,
  ])

  const openRun = useCallback(async (id: string, targetTab?: ActiveTab) => {
    if (!canReadRuns) return
    const requestId = runTransitionGuard.begin()
    setActivityRecoveryId(null)
    const tab = targetTab ?? 'runs'
    // A run opened on Activity is its own page; Back returns to where it was opened from.
    if (tab === 'runs' && readRoute()?.runId !== id) writeRoute({ tab, runId: id })
    setActiveTab(tab)
    const basis = useWorkflowStore.getState().runNodes
    try {
      const payload = await contractApi('GET /run', `/run?runId=${encodeURIComponent(id)}`, undefined, { guard: isGetRunResponse })
      if (!runTransitionGuard.isCurrent(requestId)) return
      // Back or Forward while it loaded moved the page elsewhere; the run that answers late stays closed.
      const route = readRoute()
      if (tab === 'runs' && route?.tab === 'runs' && route.runId !== id) return
      const data = parseRunStatusSnapshot(payload, id)
      if (!data) throw new Error(t('api.error.malformedResponse'))
      setRunId(id)
      setRunDetail(data.run)
      projectRunSummary(id, data.run)
      setRunNodes(data.nodes, basis)
      setEvents(data.events)
      setEventsPagination(data.eventsCursor, data.eventsHasMore)
    } catch (error) {
      if (!runTransitionGuard.isCurrent(requestId)) return
      // The URL names the run on screen, not the one that failed to open.
      if (tab === 'runs' && readRoute()?.runId === id) {
        const shown = useWorkflowStore.getState().runId
        writeRoute(shown ? { tab, runId: shown } : { tab }, 'replace')
      }
      addToast(error instanceof Error ? error.message : t('toasts.runOpenFailed'), 'error')
    }
  }, [
    addToast,
    canReadRuns,
    projectRunSummary,
    runTransitionGuard,
    setActiveTab,
    setActivityRecoveryId,
    setEvents,
    setEventsPagination,
    setRunDetail,
    setRunId,
    setRunNodes,
    t,
  ])

  const clearActiveRun = useCallback(() => {
    runTransitionGuard.begin()
    setRunId(null)
    setRunDetail(null)
    setRunNodes([])
    setEvents([])
    setEventsPagination(null, false)
  }, [
    runTransitionGuard,
    setEvents,
    setEventsPagination,
    setRunDetail,
    setRunId,
    setRunNodes,
  ])

  const loadOlderEvents = useCallback(async () => {
    if (!runId || !eventsCursor || !eventsHasMore) return
    const context = {
      runId,
      generation: useWorkflowStore.getState().runTransitionGeneration,
    }
    try {
      const payload = await contractApi('GET /run', `/run?runId=${encodeURIComponent(runId)}&eventsCursor=${encodeURIComponent(eventsCursor)}`, undefined, { guard: isGetRunResponse })
      if (!isRunRequestCurrent(context, useWorkflowStore.getState())) return
      const data = parseRunStatusSnapshot(payload, runId)
      if (!data) throw new Error(t('api.error.malformedResponse'))
      addEvents(data.events)
      setEventsPagination(data.eventsCursor, data.eventsHasMore)
    } catch (error) {
      if (!isRunRequestCurrent(context, useWorkflowStore.getState())) return
      addToast(error instanceof Error ? error.message : t('toasts.olderEventsFailed'), 'error')
    }
  }, [
    addEvents,
    addToast,
    eventsCursor,
    eventsHasMore,
    runId,
    setEventsPagination,
    t,
  ])

  // A tool approval is decided against the exact call it shows; other waits resume.
  const approveNode = useCallback(async (nodeId: string, toolDecision?: ToolApprovalDecision) => {
    if (!runId) return
    await runPlatformMutation({
      request: () => toolDecision
        ? api('/runs/tool-approvals/decide', { method: 'POST', body: JSON.stringify(toolDecision) })
        : api('/resume', { method: 'POST', body: JSON.stringify({ runId, nodeId }) }),
      failureMessage: t(toolDecision ? 'toasts.toolApprovalFailed' : 'toasts.resumeFailed'),
      successToast: {
        message: t(toolDecision?.decision === 'deny' ? 'toasts.toolApprovalDenied' : 'toasts.stepApproved', { nodeId }),
        tone: 'success',
      },
      onSuccess: async () => {
        await loadStatus(runId)
      },
    })
  }, [loadStatus, runId, runPlatformMutation, t])

  const submitHumanForm = useCallback(async (
    nodeId: string,
    input: unknown,
    resumeToken: string,
  ) => {
    if (!runId) return [t('toasts.formNoActiveRun')]
    try {
      const result = await api('/resume', {
        method: 'POST',
        body: JSON.stringify({ runId, nodeId, input, resumeToken }),
      }) as { errors?: string[] }
      if (result.errors && result.errors.length > 0) return result.errors
      await loadStatus(runId)
      bumpPlatformVersion()
      await refreshPlatform()
      addToast(t('toasts.formSubmitted', { nodeId }), 'success')
      return undefined
    } catch (error) {
      const message = error instanceof Error ? error.message : t('toasts.formSubmitFailed')
      addToast(message, 'error')
      return [message]
    }
  }, [addToast, bumpPlatformVersion, loadStatus, refreshPlatform, runId, t])

  const replayNode = useCallback(async (nodeId: string) => {
    if (!runId) return
    await runLoopConfirmableReplay({
      request: (flags) => api('/dlq/replay', {
        method: 'POST',
        body: JSON.stringify({ runId, nodeId, ...flags }),
      }),
      failureMessage: t('toasts.replayFailed'),
      successToast: { message: t('toasts.stepRetried', { nodeId }), tone: 'success' },
      onSuccess: async () => {
        await loadStatus(runId)
        bumpPlatformVersion()
        await refreshPlatform()
      },
    })
  }, [bumpPlatformVersion, loadStatus, refreshPlatform, runId, runLoopConfirmableReplay, t])

  const redriveNode = useCallback(async (nodeId: string) => {
    if (!runId) return
    await runLoopConfirmableReplay({
      request: (flags) => api('/runs/redrive', {
        method: 'POST',
        body: JSON.stringify({ runId, nodeId, ...flags }),
      }),
      failureMessage: t('toasts.redriveFailed'),
      successToast: { message: t('toasts.redriveStarted', { nodeId }), tone: 'success' },
      onSuccess: async (result) => {
        bumpPlatformVersion()
        await refreshPlatform()
        const continuation = (result as { runId?: string } | undefined)?.runId
        if (continuation) await openRun(continuation, 'runs')
      },
    })
  }, [bumpPlatformVersion, openRun, refreshPlatform, runId, runLoopConfirmableReplay, t])

  const cancelActiveRun = useCallback(async () => {
    if (!runId) return
    const activeRun = projectedRuns.find(run => run.id === runId)
    if (activeRun && isTerminalRunStatus(activeRun.status)) {
      addToast(
        t('toasts.runAlreadyTerminal', { status: formatStatusLabel(activeRun.status) }),
        'info',
      )
      return
    }
    await runPlatformMutation({
      request: () => api('/run/cancel', {
        method: 'POST',
        // The optional reason is operator prose, not provenance. The audit
        // boundary already records who initiated the cancellation.
        body: JSON.stringify({ runId }),
      }),
      failureMessage: t('toasts.runCancelFailed'),
      successToast: { message: t('toasts.runCancelled'), tone: 'success' },
      onSuccess: async () => {
        await loadStatus(runId)
        bumpPlatformVersion()
        await refreshPlatform()
      },
    })
  }, [
    addToast,
    bumpPlatformVersion,
    loadStatus,
    projectedRuns,
    refreshPlatform,
    runId,
    runPlatformMutation,
    t,
  ])

  const replayDeadLetter = useCallback(async (deadLetterId: string) => {
    return runLoopConfirmableReplay({
      request: (flags) => api('/dlq/replay', {
        method: 'POST',
        body: JSON.stringify({ deadLetterId, ...flags }),
      }),
      failureMessage: t('toasts.deadLetterReplayFailed'),
      successToast: { message: t('toasts.deadLetterReplayed'), tone: 'success' },
      onSuccess: async () => {
        if (runId) await loadStatus(runId)
        bumpPlatformVersion()
        await refreshPlatform()
      },
    })
  }, [bumpPlatformVersion, loadStatus, refreshPlatform, runId, runLoopConfirmableReplay, t])

  const resolveDeadLetter = useCallback(async (deadLetterId: string, reason: string) => {
    const result = await runPlatformMutation({
      request: () => resolveDeadLetterEntry(deadLetterId, reason),
      failureMessage: t('toasts.deadLetterResolveFailed'),
      successToast: { message: t('toasts.deadLetterResolved'), tone: 'success' },
      onSuccess: async () => {
        bumpPlatformVersion()
        // Closing accepts loss; an empty queue is not verified recovery.
        await refreshPlatform()
      },
    })
    return result.ok
  }, [bumpPlatformVersion, refreshPlatform, runPlatformMutation, t])

  return {
    approveNode,
    cancelActiveRun,
    clearActiveRun,
    loadOlderEvents,
    openRun,
    redriveNode,
    replayDeadLetter,
    replayNode,
    resolveDeadLetter,
    startWorkflow,
    submitHumanForm,
    submitRunInput,
  }
}
