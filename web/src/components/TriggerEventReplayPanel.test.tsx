import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { ApiError, contractApi } from '../api'
import { initI18n } from '../i18n'
import { useWorkflowStore } from '../store'

vi.mock('../api', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../api')>()
  return {
    ...actual,
    contractApi: vi.fn(),
  }
})

import { TriggerEventReplayPanel } from './TriggerEventReplayPanel'

const initialStoreState = useWorkflowStore.getState()

function makeIdentity(permissions: string[]) {
  return {
    identity: { userId: 'user-1', email: 'op@janusly.dev', mode: 'dev-headers' as const, source: 'dev' as const },
    profile: { name: 'Operator', email: 'op@janusly.dev' },
    organizations: [{
      id: 'org-1',
      name: 'Acme',
      plan: 'pro',
      role: 'editor',
      roleBase: 'editor' as const,
      permissions,
      usable: true,
      developmentFallback: true,
      isOwner: false,
    }],
    invitations: [],
    currentOrganizationId: 'org-1',
    selectionRequired: false,
    needsOrganization: false,
    truncated: false,
    invitationsTruncated: false,
  }
}

const sampleEvents = [
  {
    id: 'evt-started-1',
    nodeId: 'on_github',
    triggerType: 'webhook_received',
    provider: 'github',
    eventType: 'pull_request.opened',
    status: 'started',
    runId: 'run-orig-1234',
    skippedReason: null,
    payloadPreview: '{"provider":"github","eventType":"pull_request.opened","pull_request":{"id":42}}',
    createdAt: new Date(Date.now() - 120_000).toISOString(),
  },
  {
    id: 'evt-dedup-2',
    nodeId: 'on_github',
    triggerType: 'webhook_received',
    provider: 'github',
    eventType: 'pull_request.synchronize',
    status: 'skipped',
    runId: null,
    skippedReason: 'resource_deduplicated',
    payloadPreview: '{"provider":"github","eventType":"pull_request.synchronize","pull_request":{"id":42}}',
    createdAt: new Date(Date.now() - 30_000).toISOString(),
  },
  {
    id: 'evt-received-3',
    nodeId: 'on_github',
    triggerType: 'webhook_received',
    provider: 'github',
    eventType: 'push',
    status: 'received',
    runId: null,
    skippedReason: null,
    payloadPreview: '{}',
    createdAt: new Date(Date.now() - 10_000).toISOString(),
  },
  {
    id: 'evt-other-node',
    nodeId: 'on_stripe',
    triggerType: 'webhook_received',
    provider: 'generic_hmac',
    eventType: 'charge.disputed',
    status: 'started',
    runId: 'run-other',
    skippedReason: null,
    payloadPreview: '{}',
    createdAt: new Date(Date.now() - 5_000).toISOString(),
  },
]

beforeEach(() => {
  initI18n('en')
  vi.mocked(contractApi).mockReset()
  useWorkflowStore.setState({
    ...initialStoreState,
    currentWorkflowId: 'wf-pr-triage',
    currentWorkflowName: 'PR Triage',
    currentWorkflowSaved: true,
    workflowDirty: false,
    nodes: [{
      id: 'on_github',
      position: { x: 0, y: 0 },
      data: { label: 'GitHub PR', type: 'webhook_received', config: { provider: 'github', webhookCredential: 'gh-secret' } },
    }],
    edges: [],
    toasts: [],
    identityContext: makeIdentity(['runs.read', 'runs.start', 'workflows.write']),
  }, true)
})

afterEach(() => {
  cleanup()
  useWorkflowStore.setState(initialStoreState, true)
})

