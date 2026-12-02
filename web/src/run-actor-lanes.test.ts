import { describe, expect, it } from 'vitest'

import { axisEnd, axisTicks, layoutActorLanes, placeLaneItems, projectActorLanes, type LaneItem, type RunActivityEntry } from './run-actor-lanes'
import type { RunMap } from './run-map'
import { mapNode, waitingLease, RUN_ORIGIN } from './test/run-lanes-fixture'
import type { RunEvent, RunNode } from './types'

const T0 = Date.parse('2026-11-30T10:02:10Z')
const at = (seconds: number) => new Date(T0 + seconds * 1000).toISOString()
const engine = { kind: 'system', id: 'system:engine' } as const

function event(id: string, type: string, seconds: number, nodeId: string | null = null, actor: RunEvent['actor'] = engine): RunEvent {
  return { id, type, nodeId, createdAt: at(seconds), actor }
}

const events: RunEvent[] = [
  event('e1', 'run.started', 0, null, { kind: 'system', id: 'system:webhook' }),
  event('e2', 'node.running', 2, 'get_charge'),
  event('e3', 'node.succeeded', 3, 'get_charge'),
  event('e4', 'node.running', 28, 'triage'),
  event('e5', 'agent.tool.started', 29, 'triage', { kind: 'agent_step', id: 'agent-step:triage' }),
  event('e6', 'agent.tool.started', 30, 'triage', { kind: 'agent_step', id: 'agent-step:triage' }),
  event('e7', 'node.succeeded', 31, 'triage'),
  event('e8', 'node.running', 32, 'refund'),
  event('e9', 'node.waiting', 33, 'refund'),
]

const waitingRefund: RunNode = {
  nodeId: 'refund', status: 'waiting', startedAt: at(32), attempts: 1,
  stateJson: { waiting: { kind: 'tool_approval', approvalId: 'a1', tool: 'stripe.refund', paramsDigest: 'd', params: {}, eligibleApprovers: 3, waitingSince: at(33), deadlineAt: at(33 + 1800), onTimeout: 'auto_reject' } },
}

const nodes: RunNode[] = [
  { nodeId: 'get_charge', status: 'succeeded', startedAt: at(2), finishedAt: at(3), attempts: 1 },
  { nodeId: 'triage', status: 'succeeded', startedAt: at(28), finishedAt: at(31), attempts: 1 },
  waitingRefund,
  { nodeId: 'notify', status: 'pending', attempts: 0 },
]

const map: RunMap = {
  run: { id: 'run-1', status: 'running', workflowVersionId: 'v', parentRunId: null, ...RUN_ORIGIN },
  nodes: [
    mapNode('get_charge', 'transform'),
    mapNode('triage', 'agent'),
    mapNode('refund', 'tool', waitingLease(3)),
    mapNode('notify', 'transform'),
  ],
  lanes: [{ nodeId: 'triage', kind: 'agent', truncated: false, steps: [{ type: 'agent.started', at: at(28), name: 'triage-agent' }] }],
  sessions: [], requireSecondPerson: false,
  totals: { costUsd: 0, tokens: 0 },
}

const activity: RunActivityEntry[] = [
  { id: 'c1', kind: 'mcp_call', at: at(60), actor: { kind: 'agent', id: 'agent:ops', name: 'ops-claude' }, tool: 'runs.get', write: false, allowed: true, askedBy: null, mode: null },
  { id: 'q1', kind: 'ask_answer', at: at(90), actor: { kind: 'ai', id: 'ai:janusly', name: null }, tool: null, write: null, allowed: null, askedBy: { kind: 'person', id: 'ana', name: 'ana@example.com' }, mode: 'fallback' },
]

const run = { status: 'running', createdAt: at(0), replayMode: null }
const now = T0 + 134_000

