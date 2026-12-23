import { act, fireEvent, renderHook, screen } from '@testing-library/react'
import React from 'react'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import { ApiError, api } from '../api'
import { ConfirmProvider } from '../components/ConfirmDialog'
import { createRunTransitionGuard } from '../run-transition'
import { useWorkflowStore } from '../store'
import type { WorkflowDefinition } from '../types'
import type { AppCommandsOptions } from './app-command-types'
import { usePlatformMutation } from './usePlatformMutation'
import { consumeRecoveryAllClear } from '../components/recovery-all-clear-bus'
import { useRunCommands } from './useRunCommands'
import { runView } from '../test/run-view-fixture'

vi.mock('../api', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../api')>()
  const apiMock = vi.fn()
  return {
    ...actual,
    api: apiMock,
    // Typed reads route through contractApi; delegate to the same mock so the
    // path-keyed expectations below keep working.
    contractApi: (_operation: string, path: string, _request: unknown, options?: RequestInit) =>
      options === undefined ? apiMock(path) : apiMock(path, options),
  }
})

const initialState = useWorkflowStore.getState()
const workflow: WorkflowDefinition = {
  dslVersion: '1.0',
  id: 'workflow-1',
  name: 'Exact workflow',
  nodes: [{ id: 'done', type: 'noop', config: {} }],
  edges: [],
}

function options(): AppCommandsOptions {
  const state = useWorkflowStore.getState()
  return {
    store: {
      addEvents: state.addEvents,
      addToast: state.addToast,
      bumpPlatformVersion: state.bumpPlatformVersion,
      currentWorkflowInputs: state.currentWorkflowInputs,
      eventsCursor: state.eventsCursor,
      eventsHasMore: state.eventsHasMore,
      runId: state.runId,
      setActiveTab: state.setActiveTab,
      setEvents: state.setEvents,
      setEventsPagination: state.setEventsPagination,
      setRunDetail: state.setRunDetail,
      setRunId: state.setRunId,
      setRunNodes: state.setRunNodes,
    } as unknown as AppCommandsOptions['store'],
    permissions: ['runs.read', 'runs.start', 'workflows.write'],
    projectedRuns: [],
    refreshPlatform: vi.fn(async () => undefined),
    setCredentials: vi.fn(),
    projectRunSummary: vi.fn(),
    loadStatus: vi.fn(async () => undefined),
    runTransitionGuard: createRunTransitionGuard(
      () => useWorkflowStore.getState().runTransitionGeneration,
    ),
    runPlatformMutation: vi.fn() as AppCommandsOptions['runPlatformMutation'],
    setValidationIssues: vi.fn(),
    setAiReviewIssues: vi.fn(),
    setRunInputOpen: vi.fn(),
    setRunInputServerErrors: vi.fn(),
    setRunInputSubmitting: vi.fn(),
    setActivityRecoveryId: vi.fn(),
    setPaletteOpen: vi.fn(),
    setShortcutsOpen: vi.fn(),
    t: ((key: string) => key) as AppCommandsOptions['t'],
  }
}

beforeEach(() => {
  vi.mocked(api).mockReset().mockResolvedValue({ runId: 'run-1' })
  useWorkflowStore.setState({
    ...initialState,
    orgId: 'org-1',
    userId: 'user-1',
    toasts: [],
  }, true)
})

