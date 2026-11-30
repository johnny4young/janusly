import { describe, expect, it } from 'vitest'
import {
  getRunFinishedAt, getRunStepTitles, getRunTerminalAt, getRunTriggerInput, getRunWaitingInfo, getRunWorkflowIdentity,
  getToolApprovalRequest, nearestPersonDeadline, waitsForPerson,
} from './run-observability'
import type { RunNode, RunSummary } from './types'
import { getRunWorkflowSnapshot } from './canvas-projections'

describe('run observability projections', () => {
  it('extracts workflow identity and trigger input without exposing the workflow snapshot as input', () => {
    const run = {
      id: 'run-1',
      status: 'failed',
      inputJson: {
        workflow: { id: 'billing', name: 'Billing recovery', nodes: [{ id: 'fetch' }] },
        input: { invoiceId: 'inv-42' },
      },
    }
    expect(getRunWorkflowIdentity(run)).toEqual({ id: 'billing', name: 'Billing recovery' })
    expect(getRunTriggerInput(run)).toEqual({ invoiceId: 'inv-42' })
  })

  it('returns safe fallbacks for historical and malformed run payloads', () => {
    expect(getRunWorkflowIdentity({ id: 'run-1', status: 'running', inputJson: { workflow: 'bad' } })).toEqual({ id: null, name: null })
    expect(getRunTriggerInput({ id: 'run-1', status: 'running', inputJson: null })).toBeUndefined()
  })

  it('validates the authoritative workflow snapshot before exposing it to the run canvas', () => {
    expect(getRunWorkflowSnapshot({
      workflow: {
        id: 'billing',
        name: 'Billing recovery',
        nodes: [
          { id: 'fetch', type: 'http', config: { url: 'https://example.com' } },
          { id: 'approve', type: 'approval', config: {} },
        ],
        edges: [{ from: 'fetch', to: 'approve', condition: 'output.ok' }],
      },
    })).toEqual({
      id: 'billing',
      name: 'Billing recovery',
      nodes: [
        { id: 'fetch', type: 'http', config: { url: 'https://example.com' } },
        { id: 'approve', type: 'approval', config: {} },
      ],
      edges: [{ from: 'fetch', to: 'approve', condition: 'output.ok' }],
    })
  })

  it('fails closed instead of drawing partial or ambiguous historical snapshots', () => {
    const run = (workflow: unknown) => ({ workflow })
    expect(getRunWorkflowSnapshot(run({ nodes: 'truncated', edges: [] }))).toBeNull()
    expect(getRunWorkflowSnapshot(run({
      nodes: [{ id: 'a', type: 'noop', config: {} }],
      edges: [{ from: 'a', to: 'missing' }],
    }))).toBeNull()
    expect(getRunWorkflowSnapshot(run({
      nodes: [
        { id: 'duplicate', type: 'noop', config: {} },
        { id: 'duplicate', type: 'http', config: {} },
      ],
      edges: [],
    }))).toBeNull()
  })

  it('classifies current and legacy waiting metadata with stable timing fallbacks', () => {
    expect(getRunWaitingInfo({
      nodeId: 'approve',
      status: 'waiting',
      startedAt: '2026-07-12T10:00:00.000Z',
      stateJson: {
        waiting: {
          kind: 'approval',
          title: 'Approve refund',
          description: 'Check the evidence',
          waitingSince: '2026-07-12T10:01:00.000Z',
          deadlineAt: '2026-07-12T10:10:00.000Z',
          assignee: 'operator-2',
          onTimeout: 'escalate',
          escalateTo: 'operator-2',
          timeoutState: 'escalated',
          escalatedFrom: 'operator-1',
        },
      },
    })).toEqual({
      kind: 'approval',
      title: 'Approve refund',
      description: 'Check the evidence',
      waitingSince: '2026-07-12T10:01:00.000Z',
      wakeAt: null,
      deadlineAt: '2026-07-12T10:10:00.000Z',
      assignee: 'operator-2',
      onTimeout: 'escalate',
      escalateTo: 'operator-2',
      timeoutState: 'escalated',
      escalatedFrom: 'operator-1',
    })
    expect(getRunWaitingInfo({
      nodeId: 'pause',
      status: 'waiting',
      startedAt: '2026-07-12T10:00:00.000Z',
      stateJson: { waiting: { reason: 'Waiting for absolute time', wakeAt: '2026-07-12T11:00:00.000Z' } },
    })).toMatchObject({ kind: 'timer', waitingSince: '2026-07-12T10:00:00.000Z' })
  })

  it('uses the latest valid node finish as the terminal boundary', () => {
    expect(getRunFinishedAt([
      { nodeId: 'a', status: 'succeeded', finishedAt: '2026-07-12T10:00:02.000Z' },
      { nodeId: 'b', status: 'failed', finishedAt: '2026-07-12T10:00:05.000Z' },
      { nodeId: 'c', status: 'skipped', finishedAt: 'bad' },
    ])).toBe('2026-07-12T10:00:05.000Z')
  })

  it('prefers the persisted terminal run event timestamp when available', () => {
    expect(getRunTerminalAt([
      { id: '3', type: 'run.cancelled', createdAt: '2026-07-12T10:00:09.000Z' },
      { id: '1', type: 'run.started', createdAt: '2026-07-12T10:00:00.000Z' },
      { id: '2', type: 'run.failed', createdAt: '2026-07-12T10:00:08.000Z' },
    ])).toBe('2026-07-12T10:00:09.000Z')
    expect(getRunTerminalAt([{ id: '1', type: 'node.failed', createdAt: '2026-07-12T10:00:08.000Z' }])).toBeNull()
  })

  it('reads a tool approval only when every binding field is present', () => {
    const waiting = { kind: 'tool_approval', reason: 'Waiting for human approval', approvalId: 'a1', tool: 'slack.post', params: { text: 'hi' }, paramsDigest: 'd1' }
    const node = { nodeId: 'post', status: 'waiting', stateJson: { waiting } }
    expect(getRunWaitingInfo(node).kind).toBe('tool_approval')
    expect(getToolApprovalRequest(node)).toEqual({ approvalId: 'a1', tool: 'slack.post', params: { text: 'hi' }, paramsDigest: 'd1', maskedPaths: [], requesterIds: [], eligibleApprovers: null, requiredApprovals: 1 })
    const { paramsDigest: _, ...unbound } = waiting
    expect(getToolApprovalRequest({ nodeId: 'post', status: 'waiting', stateJson: { waiting: unbound } })).toBeNull()
    expect(getToolApprovalRequest({ nodeId: 'gate', status: 'waiting', stateJson: { waiting: { kind: 'approval' } } })).toBeNull()
  })
})

