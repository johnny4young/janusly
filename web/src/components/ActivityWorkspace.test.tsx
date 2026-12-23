import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import { readDeadLetterDetail } from '../lib/dead-letter-contract'
import type { ActivityWorkspaceProps } from './ActivityWorkspace'
import { ActivityWorkspace } from './ActivityWorkspace'
import type { DeadLetter } from './DeadLettersPanel'
import { requestRecoveryQueueFocus } from './recovery-queue-focus-bus'

vi.mock('../lib/dead-letter-contract', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../lib/dead-letter-contract')>()),
  readDeadLetterDetail: vi.fn(),
}))

vi.mock('./RunWorkspace', () => ({
  RunWorkspace: ({ runsPanelVariant }: { runsPanelVariant?: string }) => (
    <div data-testid="run-detail-projection">{runsPanelVariant ?? 'standalone'}</div>
  ),
}))

vi.mock('./ActivityRecoveryDetail', () => ({
  ActivityRecoveryDetail: ({ deadLetter }: { deadLetter: DeadLetter }) => (
    <div data-testid="recovery-detail-projection">{deadLetter.nodeId}</div>
  ),
}))

const handlers = {
  onOpenRun: vi.fn(),
  onRefreshPlatform: vi.fn(),
  onApproveNode: vi.fn(),
  onSubmitHumanForm: vi.fn(),
  onReplayNode: vi.fn(),
  onRedriveNode: vi.fn(),
  onCancelActiveRun: vi.fn(),
  onReplayDeadLetter: vi.fn(),
  onResolveDeadLetter: vi.fn(),
  onSelectRecovery: vi.fn(),
  onClearActiveRun: vi.fn(),
  onOpenRecoveryTools: vi.fn(),
}

const deadLetter: DeadLetter = {
  id: 'dead-letter-1',
  runId: 'run-failed',
  nodeId: 'notify_finance',
  nodeType: 'approval',
  workflowName: 'Invoice recovery',
  attempt: 1,
  status: 'open',
  createdAt: '2026-07-28T12:00:00.000Z',
  errorJson: { message: 'Approval timed out' },
}

function offListDetail(id: string): Awaited<ReturnType<typeof readDeadLetterDetail>> {
  return {
    id, orgId: 'org-1', runId: 'run-failed', nodeId: `node-${id}`,
    attempt: 1, status: 'open', workflowJson: {}, nodeJson: {}, errorJson: {},
    createdAt: null, replayedAt: null, replayClaimedAt: null,
    suspectVersion: null, drill: null, drillOutcome: null, loopProgress: null,
  }
}

function props(
  overrides: Partial<ActivityWorkspaceProps> = {},
): ActivityWorkspaceProps {
  return {
    ...handlers,
    runs: [
      {
        id: 'run-live',
        workflowId: 'workflow-1',
        workflowName: 'Invoice recovery',
        status: 'running',
        createdAt: '2026-07-28T11:00:00.000Z',
      },
      {
        id: 'run-waiting',
        workflowId: 'workflow-1',
        workflowName: 'Invoice recovery',
        status: 'running',
        hasWaitingNodes: true,
        createdAt: '2026-07-28T10:00:00.000Z',
      },
    ],
    workflows: [{ id: 'workflow-1', orgId: 'org-1', name: 'Invoice recovery' }],
    deadLetters: [deadLetter],
    usage: {},
    runNodes: [],
    runEvents: [],
    activeRunId: null,
    ...overrides,
  }
}

