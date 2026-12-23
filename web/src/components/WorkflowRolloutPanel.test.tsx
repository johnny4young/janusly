import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'

import { api } from '../api'
import { useWorkflowStore } from '../store'
import { PLATFORM_TAG, invalidateTags } from '../lib/query-cache'
import { deferred } from '../test/deferred'
import { ConfirmProvider } from './ConfirmDialog'
import { WorkflowRolloutPanel } from './WorkflowRolloutPanel'

vi.mock('../api', async () => {
  const { contractApiOver } = await import('../test/contract-api-mock')
  const api = vi.fn()
  return { api, contractApi: contractApiOver(api) }
})

const initialState = useWorkflowStore.getState()
const versionRow = { orgId: 'org-1', workflowId: 'workflow-1', createdAt: null, createdBy: null, dagJson: { nodes: [], edges: [] }, sloJson: null, upstreamHealthSources: null, source: 'editor', actor: { kind: 'system', id: null, name: null } }
const versions = [
  { ...versionRow, id: 'version-2', version: 2 },
  { ...versionRow, id: 'version-1', version: 1 },
]

function qualificationSummary(overrides: Record<string, unknown> = {}) {
  return {
    baselineCaseCount: 4,
    baselineDatasetValid: true,
    candidateAssertionCount: 4,
    candidateCaseCount: 4,
    passedCandidateAssertions: 4,
    failedCandidateAssertions: 0,
    regressionCount: 0,
    coverageFailureCount: 0,
    datasetDigest: 'digest-1',
    datasetVersion: 'semantic-outcomes-v1',
    mode: 'compare',
    status: 'passed',
    failures: [],
    failuresTruncated: false,
    ...overrides,
  }
}

function activeRollout(overrides: Record<string, unknown> = {}) {
  return {
    id: 'rollout-1',
    workflowId: 'workflow-1',
    baselineVersionId: 'version-1',
    canaryVersionId: 'version-2',
    trafficPercent: 20,
    minimumSampleSize: 5,
    minimumSuccessRatePercent: 90,
    status: 'active',
    baselineSucceeded: 8,
    baselineFailed: 1,
    canarySucceeded: 4,
    canaryFailed: 1,
    rolledBackReason: null,
    decisionReason: null,
    createdAt: '2026-07-21T12:00:00.000Z',
    updatedAt: '2026-07-21T12:05:00.000Z',
    endedAt: null,
    lastOutcomeAt: '2026-07-21T12:05:00.000Z',
    ...overrides,
  }
}

function passedQualification(overrides: Record<string, unknown> = {}) {
  return {
    required: true,
    qualification: {
      id: 'qualification-1',
      workflowId: 'workflow-1',
      baselineVersionId: 'version-1',
      candidateVersionId: 'version-2',
      datasetVersion: 'semantic-outcomes-v1',
      datasetDigest: 'digest-1',
      mode: 'compare',
      status: 'passed',
      createdAt: '2026-07-21T11:55:00.000Z',
      summary: qualificationSummary(),
      ...overrides,
    },
  }
}

async function openPromote() {
  fireEvent.click(await screen.findByTestId('workflow-promote-open'))
  return screen.findByTestId('workflow-promote-dialog')
}

type QualificationPayload = {
  required: boolean
  qualification: ReturnType<typeof passedQualification>['qualification'] | null
}