describe('<TriggerEventReplayPanel />', () => {
  it('loads recent events, distinguishes resource_deduplicated badges, and expands payload previews', async () => {
    vi.mocked(contractApi).mockResolvedValueOnce({
      workflowId: 'wf-pr-triage',
      events: sampleEvents,
    })

    render(<TriggerEventReplayPanel workflowId="wf-pr-triage" nodeId="on_github" />)

    expect(screen.getByTestId('trigger-events-loading')).toBeInTheDocument()

    await waitFor(() => {
      expect(screen.getByTestId('trigger-event-evt-started-1')).toBeInTheDocument()
    })

    expect(vi.mocked(contractApi)).toHaveBeenCalledWith(
      'GET /workflows/{id}/trigger-events',
      '/v1/workflows/wf-pr-triage/trigger-events',
      undefined,
      expect.objectContaining({ signal: expect.any(AbortSignal), guard: expect.any(Function) }),
    )
    expect(screen.getByTestId('trigger-event-status-evt-started-1')).toHaveTextContent('Started')
    expect(screen.getByTestId('trigger-event-status-evt-dedup-2')).toHaveTextContent('Deduplicated')
    expect(screen.getByTestId('trigger-event-status-evt-dedup-2')).toHaveAttribute('data-tone', 'warning')
    expect(screen.getByTestId('trigger-event-status-evt-received-3')).toHaveTextContent('Received')
    expect(screen.queryByTestId('trigger-event-evt-other-node')).toBeNull()
    expect(screen.getByTestId('trigger-event-payload-evt-dedup-2')).toHaveTextContent('"pull_request"')
  })

  it('renders empty state when no events have arrived yet', async () => {
    vi.mocked(contractApi).mockResolvedValueOnce({
      workflowId: 'wf-pr-triage',
      events: [],
    })

    render(<TriggerEventReplayPanel workflowId="wf-pr-triage" nodeId="on_github" />)

    await waitFor(() => {
      expect(screen.getByTestId('trigger-events-empty')).toHaveTextContent('No inbound events recorded yet.')
    })
  })

  it('surfaces load errors and retries when Refresh is clicked', async () => {
    vi.mocked(contractApi)
      .mockRejectedValueOnce(new ApiError('Backend unavailable', { statusCode: 503 }))
      .mockResolvedValueOnce({ workflowId: 'wf-pr-triage', events: [sampleEvents[0]] })

    render(<TriggerEventReplayPanel workflowId="wf-pr-triage" nodeId="on_github" />)

    await waitFor(() => {
      expect(screen.getByTestId('trigger-events-error')).toHaveTextContent('Backend unavailable')
    })

    fireEvent.click(screen.getByTestId('trigger-events-refresh'))

    await waitFor(() => {
      expect(screen.getByTestId('trigger-event-evt-started-1')).toBeInTheDocument()
    })
  })

  it('replays a historical event against a dirty canvas draft in validation mode and opens the run in one click', async () => {
    useWorkflowStore.setState({ workflowDirty: true })
    vi.mocked(contractApi)
      .mockResolvedValueOnce({ workflowId: 'wf-pr-triage', events: sampleEvents })
      .mockResolvedValueOnce({
        runId: 'run-val-99887766',
        replayMode: 'validation',
        sourceTriggerEventId: 'evt-dedup-2',
      })

    render(<TriggerEventReplayPanel workflowId="wf-pr-triage" nodeId="on_github" />)

    await waitFor(() => {
      expect(screen.getByTestId('trigger-event-replay-evt-dedup-2')).toBeInTheDocument()
    })

    fireEvent.click(screen.getByTestId('trigger-event-replay-evt-dedup-2'))

    await waitFor(() => {
      expect(screen.getByTestId('trigger-event-replay-confirmation')).toBeInTheDocument()
    })

    expect(vi.mocked(contractApi)).toHaveBeenNthCalledWith(
      2,
      'POST /workflows/{id}/replay-event',
      '/v1/workflows/wf-pr-triage/replay-event',
      expect.objectContaining({
        triggerEventId: 'evt-dedup-2',
        workflow: expect.objectContaining({ id: 'wf-pr-triage' }),
      }),
      expect.objectContaining({ guard: expect.any(Function) }),
    )
    expect(screen.getByTestId('trigger-event-replay-confirmation')).toHaveTextContent('Validation · no writes')
    expect(screen.getByTestId('trigger-event-replay-confirmation')).toHaveTextContent('run-val-')
    expect(useWorkflowStore.getState().toasts).toEqual(
      expect.arrayContaining([
        expect.objectContaining({ tone: 'success', message: expect.stringContaining('run-val-') }),
      ]),
    )

    fireEvent.click(screen.getByTestId('trigger-event-open-run'))

    const nextState = useWorkflowStore.getState()
    expect(nextState.runId).toBe('run-val-99887766')
    expect(nextState.runDetail).toMatchObject({
      id: 'run-val-99887766',
      workflowId: 'wf-pr-triage',
      replayMode: 'validation',
    })
    expect(nextState.activeTab).toBe('runs')
  })

  it('omits workflow draft on replay when canvas matches the latest saved version', async () => {
    useWorkflowStore.setState({
      currentWorkflowVersion: { id: 'v3-id', version: 3 },
      newestSavedVersion: { workflowId: 'wf-pr-triage', version: 3 },
    })
    vi.mocked(contractApi)
      .mockResolvedValueOnce({ workflowId: 'wf-pr-triage', events: [sampleEvents[0]] })
      .mockResolvedValueOnce({
        runId: 'run-val-saved123',
        replayMode: 'validation',
        sourceTriggerEventId: 'evt-started-1',
      })

    render(<TriggerEventReplayPanel workflowId="wf-pr-triage" nodeId="on_github" />)

    await waitFor(() => {
      expect(screen.getByTestId('trigger-event-replay-evt-started-1')).toBeInTheDocument()
    })

    fireEvent.click(screen.getByTestId('trigger-event-replay-evt-started-1'))

    await waitFor(() => {
      expect(screen.getByTestId('trigger-event-replay-confirmation')).toBeInTheDocument()
    })

    expect(vi.mocked(contractApi)).toHaveBeenNthCalledWith(
      2,
      'POST /workflows/{id}/replay-event',
      '/v1/workflows/wf-pr-triage/replay-event',
      { triggerEventId: 'evt-started-1' },
      expect.objectContaining({ guard: expect.any(Function) }),
    )
  })

  it('sends the canvas when an older saved version is open', async () => {
    useWorkflowStore.setState({
      currentWorkflowVersion: { id: 'v1-id', version: 1 },
      newestSavedVersion: { workflowId: 'wf-pr-triage', version: 3 },
    })
    vi.mocked(contractApi)
      .mockResolvedValueOnce({ workflowId: 'wf-pr-triage', events: [sampleEvents[0]] })
      .mockResolvedValueOnce({ runId: 'run-val-old1', replayMode: 'validation', sourceTriggerEventId: 'evt-started-1' })

    render(<TriggerEventReplayPanel workflowId="wf-pr-triage" nodeId="on_github" />)
    fireEvent.click(await screen.findByTestId('trigger-event-replay-evt-started-1'))

    await waitFor(() => expect(vi.mocked(contractApi)).toHaveBeenCalledTimes(2))
    expect(vi.mocked(contractApi).mock.calls[1][2]).toMatchObject({ workflow: { id: 'wf-pr-triage' } })
  })

  it('surfaces replay errors cleanly without losing the event list', async () => {
    vi.mocked(contractApi)
      .mockResolvedValueOnce({ workflowId: 'wf-pr-triage', events: [sampleEvents[0]] })
      .mockRejectedValueOnce(new ApiError('Validation failed', { statusCode: 400 }))

    render(<TriggerEventReplayPanel workflowId="wf-pr-triage" nodeId="on_github" />)

    await waitFor(() => {
      expect(screen.getByTestId('trigger-event-replay-evt-started-1')).toBeInTheDocument()
    })

    fireEvent.click(screen.getByTestId('trigger-event-replay-evt-started-1'))

    await waitFor(() => {
      expect(screen.getByTestId('trigger-event-replay-error')).toHaveTextContent('Validation failed')
    })
    expect(screen.getByTestId('trigger-event-evt-started-1')).toBeInTheDocument()
  })

  it('hides replay actions for viewers without runs.start and hides the panel without runs.read', async () => {
    useWorkflowStore.setState({ identityContext: makeIdentity(['runs.read']) })
    vi.mocked(contractApi).mockResolvedValueOnce({ workflowId: 'wf-pr-triage', events: [sampleEvents[0]] })

    const view = render(<TriggerEventReplayPanel workflowId="wf-pr-triage" nodeId="on_github" />)
    await waitFor(() => {
      expect(screen.getByTestId('trigger-event-evt-started-1')).toBeInTheDocument()
    })
    expect(screen.queryByTestId('trigger-event-replay-evt-started-1')).toBeNull()

    act(() => {
      useWorkflowStore.setState({ identityContext: makeIdentity([]) })
    })
    view.rerender(<TriggerEventReplayPanel workflowId="wf-pr-triage" nodeId="on_github" />)
    expect(screen.queryByTestId('trigger-event-replay-panel')).toBeNull()
  })

  it('skips fetching for an unsaved current workflow draft', () => {
    useWorkflowStore.setState({ currentWorkflowSaved: false })

    render(<TriggerEventReplayPanel workflowId="wf-pr-triage" nodeId="on_github" />)

    expect(screen.getByTestId('trigger-events-unsaved')).toBeInTheDocument()
    expect(vi.mocked(contractApi)).not.toHaveBeenCalled()
  })
})
