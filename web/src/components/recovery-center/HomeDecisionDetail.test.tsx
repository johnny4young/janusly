import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { api } from '../../api'
import { initI18n } from '../../i18n'
import type { NeedsYouItem } from '../../lib/api-types.generated'
import { useWorkflowStore } from '../../store'
import { inboxItems } from '../../test/needs-you-fixture'
import { useDecisionKeys } from '../../lib/decision-keys'
import { HomeDecisionDetail, type HomeDecisionDetailProps } from './HomeDecisionDetail'

vi.mock('../../api', async () => {
  const { contractApiOver } = await import('../../test/contract-api-mock')
  const api = vi.fn()
  return { api, contractApi: contractApiOver(api) }
})

const now = Date.parse('2026-11-30T10:04:24Z')
const person = (id: string, name: string | null = null) => ({ kind: 'person' as const, id, name })

function item(kind: NeedsYouItem['kind']): NeedsYouItem {
  return inboxItems().find((entry) => entry.kind === kind && (kind !== 'tool_approval' || ('id' in entry && entry.id === 'ta-soon')))!
}

function read(patch: Record<string, unknown> = {}, approval: Record<string, unknown> = {}) {
  return {
    approval: {
      id: 'ta-soon', runId: 'run-1', nodeId: 'refund', workflowId: 'wf-1', workflowName: 'Customer refunds', title: 'Refund $49.00',
      tool: 'stripe.refund', status: 'pending', params: { charge: 'ch_1', apiKey: 'secret.stripe_live' }, maskedPaths: ['apiKey'],
      paramsDigest: '9f2c4b7d1a0e6e01', createdAt: '2026-11-30T09:52:24Z', expiresAt: '2026-11-30T10:22:24Z',
      onTimeout: 'auto_reject', decidedAt: null, decidedBy: null, requester: { kind: 'agent', id: 'agent:a1', name: 'triage-agent' },
      ...approval,
    },
    canDecide: true,
    approvers: [person('jon', 'jon.lee@acme.test'), person('viewer', 'ana.ruiz@acme.test'), person('priya', 'priya.s@acme.test')],
    excluded: [{ actor: person('marco', 'marco.d@acme.test'), reason: 'saved_version' }],
    ifDenied: 'error_path',
    priorSteps: { steps: [
      { nodeId: 'get', title: 'Get charge', tool: 'stripe.charges.get', writes: false, status: 'succeeded', finishedAt: '2026-11-30T09:51:00Z' },
      { nodeId: 'route', title: 'Route', tool: null, writes: false, status: 'succeeded', finishedAt: '2026-11-30T09:51:30Z' },
      { nodeId: 'ticket', title: 'zendesk.ticket.get', tool: 'zendesk.ticket.get', writes: false, status: 'succeeded', finishedAt: '2026-11-30T09:52:00Z' },
    ], total: 3 },
    earlierDecisions: {
      approved: 1, denied: 1, recent: [
        { runId: 'run-0', status: 'approved', decidedBy: person('jon', 'jon.lee@acme.test'), decidedAt: '2026-11-28T10:00:00Z' },
        { runId: 'run-x', status: 'denied', decidedBy: person('priya', 'priya.s@acme.test'), decidedAt: '2026-11-27T10:00:00Z' },
      ],
    },
    ...patch,
  }
}

function renderDetail(props: Partial<HomeDecisionDetailProps> & { item: NeedsYouItem }) {
  const onOpen = vi.fn()
  render(
    <HomeDecisionDetail userId="viewer" onOpen={onOpen} onOpenRun={vi.fn()} {...props}
      draftReview={{ canReadMembers: true, onOpenWorkflow: vi.fn(), onOpenWorkflowVersion: vi.fn(async () => false) }} />,
  )
  return onOpen
}

const decideCalls = () => vi.mocked(api).mock.calls.filter(([path]) => path === '/runs/tool-approvals/decide')

beforeEach(() => {
  vi.useFakeTimers({ toFake: ['Date'] })
  vi.setSystemTime(now)
  vi.mocked(api).mockReset()
  useWorkflowStore.setState({ toasts: [] })
  initI18n('en')
})

afterEach(() => {
  vi.useRealTimers()
})