describe('<ActivityWorkspace />', () => {
  beforeEach(() => {
    window.sessionStorage.clear()
    for (const handler of Object.values(handlers)) handler.mockClear()
    vi.mocked(readDeadLetterDetail).mockReset()
  })

  it('shows the unified inventory before any run or recovery tools', () => {
    render(<ActivityWorkspace {...props()} />)

    expect(screen.getByRole('heading', { name: 'Activity' })).toBeInTheDocument()
    expect(screen.getByTestId('activity-feed-list')).toBeVisible()
    const table = screen.getByRole('table', { name: 'Chronological activity' })
    expect(table).toHaveAttribute('aria-rowcount', '4')
    expect(within(table).getAllByRole('columnheader').map(cell => cell.textContent)).toEqual([
      'Kind', 'Workflow', 'Step', 'Status', 'Time', 'Run', 'Next action',
    ])
    expect(within(table).getAllByRole('row')).toHaveLength(4)
    expect(screen.queryByTestId('activity-detail')).not.toBeInTheDocument()
    expect(screen.queryByText('Ask Janusly')).not.toBeInTheDocument()
  })

  it('filters needs-action work and gives each row a clear next action', () => {
    render(<ActivityWorkspace {...props()} />)

    fireEvent.click(screen.getByTestId('activity-filter-needs_action'))

    expect(screen.getByTestId('activity-row-recovery:dead-letter-1')).toHaveTextContent('Recover this step')
    expect(screen.getByTestId('activity-row-run:run-waiting')).toHaveTextContent('Review waiting step')
    expect(screen.getByTestId('activity-row-run:run-waiting')).toHaveTextContent('Needs action')
    expect(screen.queryByTestId('activity-row-run:run-live')).not.toBeInTheDocument()
  })

  it('groups a recovery under its run and keeps its workflow name in the row', () => {
    const runs = [{
      id: 'run-failed',
      workflowId: 'workflow-1',
      workflowName: 'Invoice recovery',
      status: 'failed',
      createdAt: '2026-07-28T12:00:00.000Z',
    }]
    render(<ActivityWorkspace {...props({ runs })} />)

    const runRow = screen.getByTestId('activity-row-run:run-failed')
    const recoveryRow = screen.getByTestId('activity-row-recovery:dead-letter-1')
    expect(runRow.nextElementSibling).toBe(recoveryRow)
    expect(runRow).toHaveAttribute('aria-rowindex', '2')
    expect(recoveryRow).toHaveAttribute('aria-rowindex', '3')
    expect(recoveryRow).toHaveAttribute('data-nested', 'true')
    expect(recoveryRow.querySelector('.we-activity-cell-workflow')).toHaveTextContent('Invoice recovery')
    expect(recoveryRow.querySelector('.we-activity-cell-workflow strong')).toBeNull()
    expect(recoveryRow).toHaveTextContent('notify_finance')
    expect(screen.getByTestId('activity-open-recovery:dead-letter-1')).toHaveAccessibleName(
      expect.stringContaining('Invoice recovery'),
    )

    fireEvent.click(screen.getByTestId('activity-filter-needs_action'))
    const standalone = screen.getByTestId('activity-row-recovery:dead-letter-1')
    expect(standalone).not.toHaveAttribute('data-nested')
    expect(standalone).toHaveTextContent('Invoice recovery')
  })

  it('keeps every truncated field reachable from a compact row', () => {
    render(<ActivityWorkspace {...props()} />)

    const details = screen.getByTestId('activity-open-recovery:dead-letter-1').title
    expect(details).toContain('run-failed')
    expect(details).toContain('notify_finance · Ask approval')
    expect(details).toContain('Needs action')
    expect(details).toContain('Recover this step')
    expect(details).toContain('2026')
    expect(screen.getByTestId('activity-row-run:run-live')).toHaveTextContent('run-live…')
  })

  it('refreshes the shared platform projection on demand', () => {
    render(<ActivityWorkspace {...props()} />)

    fireEvent.click(screen.getByTestId('activity-refresh'))

    expect(handlers.onRefreshPlatform).toHaveBeenCalledOnce()
  })

  it('waits on the run the URL names instead of showing the previous run', async () => {
    window.history.replaceState(null, '', '/#/runs/run-waiting')
    const view = render(<ActivityWorkspace {...props({ activeRunId: 'run-live' })} />)
    expect(screen.getByTestId('run-page')).toHaveTextContent('Loading')
    expect(screen.queryByTestId('run-detail-projection')).not.toBeInTheDocument()

    window.history.replaceState(null, '', '/#/runs/run-live')
    view.rerender(<ActivityWorkspace {...props({ activeRunId: 'run-live' })} />)
    act(() => { window.dispatchEvent(new PopStateEvent('popstate')) })
    expect(await screen.findByTestId('run-detail-projection')).toBeInTheDocument()
    window.history.replaceState(null, '', '/')
  })

  it('opens detailed history without touching the run selection', async () => {
    render(<ActivityWorkspace {...props()} />)

    fireEvent.click(screen.getByTestId('activity-open-run-history'))

    expect(await screen.findByTestId('activity-run-history')).toBeVisible()
    expect(handlers.onClearActiveRun).not.toHaveBeenCalled()
  })

  it('opens a run as its own page in place of the list, and a recovery beside the list', async () => {
    const view = render(<ActivityWorkspace {...props()} />)

    fireEvent.click(screen.getByTestId('activity-open-run:run-live'))
    expect(handlers.onOpenRun).toHaveBeenCalledWith('run-live')
    expect(screen.getByTestId('run-page')).toHaveTextContent('Loading')
    expect(screen.queryByTestId('activity-feed-list')).not.toBeInTheDocument()

    view.rerender(<ActivityWorkspace {...props({ activeRunId: 'run-live' })} />)
    expect(await screen.findByTestId('run-detail-projection')).toHaveTextContent('activity-detail')
    expect(screen.getByTestId('run-page')).toHaveFocus()
    expect(screen.queryByTestId('activity-feed-list')).not.toBeInTheDocument()
    expect(screen.queryByTestId('activity-detail')).not.toBeInTheDocument()

    view.rerender(<ActivityWorkspace {...props({ activeRecoveryId: 'dead-letter-1' })} />)
    expect(await screen.findByTestId('recovery-detail-projection')).toHaveTextContent('notify_finance')
    expect(screen.getByTestId('activity-feed-list')).toBeVisible()
    expect(screen.queryByTestId('run-page')).not.toBeInTheDocument()

    fireEvent.click(screen.getByTestId('activity-open-recovery:dead-letter-1'))
    expect(handlers.onSelectRecovery).toHaveBeenCalledWith('dead-letter-1')
    expect(handlers.onClearActiveRun).toHaveBeenCalled()
  })

  it('adopts a recovery attention handoff into the needs-action filter', async () => {
    requestRecoveryQueueFocus()
    render(<ActivityWorkspace {...props()} />)

    await waitFor(() => expect(screen.getByTestId('activity-filter-needs_action')).toHaveAttribute('aria-pressed', 'true'))
    expect(screen.getByTestId('activity-row-recovery:dead-letter-1')).toBeVisible()
    expect(screen.getByTestId('activity-row-run:run-waiting')).toBeVisible()
    expect(screen.queryByTestId('activity-row-run:run-live')).not.toBeInTheDocument()
    await waitFor(() => expect(document.activeElement).toBe(
      screen.getByRole('heading', { name: 'Recent activity' }),
    ))
  })

  it('reads off-list recovery evidence once per selected ID and aborts the previous selection', async () => {
    vi.mocked(readDeadLetterDetail).mockImplementation(() => new Promise(() => {}))
    const initial = props({ activeRecoveryId: 'off-list-1' })
    const view = render(<ActivityWorkspace {...initial} />)

    await waitFor(() => expect(readDeadLetterDetail).toHaveBeenCalledTimes(1))
    const firstSignal = vi.mocked(readDeadLetterDetail).mock.calls[0]![1]
    expect(firstSignal?.aborted).toBe(false)

    view.rerender(<ActivityWorkspace {...initial} />)
    fireEvent.click(screen.getByTestId('activity-filter-failed'))
    expect(readDeadLetterDetail).toHaveBeenCalledTimes(1)
    expect(firstSignal?.aborted).toBe(false)

    view.rerender(<ActivityWorkspace {...initial} activeRecoveryId="off-list-2" />)
    await waitFor(() => expect(readDeadLetterDetail).toHaveBeenCalledTimes(2))
    expect(firstSignal?.aborted).toBe(true)
    expect(vi.mocked(readDeadLetterDetail).mock.calls[1]![0]).toBe('off-list-2')

    const secondSignal = vi.mocked(readDeadLetterDetail).mock.calls[1]![1]
    view.rerender(<ActivityWorkspace {...initial} activeRecoveryId="off-list-2" canReadDeadLetters={false} />)
    expect(secondSignal?.aborted).toBe(true)
    expect(readDeadLetterDetail).toHaveBeenCalledTimes(2)
  })

  it('does not display a previous off-list recovery while a new selection loads', async () => {
    vi.mocked(readDeadLetterDetail)
      .mockResolvedValueOnce(offListDetail('off-list-1'))
      .mockImplementationOnce(() => new Promise(() => {}))
    const initial = props({ activeRecoveryId: 'off-list-1' })
    const view = render(<ActivityWorkspace {...initial} />)
    expect(await screen.findByTestId('recovery-detail-projection')).toHaveTextContent('node-off-list-1')

    view.rerender(<ActivityWorkspace {...initial} canReadDeadLetters={false} />)
    expect(screen.queryByTestId('recovery-detail-projection')).not.toBeInTheDocument()

    view.rerender(<ActivityWorkspace {...initial} activeRecoveryId="off-list-2" />)
    expect(screen.queryByTestId('recovery-detail-projection')).not.toBeInTheDocument()
    expect(screen.getByTestId('activity-detail')).toHaveTextContent('Loading')
    expect(readDeadLetterDetail).toHaveBeenCalledTimes(2)
  })

  it('does not read off-list recovery evidence without read permission', () => {
    render(<ActivityWorkspace {...props({
      activeRecoveryId: 'off-list-1',
      canReadDeadLetters: false,
    })} />)

    expect(readDeadLetterDetail).not.toHaveBeenCalled()
  })
})