describe('waitsForPerson', () => {
  const node = (status: string, waiting: Record<string, unknown> | null) => ({ id: 'r', runId: 'run', nodeId: 'n', status, stateJson: waiting ? { waiting } : null })

  it('is true only for a waiting approval, tool approval or form', () => {
    expect(['approval', 'tool_approval', 'human_form'].map(kind => waitsForPerson(node('waiting', { kind })))).toEqual([true, true, true])
    expect(waitsForPerson(node('waiting', { kind: 'timer' }))).toBe(false)
    expect(waitsForPerson(node('waiting', { kind: 'subworkflow' }))).toBe(false)
    expect(waitsForPerson(node('succeeded', { kind: 'approval' }))).toBe(false)
  })
})

describe('step titles and person deadlines', () => {
  it('names a step by its snapshot label, else by its id spelled as words', () => {
    const title = getRunStepTitles({
      id: 'r', status: 'running',
      inputJson: { workflow: { nodes: [{ id: 'get_charge', label: ' Get charge ' }, { id: 'refund', label: '' }, 'junk'] } },
    } as RunSummary)
    expect(title('get_charge')).toBe('Get charge')
    expect(title('refund')).toBe('Refund')
    expect(title('notify-billing_team')).toBe('Notify billing team')
    expect(title('callApiNow')).toBe('Call API now')
    expect(title('__')).toBe('__')
    expect(getRunStepTitles(null)('x_y')).toBe('X y')
  })

  it('takes the soonest deadline among waits a person decides, skipping escalated and timer waits', () => {
    const wait = (nodeId: string, waiting: Record<string, unknown>): RunNode => ({ nodeId, status: 'waiting', stateJson: { waiting } })
    expect(nearestPersonDeadline([
      wait('timer', { kind: 'timer', wakeAt: '2026-11-30T10:01:00Z', deadlineAt: '2026-11-30T10:01:00Z' }),
      wait('late', { kind: 'approval', deadlineAt: '2026-11-30T10:30:00Z' }),
      wait('soon', { kind: 'tool_approval', deadlineAt: '2026-11-30T10:20:00Z' }),
      wait('moved', { kind: 'approval', deadlineAt: '2026-11-30T10:05:00Z', timeoutState: 'escalated' }),
      { nodeId: 'done', status: 'succeeded', stateJson: { waiting: { kind: 'approval', deadlineAt: '2026-11-30T10:02:00Z' } } },
    ])).toBe('2026-11-30T10:20:00Z')
    expect(nearestPersonDeadline([wait('open', { kind: 'approval' })])).toBeNull()
  })
})