describe('useRunCommands workflow version authority', () => {
  it('submits the exact immutable version only for an unchanged saved canvas', async () => {
    useWorkflowStore.getState().hydrateWorkflow(workflow, {
      version: { id: 'version-7', version: 7 },
    })
    const { result } = renderHook(() => useRunCommands(options(), {
      validateWorkflow: vi.fn(async () => true),
    }))

    await act(async () => {
      await result.current.startWorkflow()
    })

    const request = vi.mocked(api).mock.calls[0]
    expect(request[0]).toBe('/start')
    const body = JSON.parse(String(request[1]?.body)) as Record<string, unknown>
    expect(body.workflowVersionId).toBe('version-7')
    expect(body.workflow).toMatchObject({
      id: workflow.id,
      name: workflow.name,
      nodes: workflow.nodes,
      edges: workflow.edges,
    })
  })

  it('omits stale version authority after a semantic edit', async () => {
    useWorkflowStore.getState().hydrateWorkflow(workflow, {
      version: { id: 'version-7', version: 7 },
    })
    useWorkflowStore.getState().setWorkflowName('Edited draft')
    const { result } = renderHook(() => useRunCommands(options(), {
      validateWorkflow: vi.fn(async () => true),
    }))

    await act(async () => {
      await result.current.startWorkflow()
    })

    const request = vi.mocked(api).mock.calls[0]
    const body = JSON.parse(String(request[1]?.body)) as Record<string, unknown>
    expect(body.workflowVersionId).toBeUndefined()
    expect(body.workflow).toMatchObject({ id: 'workflow-1', name: 'Edited draft' })
  })
})

describe('useRunCommands status projection boundary', () => {
  it.each([{}, { run: { id: 'wrong', status: 'succeeded' }, nodes: [], events: [], eventsCursor: null, eventsHasMore: false }])('preserves the selected run on malformed history: %j', async payload => {
    useWorkflowStore.setState({ runId: 'kept', runNodes: [{ nodeId: 'work', status: 'running' }] })
    vi.mocked(api).mockResolvedValue(payload)
    const opts = options()
    const { result } = renderHook(() => useRunCommands(opts, { validateWorkflow: vi.fn(async () => true) }))
    await act(async () => { await result.current.openRun('requested') })
    // The URL keeps naming the run on screen.
    expect(window.location.hash).toBe('#/runs/kept')
    expect(useWorkflowStore.getState().runId).toBe('kept')
    expect(useWorkflowStore.getState().runNodes).toEqual([{ nodeId: 'work', status: 'running' }])
    expect(opts.projectRunSummary).not.toHaveBeenCalled()
    expect(useWorkflowStore.getState().toasts).toHaveLength(1)
  })

  it('keeps a node the stream advanced while the active run was reopening', async () => {
    useWorkflowStore.setState({ runId: 'active', runNodes: [{ nodeId: 'collect', status: 'running' }] })
    let resolveRun!: (value: unknown) => void
    vi.mocked(api).mockImplementation(() => new Promise(resolve => { resolveRun = resolve }))
    const { result } = renderHook(() => useRunCommands(options(), { validateWorkflow: vi.fn(async () => true) }))
    let opening!: Promise<void>
    act(() => { opening = result.current.openRun('active') })
    useWorkflowStore.getState().mergeRunNode({ nodeId: 'collect', status: 'waiting' })
    await act(async () => {
      resolveRun(runView({ run: { id: 'active' }, nodes: [{ nodeId: 'collect', status: 'running' }] }))
      await opening
    })
    expect(useWorkflowStore.getState().runNodes).toEqual([{ nodeId: 'collect', status: 'waiting' }])
  })

  it('leaves a run closed when Back or Forward moved its page while it loaded', async () => {
    useWorkflowStore.setState({ runId: 'shown', runNodes: [] })
    let resolveRun!: (value: unknown) => void
    vi.mocked(api).mockImplementation(() => new Promise(resolve => { resolveRun = resolve }))
    const { result } = renderHook(() => useRunCommands(options(), { validateWorkflow: vi.fn(async () => true) }))
    let opening!: Promise<void>
    act(() => { opening = result.current.openRun('late') })
    expect(window.location.hash).toBe('#/runs/late')
    window.history.replaceState(null, '', '/#/runs/shown')
    await act(async () => {
      resolveRun(runView({ run: { id: 'late' }, nodes: [] }))
      await opening
    })
    expect(useWorkflowStore.getState().runId).toBe('shown')
    expect(window.location.hash).toBe('#/runs/shown')
  })

  it('does not consume the older-events cursor after an invalid page', async () => {
    const events = [{ id: 'kept', type: 'node.running' }]
    useWorkflowStore.setState({ runId: 'kept', events, eventsCursor: 'older', eventsHasMore: true })
    vi.mocked(api).mockResolvedValue({})
    const { result } = renderHook(() => useRunCommands(options(), { validateWorkflow: vi.fn(async () => true) }))
    await act(async () => { await result.current.loadOlderEvents() })
    expect(useWorkflowStore.getState().events).toEqual(events)
    expect(useWorkflowStore.getState().eventsCursor).toBe('older')
    expect(useWorkflowStore.getState().eventsHasMore).toBe(true)
  })
})