describe('<HomeDecisionDetail /> for a tool approval', () => {
  it('asks the question with its deadline, the exact call, what came first, who decides and what a denial does', async () => {
    vi.mocked(api).mockResolvedValue(read())
    renderDetail({ item: item('tool_approval') })

    expect(screen.getByTestId('home-detail-kind')).toHaveTextContent('Approval · a write with an effect outside Janusly')
    expect(screen.getByRole('heading', { name: 'Approve Refund $49.00?' })).toBeInTheDocument()
    expect(screen.getByTestId('home-detail-until')).toHaveTextContent(/^until .+, then it is denied$/)
    expect(screen.getByTestId('home-detail-ask')).toHaveTextContent(
      'triage-agent wants to run http.request in Customer refunds. If you approve, the call below runs once, exactly as shown.',
    )

    const call = await screen.findByTestId('home-detail-call')
    expect(call).toHaveTextContent('stripe.refund { "charge": "ch_1", "apiKey": "secret.stripe_live" }')
    expect(within(call).getByTestId('tool-approval-mask')).toHaveTextContent('"secret.stripe_live"')
    expect(screen.getByTestId('home-detail-digest')).toHaveTextContent('digest 9f2c…e01')

    const first = screen.getByTestId('home-detail-did-first')
    expect(first).toHaveTextContent('What the agent did first')
    expect(within(first).getAllByRole('listitem').map((row) => row.textContent)).toEqual([
      'stripe.charges.getGet chargeread', 'zendesk.ticket.getread', 'stripe.refundwaiting for you',
    ])

    expect(screen.getByTestId('home-detail-deciders')).toHaveTextContent(
      'You, Jon L., or Priya S. · not Marco D., who saved the version this run uses',
    )
    expect(screen.getByTestId('home-detail-if-denied')).toHaveTextContent('The step fails and is not retried. The run follows its error path.')
    expect(screen.getByTestId('home-detail-earlier')).toHaveTextContent('1 approved · 1 denied')
    expect(within(screen.getByTestId('home-detail-earlier')).getByText('Jon L.')).toBeInTheDocument()
    expect(screen.getByTestId('home-detail-how-here')).toHaveTextContent('3 steps before this one')
    expect(screen.getByText('The first decision wins and is recorded with your name')).toBeInTheDocument()
  })

  it('decides on the digest it rendered and re-reads to name who decided', async () => {
    vi.mocked(api).mockResolvedValue(read())
    renderDetail({ item: item('tool_approval') })
    await screen.findByTestId('home-detail-call')

    vi.mocked(api).mockImplementation(async (path: string) => (
      path === '/runs/tool-approvals/decide'
        ? { runId: 'run-1', decision: 'approve' }
        : read({ canDecide: false }, { status: 'approved', decidedBy: person('viewer', 'ana.ruiz@acme.test'), decidedAt: '2026-11-30T10:05:00Z' })
    ))
    fireEvent.click(screen.getByTestId('home-detail-approve'))

    await waitFor(() => expect(decideCalls()).toHaveLength(1))
    expect(JSON.parse(String(decideCalls()[0]![1]?.body))).toEqual({ approvalId: 'ta-soon', paramsDigest: '9f2c4b7d1a0e6e01', decision: 'approve' })
    expect(await screen.findByTestId('home-detail-outcome')).toHaveTextContent(/^Approved by You at .+\.$/)
    expect(screen.queryByTestId('home-detail-approve')).toBeNull()
    expect(useWorkflowStore.getState().toasts.at(-1)?.message).toBe('Approved: Refund $49.00')
  })

  it('shows the refusal when someone else decided first', async () => {
    vi.mocked(api).mockResolvedValue(read())
    renderDetail({ item: item('tool_approval') })
    await screen.findByTestId('home-detail-call')

    vi.mocked(api).mockImplementation(async (path: string) => {
      if (path === '/runs/tool-approvals/decide') throw Object.assign(new Error('Tool approval already decided'), { code: 'tool_approval_conflict' })
      return read({ canDecide: false }, { status: 'denied', decidedBy: person('jon', 'jon.lee@acme.test'), decidedAt: '2026-11-30T10:05:00Z' })
    })
    fireEvent.click(screen.getByTestId('home-detail-deny'))

    expect(await screen.findByTestId('home-detail-error')).toBeInTheDocument()
    expect(await screen.findByTestId('home-detail-outcome')).toHaveTextContent(/^Denied by Jon L\. at .+\.$/)
  })

  it('tells a requester why they cannot decide and keeps the way to the run', async () => {
    vi.mocked(api).mockResolvedValue(read({ canDecide: false, excluded: [{ actor: person('viewer', 'ana.ruiz@acme.test'), reason: 'started_run' }] }))
    const onOpen = renderDetail({ item: item('tool_approval') })

    expect(await screen.findByTestId('home-detail-not-yours')).toHaveTextContent("You started this run, so you can't decide it.")
    expect(screen.queryByTestId('home-detail-approve')).toBeNull()
    fireEvent.click(screen.getByTestId('home-detail-open'))
    expect(onOpen).toHaveBeenCalledOnce()
  })

  it('says how to continue when nobody knows who sent the event', async () => {
    const system = { id: null, kind: 'system' as const, name: null }
    vi.mocked(api).mockResolvedValue(read({ canDecide: false, approvers: [], excluded: [{ actor: system, reason: 'submitter_unknown' }] }))
    renderDetail({ item: item('tool_approval') })

    expect(await screen.findByTestId('home-detail-not-yours')).toHaveTextContent('Cancel the run and send the event again as a new one.')
    expect(screen.queryByTestId('home-detail-excluded')).toBeNull()
  })

  it('says so when the request cannot be read', async () => {
    vi.mocked(api).mockRejectedValue(new Error('offline'))
    renderDetail({ item: item('tool_approval') })
    expect(await screen.findByTestId('home-detail-read-failed')).toBeInTheDocument()
    expect(screen.getByTestId('home-detail-approve')).toBeDisabled()
  })

  it('treats a request whose deadline passed while open as denied', async () => {
    // The server read the request while it was still pending.
    vi.mocked(api).mockResolvedValue(read())
    vi.setSystemTime(Date.parse('2026-11-30T10:23:00Z'))
    renderDetail({ item: item('tool_approval') })
    expect(await screen.findByTestId('home-detail-outcome')).toHaveTextContent('The deadline passed, so it was denied.')
    expect(screen.queryByTestId('home-detail-approve')).toBeNull()
  })

  it('names the viewer as You among the people who may decide', async () => {
    vi.mocked(api).mockResolvedValue(read())
    renderDetail({ item: item('tool_approval') })
    const deciders = await screen.findByTestId('home-detail-deciders')
    expect(within(deciders).getAllByTitle(/You/).length).toBeGreaterThan(0)
    expect(deciders).not.toHaveTextContent('runExplain')
  })
})

