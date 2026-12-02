import { fireEvent, render, screen, within } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import { api } from '../api'
import { initI18n } from '../i18n'
import type { RunMap } from '../run-map'
import { mapNode, waitingLease, RUN_ORIGIN } from '../test/run-lanes-fixture'
import type { RunEvent, RunNode, RunSummary } from '../types'
import { RunStepsTable } from './RunStepsTable'

vi.mock('../api', async () => {
  const { contractApiOver } = await import('../test/contract-api-mock')
  const api = vi.fn()
  return { api, contractApi: contractApiOver(api) }
})

const start = Date.now() - 120_000
const at = (seconds: number) => new Date(start + seconds * 1000).toISOString()

const events: RunEvent[] = [
  { id: 'e1', type: 'node.running', nodeId: 'get_charge', createdAt: at(1) },
  { id: 'e2', type: 'node.succeeded', nodeId: 'get_charge', createdAt: at(1.118) },
  { id: 'e3', type: 'node.running', nodeId: 'triage', createdAt: at(2) },
  { id: 'e4', type: 'node.succeeded', nodeId: 'triage', createdAt: at(5.1) },
  { id: 'e5', type: 'node.running', nodeId: 'refund', createdAt: at(8) },
  { id: 'e6', type: 'node.waiting', nodeId: 'refund', createdAt: at(8) },
]

const nodes: RunNode[] = [
  { nodeId: 'get_charge', status: 'succeeded', attempts: 1 },
  { nodeId: 'triage', status: 'succeeded', attempts: 1 },
  { nodeId: 'refund', status: 'waiting', attempts: 1, stateJson: { waiting: { kind: 'tool_approval' } } },
  { nodeId: 'notify', status: 'pending' },
]

const map: RunMap = {
  run: { id: 'run-1', status: 'running', workflowVersionId: 'v', parentRunId: null, ...RUN_ORIGIN },
  nodes: [
    mapNode('get_charge', 'transform'), mapNode('triage', 'agent'), mapNode('notify', 'transform', null, { attempts: 0 }),
    mapNode('refund', 'tool', waitingLease(3)),
  ],
  lanes: [{ nodeId: 'triage', kind: 'agent', truncated: false, steps: [{ type: 'agent.started', at: at(2), name: 'triage-agent' }] }],
  sessions: [], requireSecondPerson: false,
  totals: { costUsd: 0, tokens: 0 },
}

const run = (status: string, patch: Partial<RunSummary> = {}) => ({ id: 'run-1', status, ...patch }) as RunSummary

beforeEach(() => {
  vi.mocked(api).mockReset()
  vi.mocked(api).mockResolvedValue(map)
  initI18n('en')
})

