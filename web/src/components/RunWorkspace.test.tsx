/**
 * Regression coverage for the run sheet's tabs.
 *
 * The heavy child projections are mocked so these tests own only view
 * selection, run-identity reset, counts, and the page's decision keys.
 */

import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import type { ReactNode } from 'react'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import { RunWorkspace, type RunWorkspaceProps } from './RunWorkspace'

const decided = vi.hoisted(() => vi.fn())

vi.mock('./RunsPanel', () => ({
  RunExplainChat: ({ runId }: { runId: string }) => <textarea data-testid="ask-projection" defaultValue={runId} />,
  RerunStepDialog: () => null,
  RunsPanel: ({ renderSheet, runNodes }: {
    renderSheet: (parts: { header: ReactNode; overview: ReactNode; decision: ReactNode }) => ReactNode
    runNodes: Array<{ status: string }>
  }) => (
    renderSheet({
      header: <div data-testid="sheet-header-projection" />,
      overview: <div data-testid="overview-projection" />,
      decision: runNodes.some(node => node.status === 'waiting') ? (
        <section tabIndex={-1} className="we-run-decision" data-testid="waiting-steps">
          <button type="button" aria-keyshortcuts="a" onClick={() => decided('approve')}>Approve</button>
          <button type="button" aria-keyshortcuts="d" onClick={() => decided('deny')}>Deny</button>
        </section>
      ) : null,
    })
  ),
}))

vi.mock('./ReasoningPanel', () => ({
  ReasoningPanel: () => <div data-testid="events-projection">Events projection</div>,
}))

vi.mock('./RunStepsTable', () => ({
  RunStepsTable: ({ events, RerunDialog }: { events: unknown[]; RerunDialog?: unknown }) => (
    <div data-testid="steps-projection" data-can-rerun={Boolean(RerunDialog)}>{events.length}</div>
  ),
}))