it('closes a failure without publishing a recovered all-clear handoff', async () => {
  consumeRecoveryAllClear()
  vi.mocked(api).mockImplementation(async path => path === '/dlq/resolve' ? { ok: true } : { open: 0 })
  const { result } = renderHook(() => useRunCommands({
    ...options(), runPlatformMutation: usePlatformMutation(),
  }, { validateWorkflow: vi.fn(async () => true) }))
  await act(async () => { expect(await result.current.resolveDeadLetter('failure-1', 'accepted')).toBe(true) })
  expect(vi.mocked(api).mock.calls.map(([path]) => path)).toEqual(['/dlq/resolve'])
  expect(consumeRecoveryAllClear()).toBeNull()
})

describe('useRunCommands loop replay 409 confirmation', () => {
  const wrapper = ({ children }: { children: React.ReactNode }) => (
    <ConfirmProvider>{children}</ConfirmProvider>
  )

  const confirmError = () => new ApiError('loop confirmation required', {
    statusCode: 409,
    code: 'loop_replay_confirmation_required',
    params: {
      reason: 'unknown_items',
      loopProgress: {
        totalCount: 5,
        succeededCount: 2,
        failedCount: 0,
        unknownCount: 1,
        notAttemptedCount: 2,
        tool: 'http.request',
      },
    },
  })

  it('opens the shared confirm dialog on 409 and retries replayDeadLetter with confirmUnknownItems', async () => {
    vi.mocked(api)
      .mockRejectedValueOnce(confirmError())
      .mockResolvedValueOnce({ ok: true })
    const { result } = renderHook(() => useRunCommands({
      ...options(), runPlatformMutation: usePlatformMutation(),
    }, { validateWorkflow: vi.fn(async () => true) }), { wrapper })

    let pending: Promise<boolean>
    act(() => {
      pending = result.current.replayDeadLetter('dlq-loop')
    })

    const confirmBtn = await screen.findByTestId('confirm-dialog-confirm')
    expect(screen.getByRole('alertdialog')).toHaveTextContent(/1 of 5 items has an unknown write outcome.*retry it along/i)
    fireEvent.click(confirmBtn)

    await act(async () => {
      expect(await pending!).toBe(true)
    })

    const calls = vi.mocked(api).mock.calls
    expect(calls).toHaveLength(2)
    expect(JSON.parse((calls[1]![1] as { body: string }).body)).toEqual({
      deadLetterId: 'dlq-loop',
      confirmChangedInputs: false,
      confirmUnknownItems: true,
    })
  })

  it('cancels cleanly without error toast when operator dismisses the loop confirm dialog', async () => {
    const addToast = vi.fn()
    vi.mocked(api).mockRejectedValueOnce(confirmError())
    const opts = options()
    opts.store.addToast = addToast
    const { result } = renderHook(() => useRunCommands({
      ...opts, runPlatformMutation: usePlatformMutation(),
    }, { validateWorkflow: vi.fn(async () => true) }), { wrapper })

    let pending: Promise<boolean>
    act(() => {
      pending = result.current.replayDeadLetter('dlq-loop-cancel')
    })

    const cancelBtn = await screen.findByTestId('confirm-dialog-cancel')
    fireEvent.click(cancelBtn)

    await act(async () => {
      expect(await pending!).toBe(false)
    })

    expect(vi.mocked(api)).toHaveBeenCalledTimes(1)
    expect(addToast).not.toHaveBeenCalled()
  })
})