describe('<HomeDecisionDetail /> for other kinds', () => {
  const gate: NeedsYouItem = {
    kind: 'agent_gate', id: 'g1', sessionId: 's1', tool: 'Bash', agentClientName: 'ops-claude', title: 'Bash', assignee: null,
    workflowName: null, requester: { kind: 'agent', id: 'agent:a2', name: 'ops-claude' },
    since: new Date(now - 60_000).toISOString(), expiresAt: new Date(now + 9 * 60_000).toISOString(), onTimeout: 'expire',
  }

  it.each([
    [null, null],
    [{ kind: 'person' as const, id: 'viewer', name: 'me@acme.test' }, 'Assigned to you'],
    [{ kind: 'person' as const, id: 'u-ana', name: 'ana.ruiz@acme.test' }, 'Assigned to Ana R.'],
  ])('names who an agent gate waits on and still offers the decision (%#)', (assignee, text) => {
    renderDetail({ item: { ...gate, assignee } })
    expect(screen.queryByTestId('home-detail-assignee')?.textContent ?? null).toBe(text)
    expect(screen.getByTestId('home-detail-approve')).toBeEnabled()
  })

  it('approves an agent gate through its session decision', async () => {
    vi.mocked(api).mockResolvedValue({ gate: { id: 'g1', status: 'approved' } })
    renderDetail({ item: gate })
    fireEvent.click(screen.getByTestId('home-detail-approve'))
    await waitFor(() => expect(api).toHaveBeenCalledWith('/v1/agent-sessions/gates/g1/decide', expect.objectContaining({ method: 'POST' })))
    // Until the inbox drops it, a decided gate cannot be answered again.
    await waitFor(() => expect(useWorkflowStore.getState().toasts.at(-1)?.message).toBe('Approved: Bash'))
    expect(screen.getByTestId('home-detail-approve')).toBeDisabled()
    expect(screen.getByTestId('home-detail-deny')).toBeDisabled()
  })

  it('answers a handoff in the pane', async () => {
    vi.mocked(api).mockImplementation(async (path: string) => (path.endsWith('/answer')
      ? { handoff: handoff({ status: 'answered', answer: 'UTC', outcome: { kind: 'handoff', handoffId: 'ho-2' } }) }
      : { handoff: handoff() }))
    renderDetail({ item: item('handoff') })

    const send = await screen.findByTestId('home-detail-handoff-send')
    expect(send).toBeDisabled()
    fireEvent.change(screen.getByTestId('home-detail-handoff-answer'), { target: { value: ' UTC ' } })
    fireEvent.click(send)
    await waitFor(() => expect(api).toHaveBeenCalledWith('/v1/handoffs/ho-1/answer', expect.objectContaining({ body: JSON.stringify({ answer: 'UTC' }) })))
    await waitFor(() => expect(useWorkflowStore.getState().toasts.at(-1)?.message).toBe('Janusly AI has one more question.'))
  })

  it('says when the earlier answers to a draft could not be read', async () => {
    vi.mocked(api).mockRejectedValue(new Error('offline'))
    renderDetail({ item: item('handoff') })
    expect(await screen.findByTestId('home-detail-handoff-read-failed')).toHaveTextContent('Earlier answers to this draft could not be read.')
  })

  it('opens a recovery patch where it is approved against its exact patch', () => {
    const onOpen = renderDetail({ item: item('recovery_patch') })
    expect(screen.getByTestId('home-detail-kind')).toHaveTextContent('Recovery · a patch waits for a person')
    fireEvent.click(screen.getByTestId('home-detail-open'))
    expect(onOpen).toHaveBeenCalledOnce()
  })
})