describe('projectActorLanes', () => {
  it('draws one lane per actor in the order of the run detail', () => {
    const timeline = projectActorLanes({ run, events, nodes, map, activity, now })
    expect(timeline.lanes.map(lane => [lane.kind, lane.id, lane.name, lane.role])).toEqual([
      ['system', 'system', null, null],
      ['agent_step', 'triage', 'triage-agent', 'inRun'],
      ['people', 'people', null, null],
      ['agent', 'agent:ops', 'ops-claude', 'watching'],
      ['ai', 'ai:janusly', null, null],
    ])
    expect(timeline.startMs).toBe(T0)
    expect(timeline.nowMs).toBe(now)
  })

  it('moves a write step that waits for a person into the People lane and links its request', () => {
    const [system, agent, people] = projectActorLanes({ run, events, nodes, map, activity, now }).lanes
    expect(system!.items.map(item => item.kind)).toEqual(['trigger', 'step', 'asksWrite', 'next'])
    expect(system!.items.find(item => item.kind === 'step')).toMatchObject({ nodeId: 'get_charge' })
    expect(system!.items.at(-1)).toMatchObject({ kind: 'next', nodeIds: ['notify'] })
    const asks = system!.items.find(item => item.kind === 'asksWrite')
    const wait = people!.items[0]
    expect(wait).toMatchObject({ kind: 'wait', nodeId: 'refund', at: T0 + 33_000, until: now, deciders: 3, onTimeout: 'auto_reject' })
    expect(asks).toMatchObject({ at: T0 + 33_000, waitKey: wait!.key })
    expect(agent!.items).toEqual([expect.objectContaining({ kind: 'plan', reads: 2, at: T0 + 28_000, until: T0 + 31_000 })])
  })

  it('draws a live wait from its row when its node.waiting event is not loaded', () => {
    const page = events.filter(item => item.id !== 'e9')
    const [system, , people] = projectActorLanes({ run, events: page, nodes, map, activity, now }).lanes
    const wait = people!.items[0]
    expect(wait).toMatchObject({ kind: 'wait', nodeId: 'refund', at: T0 + 33_000, until: now })
    expect(system!.items.find(item => item.kind === 'asksWrite')).toMatchObject({ at: T0 + 33_000, waitKey: wait!.key })
  })

  it('does not call an approval wait that ended without a decision approved', () => {
    const failed = [event('a1', 'node.running', 1, 'gate'), event('a2', 'node.waiting', 2, 'gate'), event('a3', 'node.failed', 9, 'gate')]
    const gateMap = { ...map, nodes: [mapNode('gate', 'approval')], lanes: [] }
    const timeline = projectActorLanes({ run: { ...run, status: 'failed' }, events: failed, nodes: [{ nodeId: 'gate', status: 'failed', startedAt: at(1), finishedAt: at(9), attempts: 1 }], map: gateMap, activity: [], now })
    expect(timeline.lanes.find(lane => lane.kind === 'people')).toBeUndefined()
  })

  it('records who decided a closed wait, and a person who started the run', () => {
    const closed = [
      ...events.slice(1),
      event('p0', 'run.started', 0, null, { kind: 'person', id: 'marco' }),
      event('e10', 'tool_approval.approved', 50, 'refund', { kind: 'person', id: 'jon' }),
      event('e11', 'node.running', 51, 'refund'),
      event('e12', 'node.write.attempted', 51.5, 'refund'),
      event('e13', 'node.succeeded', 52, 'refund'),
    ]
    const done = nodes.map(node => node.nodeId === 'refund' ? { ...node, status: 'succeeded', finishedAt: at(52), stateJson: null } : node)
    const timeline = projectActorLanes({ run: { ...run, status: 'succeeded' }, events: closed, nodes: done, map, activity: [], now })
    const people = timeline.lanes.find(lane => lane.kind === 'people')!
    expect(people.items).toEqual([
      expect.objectContaining({ kind: 'act', act: 'started', actorId: 'marco' }),
      expect.objectContaining({ kind: 'decided', outcome: 'approved', actorId: 'jon', at: T0 + 33_000, until: T0 + 50_000 }),
    ])
    const system = timeline.lanes[0]!
    expect(system.items.map(item => item.kind)).toEqual(['step', 'step', 'writeAttempt'])
    expect(timeline.nowMs).toBeNull()
    expect(timeline.lastMs).toBe(T0 + 52_000)
  })

  it('keeps timer waits with the system and leaves People out when nobody waited', () => {
    const timerEvents = [event('t1', 'node.running', 1, 'sleep'), event('t2', 'node.waiting', 2, 'sleep'), event('t3', 'node.resumed', 9, 'sleep'), event('t4', 'node.succeeded', 10, 'sleep')]
    const timeline = projectActorLanes({
      run: { ...run, status: 'succeeded' }, events: timerEvents,
      nodes: [{ nodeId: 'sleep', status: 'succeeded', startedAt: at(1), finishedAt: at(10) }],
      map: { ...map, nodes: [mapNode('sleep', 'delay')], lanes: [] }, activity: [], now,
    })
    expect(timeline.lanes.map(lane => lane.kind)).toEqual(['system'])
    expect(timeline.lanes[0]!.items).toEqual([expect.objectContaining({ kind: 'step', nodeId: 'sleep', until: T0 + 10_000 })])
  })

  it('says a test run would ask a person instead of waiting', () => {
    const done = nodes.map(node => node.nodeId === 'refund' ? { ...node, status: 'succeeded', stateJson: null, finishedAt: at(34) } : node)
    const timeline = projectActorLanes({ run: { ...run, status: 'succeeded', replayMode: 'validation' }, events, nodes: done, map, activity: [], now })
    expect(timeline.validation).toBe(true)
    expect(timeline.lanes.find(lane => lane.kind === 'people')!.items).toEqual([expect.objectContaining({ kind: 'wouldAsk', nodeId: 'refund' })])
  })

  it('says a test run would ask a person only for a write a person approves first', () => {
    const done = nodes.map(node => node.nodeId === 'refund' ? { ...node, status: 'succeeded', stateJson: null, finishedAt: at(34) } : node)
    const plainWrite = { ...map, nodes: map.nodes.map(node => node.nodeId === 'refund' ? { ...node, writeLease: { ...waitingLease(3), waitingForPerson: false, asksPerson: false } } : node) }
    const timeline = projectActorLanes({ run: { ...run, status: 'succeeded', replayMode: 'validation' }, events, nodes: done, map: plainWrite, activity: [], now })
    expect(timeline.lanes.find(lane => lane.kind === 'people')).toBeUndefined()
  })

  it('ends a wait the run was cancelled during as not decided', () => {
    const cancelled = [...events, event('c1', 'run.cancelled', 60, null, { kind: 'person', id: 'ana' })]
    const rows = nodes.map(node => node.nodeId === 'refund' ? { ...node, status: 'cancelled' } : node)
    const people = projectActorLanes({ run: { ...run, status: 'cancelled' }, events: cancelled, nodes: rows, map, activity: [], now }).lanes.find(lane => lane.kind === 'people')!
    expect(people.items).toEqual([
      expect.objectContaining({ kind: 'decided', nodeId: 'refund', outcome: 'undecided', at: T0 + 33_000, until: T0 + 60_000 }),
      expect.objectContaining({ kind: 'act', act: 'cancelled', actorId: 'ana' }),
    ])
  })

  it('names an agent client that acted in the run, not only watched it', () => {
    const timeline = projectActorLanes({
      run, events: [event('s', 'run.started', 0, null, { kind: 'agent', id: 'agent:ops' })], nodes: [], map: null, activity, now,
    })
    expect(timeline.lanes.find(lane => lane.kind === 'agent')).toMatchObject({ id: 'agent:ops', name: 'ops-claude', role: 'inRun' })
  })
})

