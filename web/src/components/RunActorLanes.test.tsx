import { fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import { api } from '../api'
import { initI18n } from '../i18n'
import type { RunMap } from '../run-map'
import { mapNode, waitingLease, RUN_ORIGIN } from '../test/run-lanes-fixture'
import type { RunEvent, RunNode, RunSummary } from '../types'
import { RunActorLanes } from './RunActorLanes'

vi.mock('../api', async () => {
  const { contractApiOver } = await import('../test/contract-api-mock')
  const api = vi.fn()
  return { api, contractApi: contractApiOver(api) }
})

const start = Date.now() - 134_000
const at = (seconds: number) => new Date(start + seconds * 1000).toISOString()
const engine = { kind: 'system', id: 'system:engine' } as const

const events: RunEvent[] = [
  { id: 'e1', type: 'run.started', createdAt: at(0), actor: { kind: 'system', id: 'system:webhook' } },
  { id: 'e2', type: 'node.running', nodeId: 'get_charge', createdAt: at(2), actor: engine },
  { id: 'e3', type: 'node.succeeded', nodeId: 'get_charge', createdAt: at(3), actor: engine },
  { id: 'e4', type: 'node.running', nodeId: 'triage', createdAt: at(28), actor: engine },
  { id: 'e5', type: 'agent.tool.started', nodeId: 'triage', createdAt: at(29), actor: { kind: 'agent_step', id: 'agent-step:triage' } },
  { id: 'e6', type: 'node.succeeded', nodeId: 'triage', createdAt: at(31), actor: engine },
  { id: 'e7', type: 'node.running', nodeId: 'refund', createdAt: at(32), actor: engine },
  { id: 'e8', type: 'node.waiting', nodeId: 'refund', createdAt: at(33), actor: engine },
]

const nodes: RunNode[] = [
  { nodeId: 'get_charge', status: 'succeeded', startedAt: at(2), finishedAt: at(3) },
  { nodeId: 'triage', status: 'succeeded', startedAt: at(28), finishedAt: at(31) },
  {
    nodeId: 'refund', status: 'waiting', startedAt: at(32),
    stateJson: { waiting: { kind: 'tool_approval', approvalId: 'a1', tool: 'stripe.refund', paramsDigest: 'd', params: {}, waitingSince: at(33), deadlineAt: at(33 + 1200) } },
  },
  { nodeId: 'notify', status: 'pending' },
]

function runMap(overrides: Partial<RunMap> = {}): RunMap {
  return {
    run: { id: 'run-1', status: 'running', workflowVersionId: 'v', parentRunId: null, ...RUN_ORIGIN },
    nodes: [
      mapNode('get_charge', 'transform'), mapNode('triage', 'agent'), mapNode('notify', 'transform'),
      mapNode('refund', 'tool', waitingLease(3)),
    ],
    lanes: [{ nodeId: 'triage', kind: 'agent', truncated: false, steps: [
      { type: 'agent.started', at: at(28), name: 'triage-agent' },
      { type: 'agent.tool.started', at: at(29), tool: 'crm.lookup' },
    ] }],
    sessions: [], requireSecondPerson: false,
    totals: { costUsd: 0, tokens: 0 },
    ...overrides,
  }
}

const activity = {
  entries: [
    { id: 'c1', kind: 'mcp_call', at: at(60), actor: { kind: 'agent', id: 'agent:ops', name: 'ops-claude' }, tool: 'runs.get', write: false, allowed: true, askedBy: null, mode: null },
    { id: 'q1', kind: 'ask_answer', at: at(90), actor: { kind: 'ai', id: 'ai:janusly', name: null }, tool: null, write: null, allowed: null, askedBy: { kind: 'person', id: 'ana', name: 'ana@example.com' }, mode: 'fallback' },
  ],
  truncated: false,
}

const run = {
  id: 'run-1', status: 'running', createdAt: at(0), replayMode: null,
  inputJson: { workflow: { nodes: [{ id: 'get_charge', type: 'transform', label: 'Get charge' }] } },
} as RunSummary

function serve(map: RunMap | Error = runMap(), feed: unknown = activity) {
  vi.mocked(api).mockImplementation(async (path: string) => {
    if (path.endsWith('/activity')) return feed
    if (map instanceof Error) throw map
    return map
  })
}

beforeEach(() => {
  vi.mocked(api).mockReset()
  initI18n('en')
})

describe('<RunActorLanes />', () => {
  it('draws a lane per actor, with a labelled now-line and the next steps', async () => {
    serve()
    render(<RunActorLanes runId="run-1" run={run} events={events} nodes={nodes} onOpenDecision={vi.fn()} />)

    await screen.findByRole('list', { name: 'Actors in this run' })
    expect(await screen.findByTestId('run-lane-agent:agent:ops')).toHaveTextContent('ops-claudewatching')
    expect(screen.getByTestId('run-lane-system')).toHaveTextContent('webhook')
    // Steps read by their label, or their id spelled as words; never the raw id.
    expect(screen.getByTestId('run-lane-system')).toHaveTextContent('Get charge')
    expect(screen.getByTestId('run-lane-system')).not.toHaveTextContent('get_charge')
    expect(screen.getByTestId('run-lane-item-next')).toHaveTextContent('next: Notify')
    expect(screen.getByTestId('run-lane-step:triage')).toHaveTextContent('triage-agentin this run')
    expect(screen.getByTestId('run-lane-item-plan:triage')).toHaveTextContent('plan · 1 read')
    expect(screen.getByTestId('run-lane-item-call:c1')).toHaveTextContent('read the run')
    expect(screen.getByTestId('run-lane-item-call:c1').querySelector('code')).toBeNull()
    expect(screen.getByTestId('run-lane-ai')).toHaveTextContent('answered ana@example.com’s question')
    expect(screen.getByTestId('run-lanes-now')).toHaveTextContent(/^now \d\d:\d\d:\d\d$/)
    expect(vi.mocked(api).mock.calls.map(([path]) => path)).toEqual(expect.arrayContaining(['/v1/runs/run-1/map', '/v1/runs/run-1/activity']))
  })

  it('links the write request to the wait, and the wait to the decision', async () => {
    serve()
    const onOpenDecision = vi.fn()
    render(<RunActorLanes runId="run-1" run={run} events={events} nodes={nodes} onOpenDecision={onOpenDecision} />)

    const asks = await screen.findByRole('button', { name: 'asks to write' })
    const wait = screen.getByTestId('run-lane-item-wait:refund:0')
    expect(asks).toHaveAttribute('aria-describedby', wait.id)
    expect(wait).toHaveTextContent('Waiting for a person3 can decide · 19 minutes left')
    expect(within(wait).getByRole('img', { name: '19 minutes left' })).toBeInTheDocument()
    fireEvent.click(asks)
    expect(wait).toHaveFocus()
    fireEvent.click(wait)
    expect(onOpenDecision).toHaveBeenCalledOnce()
  })

  it('hatches a test run and says it would ask a person, in Spanish too', async () => {
    initI18n('es')
    serve(runMap({ run: { id: 'run-1', status: 'succeeded', workflowVersionId: 'v', parentRunId: null, ...RUN_ORIGIN } }), { entries: [], truncated: false })
    const done = nodes.map(node => node.nodeId === 'refund' ? { ...node, status: 'succeeded', stateJson: null, finishedAt: at(34) } : node)
    render(<RunActorLanes runId="run-1" run={{ ...run, status: 'succeeded', replayMode: 'validation' }} events={events} nodes={done} onOpenDecision={vi.fn()} />)

    expect(await screen.findByTestId('run-lanes-validation')).toHaveTextContent('Prueba · no envía nada')
    expect(screen.getByTestId('run-actor-lanes')).toHaveAttribute('data-validation', 'true')
    expect(screen.getByTestId('run-lane-item-would:refund')).toHaveTextContent('le preguntaría a una persona')
    expect(screen.queryByTestId('run-lanes-now')).not.toBeInTheDocument()
  })

  it('keeps each agent step’s calls behind a disclosure and links observed sessions', async () => {
    serve(runMap({ sessions: [{ id: 'sess-1', agentClientName: '', runtime: 'codex' }] }))
    render(<RunActorLanes runId="run-1" run={run} events={events} nodes={nodes} onOpenDecision={vi.fn()} />)

    const calls = await screen.findByTestId('run-lane-calls')
    expect(within(calls).getByText('Agent activity · 2 events')).toBeVisible()
    expect(within(calls).getByText('Run crm.lookup')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: 'Session of Codex' }))
    expect(window.location.hash).toBe('#/multiAgent/sessions/sess-1')
  })

  it('still draws the run when the map read fails', async () => {
    serve(new Error('forbidden'))
    render(<RunActorLanes runId="run-1" run={run} events={events} nodes={nodes} onOpenDecision={vi.fn()} />)
    expect(await screen.findByTestId('run-agent-lanes-failed')).toHaveTextContent("This run's map didn't load.")
    expect(screen.getByTestId('run-lane-system')).toHaveTextContent('Get charge')

    serve()
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }))
    await waitFor(() => expect(screen.queryByTestId('run-agent-lanes-failed')).not.toBeInTheDocument())
    expect(screen.getByTestId('run-lane-step:triage')).toHaveTextContent('triage-agent')
  })

  it('folds parallel waits into one pill and pages in older events', async () => {
    serve()
    const second: RunNode = { ...nodes[2]!, nodeId: 'refund_2', stateJson: { waiting: { kind: 'approval', waitingSince: at(34) } } }
    const onLoadOlderEvents = vi.fn()
    render(<RunActorLanes runId="run-1" run={run} events={[...events, { id: 'w2', type: 'node.waiting', nodeId: 'refund_2', createdAt: at(34) }]}
      nodes={[...nodes, second]} eventsHasMore onLoadOlderEvents={onLoadOlderEvents} onOpenDecision={vi.fn()} />)

    expect(await screen.findByTestId('run-lane-item-wait:refund:0')).toHaveTextContent('2 waiting for people')
    expect(screen.queryByTestId('run-lane-item-wait:refund_2:0')).not.toBeInTheDocument()
    fireEvent.click(screen.getByTestId('run-steps-load-older'))
    expect(onLoadOlderEvents).toHaveBeenCalledOnce()
  })
})