describe('useDecisionKeys', () => {
  function Inbox({ onApprove }: { onApprove: () => void }) {
    const keys = useDecisionKeys('ta-soon')
    return (
      <div onKeyDown={keys.onKeyDown}>
        <button type="button" data-testid="row">row</button>
        <input data-testid="field" />
        <div ref={keys.paneRef}><button type="button" aria-keyshortcuts="a" onClick={onApprove}>Approve</button></div>
      </div>
    )
  }

  it('presses the decision button from the list once the decision has settled, never from a field', () => {
    const onApprove = vi.fn()
    render(<Inbox onApprove={onApprove} />)

    fireEvent.keyDown(screen.getByTestId('row'), { key: 'a' })
    expect(onApprove).not.toHaveBeenCalled()

    act(() => { vi.setSystemTime(now + 1_500) })
    fireEvent.keyDown(screen.getByTestId('field'), { key: 'a' })
    fireEvent.keyDown(screen.getByTestId('row'), { key: 'a', metaKey: true })
    expect(onApprove).not.toHaveBeenCalled()

    fireEvent.keyDown(screen.getByTestId('row'), { key: 'A' })
    expect(onApprove).toHaveBeenCalledOnce()
  })

  it('waits again when the decision button only becomes enabled after a slow read', async () => {
    const onApprove = vi.fn()
    function Late({ ready }: { ready: boolean }) {
      const keys = useDecisionKeys('ta-soon')
      return (
        <div onKeyDown={keys.onKeyDown}>
          <button type="button" data-testid="row">row</button>
          <div ref={keys.paneRef}><button type="button" aria-keyshortcuts="a" disabled={!ready} onClick={onApprove}>Approve</button></div>
        </div>
      )
    }
    const { rerender } = render(<Late ready={false} />)
    act(() => { vi.setSystemTime(now + 1_500) })
    rerender(<Late ready />)
    await act(async () => { await Promise.resolve() })

    fireEvent.keyDown(screen.getByTestId('row'), { key: 'a' })
    expect(onApprove).not.toHaveBeenCalled()

    act(() => { vi.setSystemTime(now + 2_600) })
    fireEvent.keyDown(screen.getByTestId('row'), { key: 'a' })
    expect(onApprove).toHaveBeenCalledOnce()
  })
})

function handoff(patch: Record<string, unknown> = {}) {
  return {
    id: 'ho-1', kind: 'authoring_question', status: 'open', from: 'ai:janusly', requestedBy: 'marco',
    question: 'Which timezone should the on-call window use?', questions: ['Which timezone should the on-call window use?'], answers: [],
    workflowId: null, draftName: 'PagerDuty snooze', createdAt: '2026-11-30T09:34:24Z', answer: null, answeredBy: null, answeredAt: null,
    outcome: null, ...patch,
  }
}
