import { fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { api } from '../api'
import { initI18n } from '../i18n'
import type { RunMap } from '../run-map'
import { mapNode, waitingLease, RUN_ORIGIN } from '../test/run-lanes-fixture'
import type { RunNode } from '../types'
import { useWorkflowStore } from '../store'
import { RunDecisionPanel } from './RunDecisionPanel'

vi.mock('../api', async () => {
  const { contractApiOver } = await import('../test/contract-api-mock')
  const api = vi.fn()
  return { api, contractApi: contractApiOver(api) }
})

const now = Date.parse('2026-11-30T10:04:24Z')
const person = (id: string, name: string | null = null) => ({ kind: 'person' as const, id, name })

const node: RunNode = {
  nodeId: 'refund',
  status: 'waiting',
  stateJson: {
    waiting: {
      kind: 'tool_approval', approvalId: 'a1', tool: 'stripe.refund', paramsDigest: 'row-digest',
      params: { charge: 'ch_1' }, maskedPaths: [], requesterIds: ['marco'], eligibleApprovers: 3, requiredApprovals: 1,
      waitingSince: '2026-11-30T10:02:39Z', deadlineAt: '2026-11-30T10:22:39Z', onTimeout: 'auto_reject',
    },
  },
}

function decision(patch: Record<string, unknown> = {}) {
  return {
    approval: {
      id: 'a1', runId: 'run-1', nodeId: 'refund', workflowId: 'wf', workflowName: 'Customer refunds', title: 'Refund',
      tool: 'stripe.refund', status: 'pending', params: { charge: 'ch_1', apiKey: 'secret.stripe_live' }, maskedPaths: ['apiKey'],
      paramsDigest: 'read-digest', createdAt: '2026-11-30T10:02:38Z', expiresAt: '2026-11-30T10:22:39Z',
      onTimeout: 'auto_reject', decidedAt: null, decidedBy: null, requester: { kind: 'agent', id: 'agent:c1', name: 'triage-agent' },
    },
    canDecide: true,
    approvers: [person('viewer'), person('jon', 'jon@example.com'), person('priya', 'priya@example.com')],
    excluded: [{ actor: person('marco', 'marco@example.com'), reason: 'saved_version' }],
    ifDenied: 'run_fails',
    priorSteps: { steps: [
      { nodeId: 'get', title: 'Get charge', tool: 'stripe.charges.get', writes: false, status: 'succeeded', finishedAt: '2026-11-30T10:02:20Z' },
      { nodeId: 'list', title: 'List disputes', tool: 'stripe.disputes.list', writes: false, status: 'succeeded', finishedAt: '2026-11-30T10:02:30Z' },
    ], total: 2 },
    earlierDecisions: { approved: 0, denied: 0, recent: [] },
    ...patch,
  }
}

const runMap: RunMap = {
  run: { id: 'run-1', status: 'running', workflowVersionId: 'v', parentRunId: null, ...RUN_ORIGIN },
  nodes: [mapNode('refund', 'tool', waitingLease(3), { status: 'waiting', needsYou: true })],
  lanes: [], sessions: [], requireSecondPerson: false, totals: { costUsd: 0, tokens: 0 },
}

const activity = {
  entries: [
    { id: 'c1', kind: 'mcp_call', at: null, actor: { kind: 'agent', id: 'agent:ops', name: 'ops-claude' }, tool: 'runs.get', write: false, allowed: true, askedBy: null, mode: null },
    { id: 'c2', kind: 'mcp_call', at: null, actor: { kind: 'agent', id: 'agent:ops', name: 'ops-claude' }, tool: 'runs.status', write: false, allowed: true, askedBy: null, mode: null },
  ],
  truncated: false,
}

function serve(read: unknown = decision()) {
  vi.mocked(api).mockImplementation(async (path: string) => {
    if (path.endsWith('/activity')) return activity
    if (path.endsWith('/map')) return runMap
    if (read instanceof Error) throw read
    return read
  })
}

function renderPanel(props: Partial<Parameters<typeof RunDecisionPanel>[0]> = {}) {
  const onApproveNode = vi.fn()
  render(
    <RunDecisionPanel runId="run-1" nodes={[node]} userId="viewer" canStartRuns
      onApproveNode={onApproveNode} onOpenForm={vi.fn()} {...props} />,
  )
  return onApproveNode
}

beforeEach(() => {
  vi.useFakeTimers({ toFake: ['Date'] })
  vi.setSystemTime(now)
  vi.mocked(api).mockReset()
  initI18n('en')
})

afterEach(() => {
  vi.useRealTimers()
})

describe('<RunDecisionPanel />', () => {
  it('asks the question with its deadline, how the run got here and the exact call', async () => {
    serve()
    renderPanel()

    const block = screen.getByTestId('waiting-step-refund')
    expect(await within(block).findByText('How it got here')).toBeInTheDocument()
    expect(block).toHaveTextContent('This run is waiting at the Refund step')
    expect(screen.getByRole('heading', { name: 'Approve Refund?' })).toBeInTheDocument()
    expect(screen.getByTestId('tool-approval-deny-refund')).toHaveClass('ui-button--danger-outline')
    expect(within(screen.getByTestId('waiting-deadline-refund')).getByRole('img', { name: '19 minutes left' })).toBeInTheDocument()
    expect(screen.getByTestId('waiting-deadline-sentence-refund')).toHaveTextContent(/^If nobody decides by .+, it is denied\.$/)
    expect(block).toHaveTextContent('triage-agent asked to run stripe.refund')
    expect(block).toHaveTextContent('after 2 reads · it may not write on its own')
    expect(block).toHaveTextContent('stripe.refund asks a person first')
    expect(screen.getByTestId('run-decision-deciders')).toHaveTextContent('Waiting for you, jon@example.com, or priya@example.com')
    expect(screen.getByTestId('run-decision-deciders')).toHaveTextContent('not marco@example.com: saved the version this run uses')
    expect(block).toHaveTextContent('a deny or the deadline fails the step, no retry')
    expect(screen.getByTestId('tool-approval-params-refund')).toHaveTextContent('stripe.refund { "charge": "ch_1", "apiKey": "secret.stripe_live" }')
    expect(screen.getByTestId('tool-approval-mask')).toHaveTextContent('"secret.stripe_live"')
    expect(screen.getByTestId('run-decision-write-attempts')).toHaveTextContent('1 of 1 left · a retry asks again')
    expect(await screen.findByTestId('run-decision-watchers')).toHaveTextContent('ops-claude read this run 2 times. Agents cannot approve.')
  })

  it('binds the decision to the digest of the parameters on screen', async () => {
    serve()
    const onApproveNode = renderPanel()
    await screen.findByText('How it got here')

    fireEvent.click(screen.getByTestId('tool-approval-approve-refund'))
    fireEvent.click(screen.getByTestId('tool-approval-deny-refund'))
    expect(onApproveNode.mock.calls).toEqual([
      ['refund', { approvalId: 'a1', paramsDigest: 'read-digest', decision: 'approve' }],
      ['refund', { approvalId: 'a1', paramsDigest: 'read-digest', decision: 'deny' }],
    ])
  })

  it('decides on the run row when the read fails, and never for a requester', async () => {
    serve(new Error('offline'))
    const onApproveNode = renderPanel()
    fireEvent.click(screen.getByTestId('tool-approval-approve-refund'))
    expect(onApproveNode).toHaveBeenCalledWith('refund', { approvalId: 'a1', paramsDigest: 'row-digest', decision: 'approve' })
    expect(screen.queryByText('How it got here')).not.toBeInTheDocument()
  })

  it('tells the viewer why they cannot decide', async () => {
    serve(decision({ canDecide: false, excluded: [{ actor: person('viewer'), reason: 'started_run' }] }))
    renderPanel()

    expect(await screen.findByTestId('tool-approval-not-yours-refund')).toHaveTextContent('You started this run, so you can\'t decide it.')
    expect(screen.queryByTestId('tool-approval-approve-refund')).not.toBeInTheDocument()
    expect(screen.getByTestId('run-decision-deciders')).not.toHaveTextContent('not you')
  })

  it('says how to continue when nobody knows who sent the event', async () => {
    const system = { id: null, kind: 'system' as const, name: null }
    serve(decision({ canDecide: false, approvers: null, excluded: [{ actor: system, reason: 'submitter_unknown' }] }))
    renderPanel()

    expect(await screen.findByTestId('tool-approval-no-eligible-refund')).toHaveTextContent('Cancel the run and send the event again as a new one.')
    expect(screen.queryByTestId('tool-approval-approve-refund')).not.toBeInTheDocument()
    expect(screen.getByTestId('run-decision-deciders')).not.toHaveTextContent('submitter_unknown')
  })

  it('lets a requester decide from the run map when the org allows self-approval and the read fails', async () => {
    serve(new Error('offline'))
    const onApproveNode = renderPanel({ userId: 'marco' })
    fireEvent.click(await screen.findByTestId('tool-approval-approve-refund'))
    expect(onApproveNode).toHaveBeenCalledWith('refund', { approvalId: 'a1', paramsDigest: 'row-digest', decision: 'approve' })
  })

  it('keeps a requester from deciding before the read answers', () => {
    vi.mocked(api).mockImplementation(() => new Promise(() => undefined))
    // A run whose map no earlier test cached, so neither read has answered.
    renderPanel({ userId: 'marco', runId: 'run-unread' })
    expect(screen.getByTestId('tool-approval-not-yours-refund')).toHaveTextContent('You can\'t decide this one.')
  })

  it('names who may decide by count without member names, in Spanish', async () => {
    initI18n('es')
    serve(decision({ approvers: null, ifDenied: 'error_path' }))
    renderPanel()

    expect(await screen.findByTestId('run-decision-deciders')).toHaveTextContent('Esperando a una de las 3 personas que pueden decidir')
    expect(screen.getByTestId('waiting-step-refund')).toHaveTextContent('Esta ejecución espera en el paso Refund')
    expect(screen.getByTestId('waiting-step-refund')).toHaveTextContent('llevan el paso por su ruta de error')
  })

  it('resumes a form wait it cannot open as a form', () => {
    serve()
    const form: RunNode = { nodeId: 'intake', status: 'waiting', stateJson: { waiting: { reason: 'Waiting for form submission' } } }
    const onApproveNode = renderPanel({ nodes: [form] })
    fireEvent.click(screen.getByRole('button', { name: 'Resume intake' }))
    expect(onApproveNode).toHaveBeenCalledWith('intake')
  })

  it('says a person can decide without a count when the request has none', async () => {
    const unknownMap = { ...runMap, nodes: [mapNode('refund', 'tool', { ...waitingLease(0), deciders: null }, { status: 'waiting', needsYou: true })] }
    vi.mocked(api).mockImplementation(async (path: string) => {
      if (path.endsWith('/activity')) return activity
      if (path.endsWith('/map')) return unknownMap
      return decision({ approvers: null })
    })
    const waiting = node.stateJson?.waiting as Record<string, unknown>
    renderPanel({ runId: 'run-unknown-count', nodes: [{ ...node, stateJson: { waiting: { ...waiting, eligibleApprovers: undefined } } }] })
    expect(await screen.findByTestId('run-decision-deciders')).toHaveTextContent('Waiting for a person who can decide')
  })

  it.each([
    [0, 'Nobody can decide this'],
    [1, 'Waiting for the one person who can decide'],
    [2, 'Waiting for one of 2 people who can decide'],
  ])('counts %i deciders from the run map, not the request-time snapshot', async (count, text) => {
    const liveMap = { ...runMap, nodes: [mapNode('refund', 'tool', waitingLease(count), { status: 'waiting', needsYou: true })] }
    vi.mocked(api).mockImplementation(async (path: string) => {
      if (path.endsWith('/activity')) return activity
      if (path.endsWith('/map')) return liveMap
      return decision({ approvers: null })
    })
    renderPanel({ runId: `run-live-count-${count}` })
    expect(await screen.findByText(text)).toBeInTheDocument()
  })

  it('drops a stale decision read when the next read fails', async () => {
    serve()
    const props = { runId: 'run-1', userId: 'viewer', canStartRuns: true, onApproveNode: vi.fn(), onOpenForm: vi.fn() }
    const { rerender } = render(<RunDecisionPanel {...props} nodes={[node]} />)
    await screen.findByText('How it got here')

    serve(new Error('offline'))
    const waiting = node.stateJson?.waiting as Record<string, unknown>
    rerender(<RunDecisionPanel {...props} nodes={[{ ...node, stateJson: { waiting: { ...waiting, paramsDigest: 'next-digest' } } }]} />)
    await waitFor(() => expect(screen.queryByText('How it got here')).not.toBeInTheDocument())
  })

  it('names the action on Approve, shows the A and D keys only where the page owns them, and opens the inbox', async () => {
    serve()
    const setActiveTab = vi.spyOn(useWorkflowStore.getState(), 'setActiveTab').mockImplementation(() => undefined)
    renderPanel({ shortcuts: true })
    await screen.findByText('How it got here')

    const approve = screen.getByTestId('tool-approval-approve-refund')
    const deny = screen.getByTestId('tool-approval-deny-refund')
    expect(approve).toHaveAccessibleName('Approve Refund')
    expect(approve).toHaveAttribute('aria-keyshortcuts', 'a')
    expect(within(approve).getByText('A')).toHaveAttribute('aria-hidden', 'true')
    expect(deny).toHaveAttribute('aria-keyshortcuts', 'd')
    expect(within(deny).getByText('D')).toBeInTheDocument()

    fireEvent.click(screen.getByTestId('run-decision-open-inbox'))
    expect(setActiveTab).toHaveBeenCalledWith('home')
    setActiveTab.mockRestore()
  })

  it('keeps the keys off when several steps wait or the panel is not on a run page', async () => {
    serve()
    renderPanel({ shortcuts: true, nodes: [node, { ...node, nodeId: 'refund_2' }] })
    await screen.findAllByText('How it got here')
    expect(screen.getByTestId('tool-approval-approve-refund')).not.toHaveAttribute('aria-keyshortcuts')
    expect(document.querySelector('kbd')).toBeNull()
  })

  it('keeps two watching agents with the same name apart', async () => {
    const twins = { entries: [
      { id: 'c1', kind: 'mcp_call', at: null, actor: { kind: 'agent', id: 'agent:a', name: 'claude-code' }, tool: 'runs.get', write: false, allowed: true, askedBy: null, mode: null },
      { id: 'c2', kind: 'mcp_call', at: null, actor: { kind: 'agent', id: 'agent:b', name: 'claude-code' }, tool: 'runs.get', write: false, allowed: true, askedBy: null, mode: null },
    ], truncated: false }
    vi.mocked(api).mockImplementation(async (path: string) => path.endsWith('/activity') ? twins : path.endsWith('/map') ? runMap : decision())
    const errors = vi.spyOn(console, 'error').mockImplementation(() => undefined)
    renderPanel({ runId: 'run-twins' })
    expect(await screen.findByTestId('run-decision-watchers')).toHaveTextContent('claude-code read this run once. claude-code read this run once.')
    expect(errors.mock.calls.flat().join(' ')).not.toMatch(/same key/)
    errors.mockRestore()
  })
})