describe('<RunStepsTable />', () => {
  it('lists each step with who ran it, its attempts, how long it took and its status', async () => {
    const labelled = run('running', { inputJson: { workflow: { nodes: [{ id: 'get_charge', type: 'transform', label: 'Get charge' }] } } })
    render(<RunStepsTable runId="run-1" run={labelled} events={events} nodes={nodes} />)

    const table = await screen.findByRole('table', { name: 'Steps of this run' })
    expect(within(table).getAllByRole('columnheader').map(cell => cell.textContent)).toEqual(['Step', 'Who', 'Attempts', 'Took', 'Status'])
    const charge = screen.getByTestId('run-step-get_charge')
    expect(charge).toHaveTextContent('Get chargeSYSystem1118msDone')
    expect(within(charge).getByTitle('get_charge')).toHaveTextContent('Get charge')
    expect(await screen.findByTestId('run-step-status-triage')).toHaveTextContent('Done · read-only')
    expect(screen.getByTestId('run-step-triage')).toHaveTextContent('triage-agent')
    const refund = screen.getByTestId('run-step-refund')
    expect(refund).toHaveAttribute('data-needs-person', 'true')
    expect(refund).toHaveTextContent('Refundwrite')
    expect(refund).toHaveTextContent('waiting for a person')
    expect(refund).toHaveTextContent(/1m 5\ds|1m 52s|1m \d+s/)
    expect(screen.getByTestId('run-step-status-refund')).toHaveTextContent('Needs a person')
    expect(screen.getByTestId('run-step-notify')).toHaveTextContent('Notify')
    expect(screen.getByTestId('run-step-notify')).toHaveTextContent('—')
    expect(screen.queryByTestId('run-step-rerun-get_charge')).not.toBeInTheDocument()
  })

  it('shows the latest error of a failed step, in Spanish too', async () => {
    initI18n('es')
    render(<RunStepsTable runId="run-1" run={run('failed')} events={[
      { id: 'f1', type: 'node.running', nodeId: 'fetch', createdAt: at(0) },
      { id: 'f2', type: 'node.failed', nodeId: 'fetch', createdAt: at(1), payload: { error: { message: 'upstream 503' } } },
    ]} nodes={[]} />)
    const table = await screen.findByRole('table', { name: 'Pasos de esta ejecución' })
    expect(within(table).getAllByRole('columnheader').map(cell => cell.textContent)).toEqual(['Paso', 'Quién', 'Intentos', 'Duración', 'Estado'])
    expect(screen.getByTestId('run-step-fetch')).toHaveTextContent('upstream 503')
  })

  it('keeps every attempt of a retried step with its error', async () => {
    render(<RunStepsTable runId="run-1" run={run('succeeded')} events={[
      { id: 'r1', type: 'node.running', nodeId: 'fetch', createdAt: at(0), payload: { attempt: 1 } },
      { id: 'r2', type: 'node.retry', nodeId: 'fetch', createdAt: at(1), payload: { error: { message: 'timeout' } } },
      { id: 'r3', type: 'node.running', nodeId: 'fetch', createdAt: at(2), payload: { attempt: 2 } },
      { id: 'r4', type: 'node.succeeded', nodeId: 'fetch', createdAt: at(3) },
    ]} nodes={[]} />)
    const history = await screen.findByTestId('run-step-history-fetch')
    expect(within(history).getByText('×1 retry')).toBeInTheDocument()
    expect(within(history).getAllByRole('listitem').map(item => item.textContent)).toEqual(['attempt 1 · Retried · 1stimeout', 'attempt 2 · Done · 1s'])
  })

  it('reruns from a step of a finished run', async () => {
    const RerunDialog = vi.fn(({ nodeId }: { nodeId: string }) => <div data-testid="rerun-dialog">{nodeId}</div>)
    render(<RunStepsTable runId="run-1" run={run('failed')} events={events} nodes={nodes.map(node => ({ ...node, status: node.status === 'waiting' ? 'failed' : node.status }))} RerunDialog={RerunDialog} />)
    expect(screen.queryByTestId('run-step-rerun-notify')).not.toBeInTheDocument()
    fireEvent.click(await screen.findByRole('button', { name: 'Rerun from refund' }))
    expect(screen.getByTestId('rerun-dialog')).toHaveTextContent('refund')
  })

  it('never offers a rerun on a test run', async () => {
    render(<RunStepsTable runId="run-1" run={run('failed', { replayMode: 'validation' })} events={events} nodes={nodes} RerunDialog={() => null} />)
    await screen.findByRole('table')
    expect(screen.queryByTestId('run-step-rerun-get_charge')).not.toBeInTheDocument()
  })

  it('loads older events on request', async () => {
    let resolve: () => void = () => undefined
    const onLoadOlderEvents = vi.fn(() => new Promise<void>(done => { resolve = done }))
    render(<RunStepsTable runId="run-1" run={run('running')} events={events} nodes={nodes} eventsHasMore onLoadOlderEvents={onLoadOlderEvents} />)
    const button = screen.getByTestId('run-steps-load-older')
    fireEvent.click(button)
    expect(button).toBeDisabled()
    resolve()
    await vi.waitFor(() => expect(button).toBeEnabled())
  })

  it('says when no step has started', () => {
    render(<RunStepsTable runId="run-1" run={run('queued')} events={[]} nodes={[]} />)
    expect(screen.getByText('No step has started yet.')).toBeVisible()
  })
})