describe('axis', () => {
  it('ends a live axis past the now-line and a finished one just past its last event', () => {
    expect(axisEnd({ startMs: 0, lastMs: 840, nowMs: 840 })).toBe(1000)
    expect(axisEnd({ startMs: 0, lastMs: 1000, nowMs: null })).toBe(1040)
  })

  it('picks round ticks inside the span', () => {
    expect(axisTicks(T0, T0 + 134_000, 5)).toEqual([T0 + 20_000, T0 + 50_000, T0 + 80_000, T0 + 110_000])
    expect(axisTicks(0, 29, 3)).toEqual([0, 10, 20])
    expect(axisTicks(5, 5)).toEqual([5])
  })
})

describe('placeLaneItems', () => {
  const step = (key: string, ms: number): LaneItem => ({ kind: 'step', key, at: ms, until: ms, nodeId: key, status: 'succeeded' })

  it('moves an overlapping item after the previous one while it fits', () => {
    const placed = placeLaneItems([step('a', 0), step('b', 10)], 0, 1000, () => 0.2)
    expect(placed.map(entry => [entry.item.key, entry.merged.length])).toEqual([['a', 0], ['b', 0]])
    expect(placed[1]!.left).toBeCloseTo(0.212)
  })

  it('shares one pill when there is no room left', () => {
    const placed = placeLaneItems([step('a', 900), step('b', 950)], 0, 1000, () => 0.2)
    expect(placed).toHaveLength(1)
    expect(placed[0]).toMatchObject({ left: 0.8, merged: [expect.objectContaining({ key: 'b' })] })
  })

  it('keeps a wait on its own and before the now-line, shrinking what it covers to a dot', () => {
    const wait: LaneItem = { kind: 'wait', key: 'w', at: 700, until: 840, nodeId: 'n', deadlineAt: null, since: null, onTimeout: null, deciders: null }
    const placed = placeLaneItems([step('a', 500), wait], 0, 1000, item => (item.kind === 'wait' ? 0.5 : 0.2), { nowFraction: 0.84, dotWidth: 0.02 })
    expect(placed[0]).toMatchObject({ compact: true, width: 0.02 })
    expect(placed[1]!.left + placed[1]!.width).toBeCloseTo(0.832)
  })

  it('folds parallel waits into one pill and lets a person act inside a wait join it', () => {
    const wait = (key: string, ms: number): LaneItem => ({ kind: 'wait', key, at: ms, until: 840, nodeId: key, deadlineAt: null, since: null, onTimeout: null, deciders: null })
    const act: LaneItem = { kind: 'act', key: 'act', at: 600, act: 'redrove', nodeId: 'x', actorId: 'ana' }
    const placed = placeLaneItems([wait('w1', 300), wait('w2', 350), act], 0, 1000, () => 0.3, { nowFraction: 0.84 })
    expect(placed).toHaveLength(1)
    expect(placed[0]!.merged.map(item => item.key)).toEqual(['w2', 'act'])
  })

  it('pins the next steps to the end of the track', () => {
    const next: LaneItem = { kind: 'next', key: 'n', at: 840, nodeIds: ['notify'] }
    expect(placeLaneItems([next], 0, 1000, () => 0.15, { nowFraction: 0.84 })[0]).toMatchObject({ left: 0.85, width: 0.15 })
  })
})

describe('layoutActorLanes', () => {
  const timeline = projectActorLanes({ run, events, nodes, map, activity, now })

  it('keeps the now-line clear of the next steps on a wide track', () => {
    const layout = layoutActorLanes(timeline, 600, () => 90)
    expect(layout.nowFraction).toBeCloseTo(1 - (90 + 16) / 600)
    expect(layout.placed[0]!.at(-1)).toMatchObject({ item: expect.objectContaining({ kind: 'next' }), left: 0.85 })
    expect(layout.ticks.length).toBeGreaterThanOrEqual(3)
  })

  it('leaves the next steps out where they would push the now-line too far left', () => {
    const layout = layoutActorLanes(timeline, 200, () => 90)
    expect(layout.nowFraction).toBe(0.84)
    expect(layout.placed[0]!.some(entry => entry.item.kind === 'next')).toBe(false)
  })

  it('has no now-line once the run has finished', () => {
    const finished = projectActorLanes({ run: { ...run, status: 'succeeded' }, events, nodes, map, activity, now })
    expect(layoutActorLanes(finished, 600, () => 90).nowFraction).toBeNull()
  })
})
