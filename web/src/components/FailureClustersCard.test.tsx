import { deadLetterWireDefaults } from '../test/dead-letter-fixture'
import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import { beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { api } from '../api'
import { useWorkflowStore } from '../store'
import { FailureClustersCard } from './FailureClustersCard'

vi.mock('../api', async () => {
  const { contractApiOver } = await import('../test/contract-api-mock')
  const { healthDelta } = await import('../test/health-delta-fixture')
  const { patchResponse } = await import('../test/patch-response-fixture')
  const { runView, versionRows } = await import('../test/run-view-fixture')
  const api = vi.fn()
  // Typed calls reach the same path-keyed mock; partial fixtures are completed to the manifest.
  return {
    api,
    contractApi: contractApiOver(api, {
      'GET /run': runView,
      'GET /workflows/versions': versionRows,
      'GET /dlq/clusters': (value: { clusters?: Record<string, unknown>[] }) => ({
        ...value,
        clusters: value.clusters?.map(cluster => ({ recurredAfterRecovery: false, ...cluster })),
      }),
      'GET /workflows/health/delta': healthDelta,
      'POST /ai/patch-workflow': (value: Record<string, unknown>) => patchResponse(value, 'upstream 502'),
      'POST /recovery/playbooks/{id}/use': (value: { suggestion: Record<string, unknown> }) => ({ suggestion: patchResponse(value.suggestion, 'upstream 502') }),
    }),
  }
})

describe('<FailureClustersCard />', () => {
  // The recovery tests open the lazy dialog; a cold transform can outlast the test timeout.
  beforeAll(async () => {
    await import('./RecoveryDialog')
  }, 30_000)

  beforeEach(() => {
    useWorkflowStore.setState({ toasts: [] })
    vi.mocked(api).mockReset()
  })

  it('renders cluster rows and expands workflow details', async () => {
    vi.mocked(api).mockResolvedValueOnce({
      totalSamples: 2,
      windowDays: 30,
      clusters: [{
        signature: 'HTTP 401 on http node',
        category: 'http_error',
        frequency: 2,
        affectedWorkflows: [{ workflowId: 'wf-billing', workflowName: 'Billing Flow', count: 2 }],
        firstSeen: '2026-01-01T10:00:00.000Z',
        lastSeen: '2026-01-01T11:00:00.000Z',
        suggestedOwner: 'workflow_author',
        samples: [{ source: 'dead_letter', id: 'dlq-1', runId: 'run-1234567890abcdef' }],
      }],
    })

    render(<FailureClustersCard canRecover />)

    const row = await screen.findByRole('button', { name: /HTTP 401 on http node/i })
    // The row's accessible name leads with the localized category, so a screen
    // reader hears the classification (the visual category pill is otherwise
    // hidden by the button's aria-label).
    expect(row).toHaveAccessibleName(/^HTTP:/)
    expect(screen.getByText('1 pattern')).toBeInTheDocument()
    expect(screen.getByText('Workflow author')).toBeInTheDocument()

    fireEvent.click(row)

    expect(screen.getByText('Billing Flow')).toBeInTheDocument()
    expect(screen.getByText('run-12345678…')).toBeInTheDocument()
  })

  it('renders an empty state when no clusters are returned', async () => {
    vi.mocked(api).mockResolvedValueOnce({ clusters: [], totalSamples: 0, windowDays: 7 })

    render(<FailureClustersCard canRecover />)

    expect(await screen.findByTestId('clusters-empty')).toBeInTheDocument()
  })

  it('renders an error state when the cluster endpoint fails', async () => {
    vi.mocked(api).mockRejectedValueOnce(new Error('service down'))

    render(<FailureClustersCard canRecover />)

    await waitFor(() => {
      expect(screen.getByText(/Cluster rollup unavailable — service down/i)).toBeInTheDocument()
    })
  })

  it('caps the samples list to the first 50 with a show-more toggle when a cluster has more', async () => {
    // Use short padded ids so the first-12-char slice the component
    // renders (`runId.slice(0, 12)`) still distinguishes samples.
    // Example index 1 → "run-00000001-x", sliced to "run-00000001".
    const samples = Array.from({ length: 75 }, (_, i) => ({
      source: 'dead_letter' as const,
      id: `dlq-${i + 1}`,
      runId: `run-${String(i + 1).padStart(8, '0')}-x`,
    }))
    vi.mocked(api).mockResolvedValueOnce({
      totalSamples: 75,
      windowDays: 30,
      clusters: [{
        signature: 'HTTP 401 on http node',
        category: 'http_error',
        frequency: 75,
        affectedWorkflows: [{ workflowId: 'wf', workflowName: 'Flow', count: 75 }],
        firstSeen: '2026-01-01T10:00:00.000Z',
        lastSeen: '2026-01-01T11:00:00.000Z',
        suggestedOwner: 'workflow_author',
        samples,
      }],
    })

    render(<FailureClustersCard canRecover />)

    // Expand the cluster so the samples list is in the DOM.
    fireEvent.click(await screen.findByRole('button', { name: /HTTP 401 on http node/i }))

    // First 50 samples render; the 51st is NOT in the DOM yet.
    expect(screen.getByText('run-00000001…')).toBeInTheDocument()
    expect(screen.getByText('run-00000050…')).toBeInTheDocument()
    expect(screen.queryByText('run-00000051…')).toBeNull()

    // The toggle reveals the rest. Label includes the remaining count.
    const toggle = screen.getByTestId('cluster-samples-toggle-HTTP 401 on http node')
    expect(toggle).toHaveTextContent(/25/)
    fireEvent.click(toggle)

    expect(screen.getByText('run-00000051…')).toBeInTheDocument()
    expect(screen.getByText('run-00000075…')).toBeInTheDocument()
    // Label flips to "Show fewer".
    expect(screen.getByTestId('cluster-samples-toggle-HTTP 401 on http node')).toHaveTextContent(/fewer/i)
  })

  it('falls back to a still-open DLQ member when the representative is stale', async () => {
    const staleDlq = {
      ...deadLetterWireDefaults,
      id: 'dlq-stale',
      runId: 'run-stale-1234567890',
      nodeId: 'fetch',
      attempt: 1,
      status: 'replayed',
      workflowJson: { dslVersion: '1.0', nodes: [{ id: 'fetch', type: 'http', config: { url: 'https://x' } }], edges: [] },
      nodeJson: { id: 'fetch', type: 'http', config: { url: 'https://x' } },
      errorJson: { message: 'already replayed' },
    }
    const openDlq = {
      ...staleDlq,
      id: 'dlq-open',
      runId: 'run-open-1234567890',
      status: 'open',
      errorJson: { message: 'still open' },
    }
    vi.mocked(api)
      .mockResolvedValueOnce({
        totalSamples: 2,
        windowDays: 30,
        clusters: [{
          signature: 'HTTP 401 on http node',
          category: 'http_error',
          frequency: 2,
          affectedWorkflows: [{ workflowId: 'wf-billing', workflowName: 'Billing Flow', count: 2 }],
          firstSeen: '2026-01-01T10:00:00.000Z',
          lastSeen: '2026-01-01T11:00:00.000Z',
          suggestedOwner: 'workflow_author',
          samples: [{ source: 'dead_letter', id: 'dlq-stale', runId: 'run-stale-1234567890' }],
        }],
      })
      .mockResolvedValueOnce({ deadLetterIds: ['dlq-open'], total: 1, capped: false })
      .mockResolvedValueOnce(staleDlq)
      .mockResolvedValueOnce(openDlq)

    render(<FailureClustersCard canRecover />)

    fireEvent.click(await screen.findByRole('button', { name: /HTTP 401 on http node/i }))
    fireEvent.click(screen.getByRole('button', { name: /Recover this pattern/i }))

    expect(await screen.findByText(/Recover fetch on run run-open/i)).toBeInTheDocument()
    expect(vi.mocked(api).mock.calls.map((call) => call[0])).toContain('/dlq/entries/dlq-open')
  })

  it('offers no cluster recovery unless the caller grants it', async () => {
    vi.mocked(api).mockResolvedValueOnce({
      totalSamples: 2,
      windowDays: 30,
      clusters: [{
        signature: 'HTTP 401 on http node',
        category: 'http_error',
        frequency: 2,
        affectedWorkflows: [{ workflowId: 'wf-billing', workflowName: 'Billing Flow', count: 2 }],
        firstSeen: '2026-01-01T10:00:00.000Z',
        lastSeen: '2026-01-01T11:00:00.000Z',
        suggestedOwner: 'workflow_author',
        samples: [{ source: 'dead_letter', id: 'dlq-1', runId: 'run-1234567890abcdef' }],
      }],
    })

    render(<FailureClustersCard />)

    fireEvent.click(await screen.findByRole('button', { name: /HTTP 401 on http node/i }))
    expect(screen.queryByRole('button', { name: /Recover this pattern/i })).toBeNull()
  })

  it('keeps the cluster success state mounted while refreshed data arrives', async () => {
    const cluster = {
      signature: 'HTTP 502 on fetch',
      category: 'http_error',
      frequency: 2,
      affectedWorkflows: [{ workflowId: 'wf-recovery', workflowName: 'Recovery Flow', count: 2 }],
      firstSeen: '2026-07-01T10:00:00.000Z',
      lastSeen: '2026-07-01T11:00:00.000Z',
      suggestedOwner: 'workflow_author',
      samples: [{ source: 'dead_letter', id: 'dlq-recovery', runId: 'run-recovery-12345678' }],
    }
    const dlq = {
      ...deadLetterWireDefaults,
      id: 'dlq-recovery',
      runId: 'run-recovery-12345678',
      nodeId: 'fetch',
      attempt: 3,
      status: 'open',
      workflowJson: {
        dslVersion: '1.0',
        nodes: [{ id: 'fetch', type: 'http', config: { url: 'https://example.test' } }],
        edges: [],
      },
      nodeJson: { id: 'fetch', type: 'http', config: { url: 'https://example.test' } },
      errorJson: { message: 'upstream 502' },
    }
    const delta = {
      workflowId: 'wf-recovery',
      afterVersion: 2,
      windowDays: 1,
      hasEnoughData: false,
      minRunsForDelta: 5,
      before: { score: 80, status: 'healthy', signals: { p95LatencyMs: null, totalRuns: 0, totalCostUsd: 0 } },
      after: { score: 80, status: 'healthy', signals: { p95LatencyMs: null, totalRuns: 2, totalCostUsd: 0 } },
      delta: null,
      recentRunsAgainstAfter: { totalRuns: 2, succeeded: 2, failed: 0, running: 0 },
      sameFailureSinceApply: { count: 0, sampleDeadLetterIds: [], priorSignature: 'HTTP 502 on fetch' },
      priorVersion: null,
    }
    const clustersPayload = { clusters: [cluster], totalSamples: 2, windowDays: 30 }
    const refreshedClustersPayload = { clusters: [], totalSamples: 0, windowDays: 30 }
    let clusterRequestCount = 0
    let resolveClusterRefresh: ((payload: typeof clustersPayload) => void) | undefined

    vi.mocked(api).mockImplementation(async (path: string) => {
      if (path === '/dlq/clusters') {
        clusterRequestCount += 1
        if (clusterRequestCount === 1) return clustersPayload
        return new Promise<typeof clustersPayload>((resolve) => {
          resolveClusterRefresh = resolve
        })
      }
      if (path.startsWith('/dlq/cluster-members?')) return { deadLetterIds: ['dlq-recovery', 'dlq-peer'], total: 2, capped: false }
      if (path === '/dlq/entries/dlq-recovery') return dlq
      if (path === '/ai/patch-workflow') {
        return {
          mode: 'ai',
          suggestedWorkflow: {
            dslVersion: '1.0',
            nodes: [{ id: 'fetch', type: 'http', config: { url: 'https://example.test', retry: { maxAttempts: 3 } } }],
            edges: [],
          },
          rationale: 'Retry the transient response.',
        }
      }
      if (path === '/dlq/validate-fix') return { runId: 'validation-cluster' }
      if (path.startsWith('/run?runId=validation-cluster')) {
        return { run: { id: 'validation-cluster', status: 'succeeded' }, nodes: [{ nodeId: 'fetch', status: 'succeeded' }], events: [], eventsCursor: null, eventsHasMore: false }
      }
      if (path === '/workflows/save') return { workflowId: 'wf-recovery', versionId: 'v2', version: 2 }
      if (path === '/dlq/cluster-apply') return { replayed: 2, failed: 0, errors: [] }
      if (path.startsWith('/workflows/health/delta?')) return delta
      if (path === '/members') return []
      return { ok: true }
    })

    render(<FailureClustersCard canRecover />)

    fireEvent.click(await screen.findByRole('button', { name: /HTTP 502 on fetch/i }))
    fireEvent.click(screen.getByRole('button', { name: /Recover this pattern/i }))
    await screen.findByRole('heading', { name: /Recover fetch on run run-reco/i })
    fireEvent.click(screen.getByRole('button', { name: /Generate suggestion/i }))
    fireEvent.click(await screen.findByRole('button', { name: /Validate 1 sample.*2 entries/i }))
    fireEvent.click(await screen.findByRole('button', { name: /Apply to 2 entries/i }))

    await waitFor(() => {
      expect(screen.getAllByText(/Patch applied/i).length).toBeGreaterThan(0)
    })
    await waitFor(() => {
      expect(clusterRequestCount).toBe(2)
      expect(resolveClusterRefresh).toBeDefined()
    })
    const resolveRefresh = resolveClusterRefresh
    if (!resolveRefresh) throw new Error('cluster refresh was not pending')
    resolveRefresh(refreshedClustersPayload)

    await waitFor(() => {
      expect(screen.getAllByText(/Patch applied/i).length).toBeGreaterThan(0)
    })
    expect(screen.queryByRole('button', { name: /Generate suggestion/i })).toBeNull()
  })

  it('opens Replay Lab for the representative run when the cluster dialog has no AI key', async () => {
    useWorkflowStore.setState({ aiHealth: { enabled: false, model: 'm', timeoutMs: 1, maxRetries: 0 } })
    const cluster = {
      signature: 'HTTP 502 on fetch',
      category: 'http_error',
      frequency: 2,
      affectedWorkflows: [{ workflowId: 'wf-recovery', workflowName: 'Recovery Flow', count: 2 }],
      firstSeen: '2026-07-01T10:00:00.000Z',
      lastSeen: '2026-07-01T11:00:00.000Z',
      suggestedOwner: 'workflow_author',
      samples: [{ source: 'dead_letter', id: 'dlq-recovery', runId: 'run-recovery-12345678' }],
    }
    const clustersPayload = { clusters: [cluster], totalSamples: 2, windowDays: 30 }
    const dlq = {
      ...deadLetterWireDefaults,
      id: 'dlq-recovery',
      runId: 'run-recovery-12345678',
      nodeId: 'fetch',
      attempt: 3,
      status: 'open',
      workflowJson: { dslVersion: '1.0', nodes: [{ id: 'fetch', type: 'http', config: {} }], edges: [] },
      nodeJson: { id: 'fetch', type: 'http', config: {} },
      errorJson: { message: 'upstream 502' },
    }
    vi.mocked(api).mockImplementation(async (path: string) => {
      if (path === '/dlq/clusters') return clustersPayload
      if (path.startsWith('/dlq/cluster-members?')) return { deadLetterIds: ['dlq-recovery', 'dlq-peer'], total: 2, capped: false }
      if (path === '/dlq/entries/dlq-recovery') return dlq
      return { ok: true }
    })
    try {
      render(<FailureClustersCard canRecover canStartRuns />)
      fireEvent.click(await screen.findByRole('button', { name: /HTTP 502 on fetch/i }))
      fireEvent.click(screen.getByRole('button', { name: /Recover this pattern/i }))
      fireEvent.click(await screen.findByTestId('recovery-replay-in-lab'))
      expect(await screen.findByRole('button', { name: 'Start replay' })).toBeInTheDocument()
      expect(screen.getByText('run-recovery-12345678')).toBeInTheDocument()
    } finally {
      useWorkflowStore.setState({ aiHealth: null })
    }
  })
})