describe('<WorkflowRolloutPanel />', () => {
  beforeAll(async () => {
    // Cold Vite transforms belong to fixture setup, not the control deadline.
    await Promise.all([import('./WorkflowRolloutStatus'), import('./WorkflowRecoveryQualification')])
  })

  beforeEach(() => {
    vi.mocked(api).mockReset()
    useWorkflowStore.setState({
      ...initialState,
      currentWorkflowId: 'workflow-1',
      currentWorkflowSaved: true,
      toasts: [],
    }, true)
  })

  it('does not keep old version controls when the newly selected workflow fails to load', async () => {
    vi.mocked(api).mockImplementation(async path => {
      if (path.includes('workflow-2')) throw new Error('new workflow offline')
      if (path.startsWith('/workflows/versions')) return versions
      if (path.includes('/rollout/qualification')) return { required: false, qualification: null }
      return { rollout: null }
    })
    render(<WorkflowRolloutPanel />)
    await openPromote()
    await waitFor(() => expect(screen.getByRole('button', { name: 'Start canary' })).toBeEnabled())
    act(() => useWorkflowStore.setState({ currentWorkflowId: 'workflow-2' }))
    await waitFor(() => expect(useWorkflowStore.getState().toasts).toHaveLength(1))
    expect(screen.queryByRole('button', { name: 'Start canary' })).not.toBeInTheDocument()
    expect(screen.queryByTestId('workflow-promote-open')).not.toBeInTheDocument()
    expect(vi.mocked(api).mock.calls.some(([path]) => path.includes('workflow-2/rollout/qualification'))).toBe(false)
  })

  it.each(['workflow', 'organization', 'user', 'readOnly', 'unmount', 'refresh'] as const)(
    'does not dispatch an old confirmation after %s changes', async change => {
      vi.mocked(api).mockImplementation(async path => {
        if (path.startsWith('/workflows/versions')) return versions
        if (path.includes('/rollout/qualification')) return { required: false, qualification: null }
        return { rollout: activeRollout() }
      })
      const view = render(<ConfirmProvider><WorkflowRolloutPanel /></ConfirmProvider>)
      fireEvent.click(await screen.findByRole('button', { name: 'Return to baseline' }))
      if (change === 'refresh') {
        act(() => invalidateTags([PLATFORM_TAG]))
        await waitFor(() => expect(vi.mocked(api).mock.calls.filter(([path]) => path.startsWith('/workflows/versions')).length).toBeGreaterThan(1))
      } else if (change === 'readOnly') view.rerender(<ConfirmProvider><WorkflowRolloutPanel readOnly /></ConfirmProvider>)
      else if (change === 'unmount') view.rerender(<ConfirmProvider><div>Another destination</div></ConfirmProvider>)
      else act(() => useWorkflowStore.setState(change === 'workflow' ? { currentWorkflowId: 'workflow-2' }
        : change === 'organization' ? { orgId: 'org-2' } : { userId: 'user-2' }))
      await act(async () => {
        fireEvent.click(within(screen.getByRole('alertdialog')).getByRole('button', { name: 'Return to baseline' }))
      })
      await act(async () => {})
      expect(vi.mocked(api).mock.calls.filter(([, options]) => options?.method === 'POST')).toHaveLength(0)
    },
  )

  it('ignores a completed write after the operator switches workflows', async () => {
    let finish: (value: unknown) => void = () => { throw new Error('not submitted') }
    const pending = new Promise(resolve => { finish = resolve })
    vi.mocked(api).mockImplementation(async (path, options) => {
      if (options?.method === 'POST') return pending
      if (path.startsWith('/workflows/versions')) return path.includes('workflow-2') ? [] : versions
      if (path.includes('/rollout/qualification')) return { required: false, qualification: null }
      return { rollout: null }
    })
    render(<WorkflowRolloutPanel />)
    await openPromote()
    const start = await screen.findByRole('button', { name: 'Start canary' })
    await waitFor(() => expect(start).toBeEnabled())
    fireEvent.click(start)
    act(() => useWorkflowStore.setState({ currentWorkflowId: 'workflow-2' }))
    await act(async () => finish({ rollout: activeRollout() }))
    expect(useWorkflowStore.getState().toasts).toHaveLength(0)
    expect(screen.queryByTestId('workflow-rollout-status')).not.toBeInTheDocument()
  })

  it('fails closed for a valid rollout belonging to another workflow', async () => {
    vi.mocked(api).mockImplementation(async path => {
      if (path.startsWith('/workflows/versions')) return versions
      if (path.includes('/rollout/qualification')) return { required: false, qualification: null }
      return { rollout: activeRollout({ workflowId: 'another-workflow' }) }
    })
    render(<WorkflowRolloutPanel />)
    await waitFor(() => expect(useWorkflowStore.getState().toasts).toHaveLength(1))
    expect(screen.queryByTestId('workflow-rollout-status')).not.toBeInTheDocument()
    expect(screen.queryByTestId('workflow-promote-open')).not.toBeInTheDocument()
  })

  it.each(['orgId', 'userId'] as const)('refetches the same workflow when %s changes and aborts the previous read owner', async field => {
    let unavailable = false
    vi.mocked(api).mockImplementation(async path => {
      if (unavailable) throw new Error('current context offline')
      if (path.startsWith('/workflows/versions')) return versions
      if (path.includes('/rollout/qualification')) return { required: false, qualification: null }
      return { rollout: null }
    })
    const view = render(<WorkflowRolloutPanel />)
    await openPromote()
    await waitFor(() => expect(screen.getByRole('button', { name: 'Start canary' })).toBeEnabled())
    const oldSignal = vi.mocked(api).mock.calls.find(([path]) => path.startsWith('/workflows/versions'))?.[1]?.signal
    unavailable = true
    act(() => useWorkflowStore.setState({ [field]: 'changed' }))
    expect(await screen.findByRole('alert')).toBeInTheDocument()
    expect(oldSignal?.aborted).toBe(true)
    expect(screen.queryByRole('button', { name: 'Start canary' })).not.toBeInTheDocument()
    expect(screen.queryByTestId('workflow-promote-open')).not.toBeInTheDocument()
    unavailable = false
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }))
    await openPromote()
    await waitFor(() => expect(screen.getByRole('button', { name: 'Start canary' })).toBeEnabled())
    const newSignal = vi.mocked(api).mock.calls.filter(([path]) => path.startsWith('/workflows/versions')).at(-1)?.[1]?.signal
    expect(newSignal).toBeInstanceOf(AbortSignal)
    view.unmount()
    expect(newSignal?.aborted).toBe(true)
  })

  it.each([
    { ...passedQualification(), qualification: { ...passedQualification().qualification, baselineVersionId: 'another-version' } },
    { required: false, qualification: { status: 'passed' } },
  ])('cannot start from mismatched or malformed qualification evidence: %j', async qualification => {
    vi.mocked(api).mockImplementation(async path => {
      if (path.startsWith('/workflows/versions')) return versions
      if (path.includes('/rollout/qualification')) return qualification
      return { rollout: null }
    })
    render(<WorkflowRolloutPanel />)
    await openPromote()
    await waitFor(() => expect(useWorkflowStore.getState().toasts).toHaveLength(1))
    expect(screen.getByRole('button', { name: 'Start canary' })).toBeDisabled()
    expect(screen.getByRole('button', { name: 'Retry' })).toBeInTheDocument()
  })

  it('does not let a late comparison qualify a newly selected baseline', async () => {
    let finish: (value: unknown) => void = () => { throw new Error('not submitted') }
    const pending = new Promise(resolve => { finish = resolve })
    vi.mocked(api).mockImplementation(async (path, options) => {
      if (path.startsWith('/workflows/versions')) return [{ ...versions[0], id: 'version-3', version: 3 }, ...versions]
      if (path.includes('/rollout/qualification')) return options?.method === 'POST' ? pending : { required: true, qualification: null }
      return { rollout: null }
    })
    render(<WorkflowRolloutPanel />)
    await openPromote()
    const compare = await screen.findByRole('button', { name: 'Run comparison' })
    await waitFor(() => expect(compare).toBeEnabled())
    fireEvent.click(compare)
    const signal = vi.mocked(api).mock.calls.find(([, options]) => options?.method === 'POST')?.[1]?.signal
    expect(signal).toBeInstanceOf(AbortSignal)
    fireEvent.change(screen.getByLabelText('Baseline version'), { target: { value: 'version-1' } })
    await waitFor(() => expect(screen.getByRole('button', { name: 'Run comparison' })).toBeEnabled())
    await act(async () => finish(passedQualification({ baselineVersionId: 'version-2', candidateVersionId: 'version-3' })))
    expect(signal?.aborted).toBe(true)
    expect(screen.getByRole('button', { name: 'Start canary' })).toBeDisabled()
    expect(screen.getByTestId('workflow-recovery-qualification')).not.toHaveTextContent('Passed')
    expect(useWorkflowStore.getState().toasts).toHaveLength(0)
  })

  it('does not fetch deployment state for an unsaved draft', () => {
    useWorkflowStore.setState({ currentWorkflowSaved: false }, false)

    const { container } = render(<WorkflowRolloutPanel />)

    expect(container).toBeEmptyDOMElement()
    expect(api).not.toHaveBeenCalled()
  })

  it('does not enable canary traffic from malformed version metadata', async () => {
    vi.mocked(api).mockImplementation(async path => {
      if (path.startsWith('/workflows/versions')) return versions.map(row => ({ ...row, workflowId: 'other' }))
      if (path.includes('/rollout/qualification')) return { required: false, qualification: null }
      return { rollout: null }
    })
    render(<WorkflowRolloutPanel />)
    await waitFor(() => expect(useWorkflowStore.getState().toasts).toHaveLength(1))
    expect(screen.queryByTestId('workflow-promote-open')).not.toBeInTheDocument()
    expect(vi.mocked(api).mock.calls.some(([, options]) => options?.method === 'POST')).toBe(false)
  })

  it('starts a bounded rollout from the previous version to latest', async () => {
    let rollout: ReturnType<typeof activeRollout> | null = null
    vi.mocked(api).mockImplementation(async (path, options) => {
      if (path.startsWith('/workflows/versions')) return versions
      if (path.includes('/rollout/qualification')) return { required: false, qualification: null }
      if (path === '/workflows/workflow-1/rollout' && options?.method === 'POST') {
        rollout = activeRollout()
        return { rollout }
      }
      if (path === '/workflows/workflow-1/rollout') return { rollout }
      throw new Error(`Unexpected API call: ${path}`)
    })

    render(<WorkflowRolloutPanel />)

    expect(await screen.findByTestId('workflow-promote-open')).toHaveTextContent('Promote v2…')
    const dialog = await openPromote()
    expect(within(dialog).getByRole('heading', { name: 'Promote v2' })).toBeInTheDocument()
    expect(within(dialog).getByTestId('workflow-promote-baseline')).toHaveValue('version-1')
    fireEvent.change(within(dialog).getByTestId('workflow-promote-trafficPercent'), { target: { value: '20' } })
    fireEvent.change(within(dialog).getByTestId('workflow-promote-minimumSampleSize'), { target: { value: '5' } })
    expect(within(dialog).getByTestId('workflow-promote-minimumSuccessRatePercent')).toHaveValue(90)
    const startButton = within(dialog).getByTestId('workflow-promote-start')
    await waitFor(() => expect(startButton).toBeEnabled())
    await act(async () => { fireEvent.click(startButton) })

    await waitFor(() => expect(vi.mocked(api).mock.calls.some(([, options]) => options?.method === 'POST')).toBe(true))
    const createOptions = vi.mocked(api).mock.calls.find(([, options]) => options?.method === 'POST')?.[1]
    expect(JSON.parse(String(createOptions?.body))).toEqual({
      baselineVersionId: 'version-1',
      canaryVersionId: 'version-2',
      trafficPercent: 20,
      minimumSampleSize: 5,
      minimumSuccessRatePercent: 90,
    })
    expect(await screen.findByText('20% to canary · v2')).toBeInTheDocument()
    expect(screen.queryByTestId('workflow-promote-dialog')).not.toBeInTheDocument()
    expect(screen.queryByTestId('workflow-promote-open')).not.toBeInTheDocument()

    // A later read where promotion is possible again must not reopen the finished dialog.
    rollout = null
    act(() => invalidateTags([PLATFORM_TAG]))
    expect(await screen.findByTestId('workflow-promote-open')).toBeInTheDocument()
    expect(screen.queryByTestId('workflow-promote-dialog')).not.toBeInTheDocument()
  })

  it('renders measured outcomes and guardrail for an active rollout', async () => {
    vi.mocked(api).mockImplementation(async path => {
      if (path.startsWith('/workflows/versions')) return versions
      if (path.includes('/rollout/qualification')) return { required: false, qualification: null }
      return { rollout: activeRollout() }
    })

    render(<WorkflowRolloutPanel />)

    expect(await screen.findByTestId('workflow-rollout-status')).toBeInTheDocument()
    expect(screen.getByText('80.0%')).toBeInTheDocument()
    expect(screen.getByText('≥ 90% / 5')).toBeInTheDocument()
    expect(screen.getByRole('progressbar')).toHaveValue(20)
  })

  it('returns traffic to baseline only after the accessible confirmation', async () => {
    let rollout = activeRollout()
    vi.mocked(api).mockImplementation(async (path, options) => {
      if (path.startsWith('/workflows/versions')) return versions
      if (path.includes('/rollout/qualification')) return { required: false, qualification: null }
      if (path.endsWith('/rollback') && options?.method === 'POST') {
        rollout = activeRollout({ status: 'rolled_back', endedAt: '2026-07-21T12:10:00.000Z' })
      }
      return { rollout }
    })

    await act(async () => {
      render(<ConfirmProvider><WorkflowRolloutPanel /></ConfirmProvider>)
    })

    const rollbackButton = await screen.findByRole('button', { name: 'Return to baseline' })
    await act(async () => { fireEvent.click(rollbackButton) })
    expect(screen.getByRole('alertdialog')).toHaveTextContent('In-flight runs are not interrupted.')
    await act(async () => {
      fireEvent.click(within(screen.getByRole('alertdialog')).getByRole('button', { name: 'Return to baseline' }))
    })

    await waitFor(() => expect(api).toHaveBeenCalledWith(
      '/workflows/workflow-1/rollout/rollout-1/rollback',
      expect.objectContaining({ method: 'POST' }),
    ))
    expect(await screen.findByText('Rolled back')).toBeInTheDocument()
    expect(screen.getByText('New production traffic is using the baseline version.')).toBeInTheDocument()
  })

  it('drops malformed API rows instead of rendering unsafe counters', async () => {
    vi.mocked(api).mockImplementation(async path => {
      if (path.startsWith('/workflows/versions')) return versions
      if (path.includes('/rollout/qualification')) return { required: false, qualification: null }
      return { rollout: { ...activeRollout(), canaryFailed: 1.5 } }
    })

    render(<WorkflowRolloutPanel />)

    expect(await screen.findByRole('alert')).toBeInTheDocument()
    expect(screen.queryByTestId('workflow-promote-open')).not.toBeInTheDocument()
    expect(screen.queryByTestId('workflow-rollout-status')).not.toBeInTheDocument()
  })

  it('blocks semantic canary traffic until the outcome dataset comparison passes', async () => {
    let rollout: ReturnType<typeof activeRollout> | null = null
    let qualification: QualificationPayload = {
      required: true,
      qualification: null,
    }
    vi.mocked(api).mockImplementation(async (path, options) => {
      if (path.startsWith('/workflows/versions')) return versions
      if (path.includes('/rollout/qualification') && options?.method === 'POST') {
        qualification = passedQualification()
        return qualification
      }
      if (path.includes('/rollout/qualification')) return qualification
      if (path === '/workflows/workflow-1/rollout' && options?.method === 'POST') {
        rollout = activeRollout()
        return { rollout }
      }
      if (path === '/workflows/workflow-1/rollout') return { rollout }
      throw new Error(`Unexpected API call: ${path}`)
    })

    render(<WorkflowRolloutPanel />)

    await openPromote()
    const comparison = await screen.findByTestId('workflow-recovery-qualification')
    expect(comparison).toHaveTextContent('Outcome dataset comparison')
    expect(screen.getByRole('button', { name: 'Start canary' })).toBeDisabled()
    await waitFor(() => expect(screen.getByRole('button', { name: 'Run comparison' })).toBeEnabled())
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'Run comparison' }))
    })

    // The mutation invalidates the parent and remounts the comparison panel.
    // Assert against the connected document, not a pre-mutation element.
    await waitFor(() => expect(screen.getByText('4/4')).toBeInTheDocument(), { timeout: 5_000 })
    await waitFor(() => expect(screen.getByTestId('workflow-recovery-qualification')).toHaveTextContent('Passed'), { timeout: 5_000 })
    expect(screen.getByRole('button', { name: 'Start canary' })).toBeEnabled()
    fireEvent.click(screen.getByRole('button', { name: 'Start canary' }))

    await waitFor(() => expect(rollout).not.toBeNull())
    const qualificationPost = vi.mocked(api).mock.calls.find(
      ([path, options]) => path.includes('/rollout/qualification') && options?.method === 'POST',
    )
    expect(JSON.parse(String(qualificationPost?.[1]?.body))).toEqual({
      baselineVersionId: 'version-1',
      candidateVersionId: 'version-2',
    })
  })

  it('explains bounded qualification failures without exposing evaluator internals', async () => {
    const qualification = passedQualification({
      status: 'failed',
      summary: qualificationSummary({
        status: 'failed',
        passedCandidateAssertions: 3,
        failedCandidateAssertions: 1,
        regressionCount: 1,
        coverageFailureCount: 1,
        failures: [{
          dataset: 'baseline',
          fixtureId: 'approved-payment',
          sourceNodeId: 'outcome',
          reason: 'detector_uncovered',
          actual: 'uncovered',
          expected: 'covered',
        }],
      }),
    })
    vi.mocked(api).mockImplementation(async path => {
      if (path.startsWith('/workflows/versions')) return versions
      if (path.includes('/rollout/qualification')) return qualification
      return { rollout: null }
    })

    render(<WorkflowRolloutPanel />)

    await openPromote()
    const comparison = await screen.findByTestId('workflow-recovery-qualification')
    await waitFor(() => expect(comparison).toHaveTextContent('Baseline · approved-payment · outcome'))
    expect(comparison).toHaveTextContent('The candidate no longer evaluates this source node.')
    expect(screen.getByRole('button', { name: 'Start canary' })).toBeDisabled()
  })
  it('shows the version compare for the chosen baseline and closes without writing', async () => {
    const node = (id: string) => ({ id, type: 'transform', config: {} })
    vi.mocked(api).mockImplementation(async path => {
      if (path.startsWith('/workflows/versions')) return [
        { ...versionRow, id: 'version-3', version: 3, dagJson: { nodes: [node('shape'), node('notify')], edges: [] } },
        { ...versionRow, id: 'version-2', version: 2, dagJson: { nodes: [node('shape')], edges: [] } },
        { ...versionRow, id: 'version-1', version: 1, dagJson: { nodes: [node('shape'), node('notify')], edges: [] } },
      ]
      if (path.includes('/rollout/qualification')) return { required: false, qualification: null }
      return { rollout: null }
    })
    render(<WorkflowRolloutPanel />)

    let dialog = await openPromote()
    expect(within(dialog).getByText('Baseline · v2')).toBeInTheDocument()
    expect(within(dialog).getByText('Canary · v3')).toBeInTheDocument()
    expect(within(dialog).getByText('notify')).toBeInTheDocument()
    fireEvent.change(within(dialog).getByTestId('workflow-promote-baseline'), { target: { value: 'version-1' } })
    expect(within(dialog).getByText('Baseline · v1')).toBeInTheDocument()
    expect(within(dialog).queryByText('notify')).not.toBeInTheDocument()
    fireEvent.click(within(dialog).getByTestId('workflow-promote-cancel'))
    expect(screen.queryByTestId('workflow-promote-dialog')).not.toBeInTheDocument()

    dialog = await openPromote()
    fireEvent.keyDown(dialog, { key: 'Escape' })
    await waitFor(() => expect(screen.queryByTestId('workflow-promote-dialog')).not.toBeInTheDocument())
    dialog = await openPromote()
    fireEvent.click(within(dialog).getByTestId('workflow-promote-close'))
    expect(screen.queryByTestId('workflow-promote-dialog')).not.toBeInTheDocument()
    expect(vi.mocked(api).mock.calls.some(([, options]) => options?.method === 'POST')).toBe(false)
  })

  it('keeps the comparison in the panel and offers no promotion when read-only', async () => {
    vi.mocked(api).mockImplementation(async path => {
      if (path.startsWith('/workflows/versions')) return versions
      if (path.includes('/rollout/qualification')) return { required: true, qualification: null }
      return { rollout: null }
    })
    render(<WorkflowRolloutPanel readOnly />)

    expect(await screen.findByTestId('workflow-recovery-qualification')).toBeInTheDocument()
    expect(screen.queryByTestId('workflow-promote-open')).not.toBeInTheDocument()
  })
  it.each([
    ['no rollout', null, versions, 'v2'],
    ['an active canary', activeRollout(), versions, 'v1'],
    ['a rolled-back canary', activeRollout({ status: 'rolled_back' }), versions, 'v1'],
    ['a promoted canary', activeRollout({ status: 'promoted' }), versions, 'v2'],
    ['a rollout behind a newer save', activeRollout({ status: 'rolled_back' }), [{ ...versions[0], id: 'version-3', version: 3 }, ...versions], 'v3'],
  ] as const)('shows the version in production with %s', async (_case, rollout, rows, production) => {
    vi.mocked(api).mockImplementation(async path => {
      if (path.startsWith('/workflows/versions')) return rows
      if (path.includes('/rollout/qualification')) return { required: false, qualification: null }
      return { rollout }
    })
    render(<WorkflowRolloutPanel readOnly />)

    const stage = await screen.findByTestId('workflow-stage')
    expect(stage).toHaveTextContent(`Latest savedv${rows[0].version}`)
    expect(stage).toHaveTextContent(`In production${production}`)
  })
  it('closes the dialog on a same-scope reload and does not reopen it after a failed load', async () => {
    let unavailable = false
    vi.mocked(api).mockImplementation(async path => {
      if (unavailable) throw new Error('offline')
      if (path.startsWith('/workflows/versions')) return versions
      if (path.includes('/rollout/qualification')) return { required: false, qualification: null }
      return { rollout: null }
    })
    render(<WorkflowRolloutPanel />)
    const reads = () => vi.mocked(api).mock.calls.filter(([path]) => path.startsWith('/workflows/versions')).length

    await openPromote()
    act(() => invalidateTags([PLATFORM_TAG]))
    await waitFor(() => expect(reads()).toBe(2))
    expect(await screen.findByTestId('workflow-promote-open')).toBeInTheDocument()
    expect(screen.queryByTestId('workflow-promote-dialog')).not.toBeInTheDocument()

    await openPromote()
    unavailable = true
    act(() => invalidateTags([PLATFORM_TAG]))
    expect(await screen.findByRole('alert')).toBeInTheDocument()
    unavailable = false
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }))
    expect(await screen.findByTestId('workflow-promote-open')).toBeInTheDocument()
    expect(screen.queryByTestId('workflow-promote-dialog')).not.toBeInTheDocument()
  })

  it('finishes and reports a start when the panel refreshes during the submit', async () => {
    let finish: (value: unknown) => void = () => { throw new Error('not submitted') }
    const pending = new Promise(resolve => { finish = resolve })
    vi.mocked(api).mockImplementation(async (path, options) => {
      if (options?.method === 'POST') return pending
      if (path.startsWith('/workflows/versions')) return versions
      if (path.includes('/rollout/qualification')) return { required: false, qualification: null }
      return { rollout: null }
    })
    render(<WorkflowRolloutPanel />)
    const dialog = await openPromote()
    const start = within(dialog).getByTestId('workflow-promote-start')
    await waitFor(() => expect(start).toBeEnabled())
    fireEvent.click(start)
    await waitFor(() => expect(dialog).toHaveFocus())
    const signal = vi.mocked(api).mock.calls.find(([, options]) => options?.method === 'POST')?.[1]?.signal
    act(() => invalidateTags([PLATFORM_TAG]))
    expect(signal?.aborted).toBe(false)
    await act(async () => finish({ rollout: activeRollout() }))
    await waitFor(() => expect(useWorkflowStore.getState().toasts.map(toast => toast.message)).toContain('Canary deployment started.'))
    await waitFor(() => expect(screen.getByTestId('workflow-stage')).toHaveFocus())
  })

  async function startWithSlowReload(when: 'during the submit' | 'after the start') {
    const submit = deferred<unknown>()
    let reload: Promise<void> | null = null
    const release = deferred()
    vi.mocked(api).mockImplementation(async (path, options) => {
      if (options?.method === 'POST') return submit.promise
      if (path.startsWith('/workflows/versions')) { await reload; return versions }
      if (path.includes('/rollout/qualification')) return { required: false, qualification: null }
      return { rollout: null }
    })
    render(<><button type="button">Elsewhere</button><WorkflowRolloutPanel /></>)
    const dialog = await openPromote()
    const start = within(dialog).getByTestId('workflow-promote-start')
    await waitFor(() => expect(start).toBeEnabled())
    fireEvent.click(start)
    await waitFor(() => expect(dialog).toHaveFocus())
    reload = release.promise
    if (when === 'during the submit') act(() => invalidateTags([PLATFORM_TAG]))
    await act(async () => submit.resolve({ rollout: activeRollout() }))
    // Without the refresh above, this is the reload the start itself requests.
    await waitFor(() => expect(screen.queryByTestId('workflow-stage')).not.toBeInTheDocument())
    return () => act(async () => release.resolve())
  }

  it.each(['during the submit', 'after the start'] as const)('focuses the stage once a slow reload %s finishes', async when => {
    const finishReload = await startWithSlowReload(when)
    await finishReload()
    await waitFor(() => expect(screen.getByTestId('workflow-stage')).toHaveFocus())
  })

  it('leaves focus where the user moved it while the stage was reloading', async () => {
    const finishReload = await startWithSlowReload('after the start')
    const elsewhere = screen.getByRole('button', { name: 'Elsewhere' })
    elsewhere.focus()
    await finishReload()
    expect(await screen.findByTestId('workflow-stage')).toBeInTheDocument()
    expect(elsewhere).toHaveFocus()
  })

  it('reads the whole rollout window so an older baseline still resolves', async () => {
    const many = Array.from({ length: 80 }, (_, index) => ({ ...versionRow, id: `version-${80 - index}`, version: 80 - index }))
    vi.mocked(api).mockImplementation(async path => {
      if (path.startsWith('/workflows/versions')) return path.includes('limit=200') ? many : many.slice(0, 50)
      if (path.includes('/rollout/qualification')) return { required: false, qualification: null }
      return { rollout: activeRollout({ baselineVersionId: 'version-5', canaryVersionId: 'version-80' }) }
    })
    render(<WorkflowRolloutPanel readOnly />)

    const stage = await screen.findByTestId('workflow-stage')
    expect(stage).toHaveTextContent('In productionv5')
  })

  it('blocks promotion below threshold until force-promote and reason are provided', async () => {
    let rollout = activeRollout({ canarySucceeded: 2, canaryFailed: 0 })
    vi.mocked(api).mockImplementation(async (path, options) => {
      if (path.startsWith('/workflows/versions')) return versions
      if (path.includes('/rollout/qualification')) return { required: false, qualification: null }
      if (path.endsWith('/promote') && options?.method === 'POST') {
        const body = JSON.parse(String(options.body)) as { force?: boolean; reason?: string }
        rollout = activeRollout({
          status: 'promoted',
          canarySucceeded: 2,
          canaryFailed: 0,
          decisionReason: body.reason ?? null,
          endedAt: '2026-07-21T12:10:00.000Z',
        })
      }
      return { rollout }
    })

    render(<ConfirmProvider><WorkflowRolloutPanel /></ConfirmProvider>)

    const gate = await screen.findByTestId('workflow-rollout-gate')
    expect(gate).toHaveTextContent('Below threshold: 2/5, 100.0% (≥ 90%).')
    const promoteButton = screen.getByRole('button', { name: 'Promote canary' })
    expect(promoteButton).toBeDisabled()

    fireEvent.click(screen.getByRole('checkbox', { name: 'Force promote' }))
    const forceButton = screen.getByRole('button', { name: 'Force promote' })
    expect(forceButton).toBeDisabled()

    const reasonInput = screen.getByLabelText('Reason')
    fireEvent.change(reasonInput, { target: { value: '   ' } })
    expect(forceButton).toBeDisabled()

    fireEvent.change(reasonInput, { target: { value: 'Urgent security hotfix' } })
    expect(forceButton).toBeEnabled()

    await act(async () => { fireEvent.click(forceButton) })
    const dialog = screen.getByRole('alertdialog')
    expect(dialog).toHaveTextContent('Force promote')
    await act(async () => {
      fireEvent.click(within(dialog).getByRole('button', { name: 'Force promote' }))
    })

    const promoteCall = vi.mocked(api).mock.calls.find(
      ([path, options]) => path.endsWith('/promote') && options?.method === 'POST',
    )
    expect(JSON.parse(String(promoteCall?.[1]?.body))).toEqual({
      force: true,
      reason: 'Urgent security hotfix',
    })
    expect(await screen.findByText('Reason: Urgent security hotfix')).toBeInTheDocument()
  })

  it('keeps a half-written forced decision across a background refresh', async () => {
    vi.mocked(api).mockImplementation(async path => {
      if (path.startsWith('/workflows/versions')) return versions
      if (path.includes('/rollout/qualification')) return { required: false, qualification: null }
      return { rollout: activeRollout({ canarySucceeded: 2, canaryFailed: 0 }) }
    })
    render(<ConfirmProvider><WorkflowRolloutPanel /></ConfirmProvider>)
    fireEvent.click(await screen.findByRole('checkbox', { name: 'Force promote' }))
    fireEvent.change(screen.getByLabelText('Reason'), { target: { value: 'Urgent security hotfix' } })

    await act(async () => { invalidateTags([PLATFORM_TAG]) })

    expect(await screen.findByRole('checkbox', { name: 'Force promote' })).toBeChecked()
    expect(screen.getByLabelText('Reason')).toHaveValue('Urgent security hotfix')
  })

  it.each([
    { force: true, body: { reason: 'Error budget spike' } },
    { force: false, body: {} },
  ])('sends a rollback reason only while its field is visible (force $force)', async ({ force, body }) => {
    vi.mocked(api).mockImplementation(async path => {
      if (path.startsWith('/workflows/versions')) return versions
      if (path.includes('/rollout/qualification')) return { required: false, qualification: null }
      return { rollout: activeRollout({ canarySucceeded: 2, canaryFailed: 0 }) }
    })
    render(<ConfirmProvider><WorkflowRolloutPanel /></ConfirmProvider>)
    const toggle = await screen.findByRole('checkbox', { name: 'Force promote' })
    fireEvent.click(toggle)
    fireEvent.change(screen.getByLabelText('Reason'), { target: { value: 'Error budget spike' } })
    if (!force) fireEvent.click(toggle)

    await act(async () => { fireEvent.click(screen.getByRole('button', { name: 'Return to baseline' })) })
    await act(async () => {
      fireEvent.click(within(screen.getByRole('alertdialog')).getByRole('button', { name: 'Return to baseline' }))
    })

    const call = vi.mocked(api).mock.calls.find(([path]) => path.endsWith('/rollback'))
    expect(JSON.parse(String(call?.[1]?.body))).toEqual(body)
  })

  it('reloads the rollout when the server refuses a decision made on old numbers', async () => {
    let refused = false
    vi.mocked(api).mockImplementation(async (path, options) => {
      if (path.startsWith('/workflows/versions')) return versions
      if (path.includes('/rollout/qualification')) return { required: false, qualification: null }
      if (options?.method === 'POST') {
        refused = true
        throw Object.assign(new Error('below threshold'), { code: 'rollout_evidence_insufficient' })
      }
      return { rollout: refused ? activeRollout({ canarySucceeded: 5, canaryFailed: 4 }) : activeRollout({ canarySucceeded: 5, canaryFailed: 0 }) }
    })
    render(<ConfirmProvider><WorkflowRolloutPanel /></ConfirmProvider>)
    const promote = await screen.findByRole('button', { name: 'Promote canary' })
    await act(async () => { fireEvent.click(promote) })
    await act(async () => {
      fireEvent.click(within(screen.getByRole('alertdialog')).getByRole('button', { name: 'Promote canary' }))
    })

    expect(await screen.findByTestId('workflow-rollout-gate')).toHaveTextContent('Below threshold: 9/5')
  })

  it('shows rate-gap notice when sample size is met but success rate is below floor', async () => {
    vi.mocked(api).mockImplementation(async path => {
      if (path.startsWith('/workflows/versions')) return versions
      if (path.includes('/rollout/qualification')) return { required: false, qualification: null }
      return { rollout: activeRollout({ canarySucceeded: 4, canaryFailed: 1 }) }
    })

    render(<ConfirmProvider><WorkflowRolloutPanel /></ConfirmProvider>)

    const gate = await screen.findByTestId('workflow-rollout-gate')
    expect(gate).toHaveTextContent('Below threshold: 5/5, 80.0% (≥ 90%).')
    expect(screen.getByRole('button', { name: 'Promote canary' })).toBeDisabled()
  })

  it('allows normal promotion with an optional reason once thresholds are met', async () => {
    let rollout = activeRollout({ canarySucceeded: 5, canaryFailed: 0 })
    vi.mocked(api).mockImplementation(async (path, options) => {
      if (path.startsWith('/workflows/versions')) return versions
      if (path.includes('/rollout/qualification')) return { required: false, qualification: null }
      if (path.endsWith('/promote') && options?.method === 'POST') {
        const body = JSON.parse(String(options.body)) as { reason?: string }
        rollout = activeRollout({
          status: 'promoted',
          canarySucceeded: 5,
          canaryFailed: 0,
          decisionReason: body.reason ?? null,
          endedAt: '2026-07-21T12:10:00.000Z',
        })
      }
      return { rollout }
    })

    render(<ConfirmProvider><WorkflowRolloutPanel /></ConfirmProvider>)

    const promoteButton = await screen.findByRole('button', { name: 'Promote canary' })
    expect(screen.queryByTestId('workflow-rollout-gate')).not.toBeInTheDocument()
    expect(promoteButton).toBeEnabled()

    fireEvent.change(screen.getByLabelText('Reason (Optional)'), { target: { value: 'All 5 runs healthy' } })
    await act(async () => { fireEvent.click(promoteButton) })
    await act(async () => {
      fireEvent.click(within(screen.getByRole('alertdialog')).getByRole('button', { name: 'Promote canary' }))
    })

    const promoteCall = vi.mocked(api).mock.calls.find(
      ([path, options]) => path.endsWith('/promote') && options?.method === 'POST',
    )
    expect(JSON.parse(String(promoteCall?.[1]?.body))).toEqual({
      reason: 'All 5 runs healthy',
    })
    expect(await screen.findByText('Reason: All 5 runs healthy')).toBeInTheDocument()
  })
})