vi.mock('./RunActorLanes', () => ({
  RunActorLanes: ({ runId, onOpenDecision }: { runId: string; onOpenDecision: () => void }) => (
    <button type="button" data-testid="timeline-projection" onClick={onOpenDecision}>{runId}</button>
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
}

function workspaceProps(overrides: Partial<RunWorkspaceProps> = {}): RunWorkspaceProps {
  return {
    ...handlers,
    runs: [],
    workflows: [],
    usage: {},
    runNodes: [{ nodeId: 'fetch', status: 'succeeded' }],
    runEvents: [
      { id: 'event-1', type: 'run.started' },
      { id: 'event-2', type: 'multi_agent.planned', nodeId: 'plan' },
      { id: 'event-3', type: 'multi_agent.completed', nodeId: 'plan' },
      { id: 'event-4', type: 'agent.tool.started', nodeId: 'think' },
    ],
    activeRunId: 'run-1',
    ...overrides,
  }
}

describe('<RunWorkspace />', () => {
  beforeEach(() => {
    for (const handler of Object.values(handlers)) handler.mockClear()
    decided.mockClear()
  })

  it('starts on Overview and exposes counts through accessible tab names', () => {
    render(<RunWorkspace {...workspaceProps()} />)

    expect(screen.getByTestId('sheet-header-projection')).toBeInTheDocument()
    expect(screen.getByTestId('overview-projection')).toBeInTheDocument()
    expect(screen.getByRole('tab', { name: 'Overview' })).toHaveAttribute('aria-selected', 'true')
    expect(screen.getByRole('tab', { name: 'Timeline' })).toBeInTheDocument()
    expect(screen.getByRole('tab', { name: 'Steps, 3 steps' })).toHaveTextContent('3')
    expect(screen.getByRole('tab', { name: 'Events, 4 events' })).toHaveTextContent('4')
    expect(screen.getByRole('tab', { name: 'Ask' })).toBeInTheDocument()
    expect(screen.queryByRole('tab', { name: /Agents/ })).not.toBeInTheDocument()
  })

  it('offers rerun from a step only to someone who can start runs', async () => {
    const { unmount } = render(<RunWorkspace {...workspaceProps()} />)
    fireEvent.click(screen.getByTestId('run-workspace-tab-steps'))
    expect(await screen.findByTestId('steps-projection')).toHaveAttribute('data-can-rerun', 'true')
    unmount()

    render(<RunWorkspace {...workspaceProps({ canStartRuns: false })} />)
    fireEvent.click(screen.getByTestId('run-workspace-tab-steps'))
    expect(await screen.findByTestId('steps-projection')).toHaveAttribute('data-can-rerun', 'false')
  })

  it('keeps the sheet header on every tab', async () => {
    render(<RunWorkspace {...workspaceProps()} />)

    fireEvent.click(screen.getByTestId('run-workspace-tab-timeline'))
    expect(await screen.findByTestId('timeline-projection')).toHaveTextContent('run-1')
    expect(screen.queryByTestId('overview-projection')).not.toBeInTheDocument()
    expect(screen.getByTestId('sheet-header-projection')).toBeInTheDocument()

    fireEvent.click(screen.getByTestId('run-workspace-tab-steps'))
    expect(await screen.findByTestId('steps-projection')).toHaveTextContent('4')

    fireEvent.click(screen.getByTestId('run-workspace-tab-events'))
    expect(await screen.findByTestId('events-projection')).toBeInTheDocument()
    expect(screen.queryByTestId('steps-projection')).not.toBeInTheDocument()

    fireEvent.click(screen.getByTestId('run-workspace-tab-ask'))
    expect(await screen.findByTestId('ask-projection')).toBeVisible()
  })

  it('decides with A and D only while focus is inside the page and outside a field', async () => {
    vi.useFakeTimers({ toFake: ['Date'] })
    const view = render(
      <>
        <input data-testid="outside" />
        <RunWorkspace {...workspaceProps({ runNodes: [{ nodeId: 'refund', status: 'waiting' }] })} />
      </>,
    )
    const tab = screen.getByRole('tab', { name: 'Overview' })
    // A run that just appeared is not decided by a key pressed for the one before it.
    fireEvent.keyDown(tab, { key: 'a' })
    expect(decided).not.toHaveBeenCalled()
    vi.setSystemTime(Date.now() + 1_000)

    fireEvent.keyDown(screen.getByTestId('outside'), { key: 'a' })
    expect(decided).not.toHaveBeenCalled()

    fireEvent.keyDown(tab, { key: 'a', metaKey: true })
    fireEvent.keyDown(tab, { key: 'd', repeat: true })
    expect(decided).not.toHaveBeenCalled()
    fireEvent.keyDown(tab, { key: 'A' })
    expect(decided).toHaveBeenLastCalledWith('approve')
    fireEvent.keyDown(tab, { key: 'd' })
    expect(decided).toHaveBeenLastCalledWith('deny')

    fireEvent.click(screen.getByTestId('run-workspace-tab-ask'))
    fireEvent.keyDown(await screen.findByTestId('ask-projection'), { key: 'a' })
    expect(decided).toHaveBeenCalledTimes(2)

    view.rerender(
      <>
        <input data-testid="outside" />
        <RunWorkspace {...workspaceProps({ activeRunId: 'run-2', runNodes: [{ nodeId: 'refund', status: 'waiting' }] })} />
      </>,
    )
    fireEvent.keyDown(screen.getByRole('tab', { name: 'Overview' }), { key: 'a' })
    expect(decided).toHaveBeenCalledTimes(2)
    vi.useRealTimers()
  })

  it('takes focus from the page around it, so the decision keys work at once', () => {
    const page = document.createElement('div')
    page.tabIndex = -1
    document.body.append(page)
    page.focus()
    render(<RunWorkspace {...workspaceProps()} />, { container: page })
    expect(screen.getByTestId('run-workspace')).toHaveFocus()
    page.remove()
  })

  it('sends the wait pill to the decision on Overview', async () => {
    render(<RunWorkspace {...workspaceProps()} />)
    fireEvent.click(screen.getByTestId('run-workspace-tab-timeline'))
    fireEvent.click(await screen.findByTestId('timeline-projection'))
    expect(screen.getByRole('tab', { name: 'Overview' })).toHaveAttribute('aria-selected', 'true')
    expect(screen.getByTestId('overview-projection')).toBeInTheDocument()
  })

  it('moves focus from the wait pill to the decision beside the tabs', async () => {
    Element.prototype.scrollIntoView = vi.fn()
    render(<RunWorkspace {...workspaceProps({ runNodes: [{ nodeId: 'refund', status: 'waiting' }] })} />)
    fireEvent.click(screen.getByTestId('run-workspace-tab-timeline'))
    fireEvent.click(await screen.findByTestId('timeline-projection'))
    expect(screen.getByTestId('waiting-steps')).toHaveFocus()
    expect(screen.getByRole('tab', { name: 'Timeline' })).toHaveAttribute('aria-selected', 'true')
  })

  it('keeps the Ask conversation across tabs and drops it with the run', async () => {
    const props = workspaceProps()
    const { rerender } = render(<RunWorkspace {...props} />)
    expect(screen.queryByTestId('ask-projection')).not.toBeInTheDocument()

    fireEvent.click(screen.getByTestId('run-workspace-tab-ask'))
    const conversation = await screen.findByTestId('ask-projection')

    fireEvent.click(screen.getByTestId('run-workspace-tab-events'))
    expect(await screen.findByTestId('events-projection')).toBeInTheDocument()
    expect(screen.getByTestId('ask-projection')).toBe(conversation)
    expect(conversation).not.toBeVisible()

    rerender(<RunWorkspace {...props} activeRunId="run-2" />)
    await waitFor(() => expect(screen.queryByTestId('ask-projection')).not.toBeInTheDocument())
  })

  it('resets synchronously to Overview when the active run identity changes', async () => {
    const props = workspaceProps()
    const { rerender } = render(<RunWorkspace {...props} />)
    fireEvent.click(screen.getByTestId('run-workspace-tab-timeline'))
    expect(await screen.findByTestId('timeline-projection')).toBeInTheDocument()

    rerender(<RunWorkspace {...props} activeRunId="run-2" />)

    expect(screen.getByTestId('overview-projection')).toBeInTheDocument()
    expect(screen.getByRole('tab', { name: 'Overview' })).toHaveAttribute('aria-selected', 'true')
    await waitFor(() => expect(screen.queryByTestId('timeline-projection')).not.toBeInTheDocument())
  })

  it('disables run-bound views when no run is active', () => {
    render(<RunWorkspace {...workspaceProps({ activeRunId: null })} />)

    for (const tab of ['timeline', 'steps', 'events', 'ask']) {
      expect(screen.getByTestId(`run-workspace-tab-${tab}`)).toBeDisabled()
    }
    expect(screen.getByTestId('overview-projection')).toBeInTheDocument()
  })
})
