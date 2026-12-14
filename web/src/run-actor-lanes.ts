/**
 * One lane per actor for a run's Timeline tab: the system, each agent step,
 * people, agents watching through MCP and Janusly AI, on one time axis.
 *
 * Invariants:
 * - Every item comes from stored run events, the run map or the run activity
 *   read; nothing is inferred from the workflow definition.
 * - A step that waits for a person leaves the system lane at its wait: the wait
 *   itself sits in the People lane, and a write step's request links to it.
 */

import type { ApiResponse } from './lib/api-types.generated'
import { isTerminalRunStatus } from './lib/status'
import { agentStepName, isAgentStepType, type RunMap } from './run-map'
import { getRunWaitingInfo, getToolApprovalRequest, isPersonWaitKind, waitsForPerson } from './run-observability'
import { byCreatedAt, firstStart, projectRunSteps, toMs } from './run-steps'
import type { RunEvent, RunEventActor, RunNode, RunSummary } from './types'

export type RunActivityEntry = ApiResponse<'GET /runs/{runId}/activity'>['entries'][number]

export type LaneKind = 'system' | 'agent_step' | 'people' | 'agent' | 'ai'

export type LaneItem =
  | { kind: 'step'; key: string; at: number; until: number; nodeId: string; status: string }
  | { kind: 'trigger'; key: string; at: number; source: string }
  | { kind: 'next'; key: string; at: number; nodeIds: string[] }
  | { kind: 'plan'; key: string; at: number; until: number; nodeId: string; reads: number; status: string }
  | { kind: 'asksWrite'; key: string; at: number; nodeId: string; waitKey: string | null }
  | { kind: 'writeAttempt'; key: string; at: number; nodeId: string }
  | { kind: 'wait'; key: string; at: number; until: number; nodeId: string; deadlineAt: string | null; since: string | null; onTimeout: string | null; deciders: number | null }
  | { kind: 'decided'; key: string; at: number; until: number; nodeId: string; outcome: DecisionOutcome; actorId: string | null }
  | { kind: 'wouldAsk'; key: string; at: number; nodeId: string }
  | { kind: 'act'; key: string; at: number; act: ActorAct; nodeId: string | null; actorId: string }
  | { kind: 'call'; key: string; at: number; tool: string; write: boolean; allowed: boolean }
  | { kind: 'answer'; key: string; at: number; askedBy: RunActivityEntry['askedBy'] }

export type DecisionOutcome = 'approved' | 'denied' | 'answered' | 'expired' | 'undecided'
export type ActorAct = 'started' | 'cancelled' | 'redrove'

export type ActorLane = {
  key: string
  kind: LaneKind
  /** Stored actor id, or the step's node id for an agent step. */
  id: string
  /** Server-given display name; null when only the id is known. */
  name: string | null
  role: 'inRun' | 'watching' | null
  items: LaneItem[]
}

export type ActorTimeline = {
  startMs: number
  /** The latest instant with data: now while the run is live. */
  lastMs: number
  /** Set while the run is live: the labelled now-line sits here. */
  nowMs: number | null
  validation: boolean
  lanes: ActorLane[]
}

const PEOPLE_STEP_TYPES = new Set(['approval', 'human_form'])
const DECISION_OUTCOME: Record<string, DecisionOutcome> = {
  'tool_approval.approved': 'approved',
  'tool_approval.denied': 'denied',
  'tool_approval.expired': 'expired',
  'approval.auto_rejected': 'expired',
  'approval.timed_out': 'expired',
}
const WAIT_CLOSERS = new Set([...Object.keys(DECISION_OUTCOME), 'node.resumed', 'node.running', 'node.failed', 'node.succeeded', 'node.skipped', 'node.cancelled'])
const ACTS: Record<string, ActorAct> = { 'run.started': 'started', 'run.cancelled': 'cancelled', 'node.redriven': 'redrove' }
const TICK_STEPS_MS = [1, 2, 5, 10, 20, 50, 100, 200, 500, 1e3, 2e3, 5e3, 1e4, 15e3, 3e4, 6e4, 12e4, 3e5, 6e5, 9e5, 18e5, 36e5, 72e5, 216e5, 432e5, 864e5]

function actorOf(event: RunEvent): RunEventActor {
  return event.actor ?? { kind: 'system', id: 'system:engine' }
}

/** Evenly spaced round instants inside [start, end]. */
export function axisTicks(startMs: number, endMs: number, target = 5): number[] {
  const span = endMs - startMs
  if (!(span > 0)) return [startMs]
  const step = TICK_STEPS_MS.find(candidate => span / candidate <= target) ?? span / target
  const ticks: number[] = []
  for (let tick = Math.ceil(startMs / step) * step; tick <= endMs && ticks.length < target + 1; tick += step) ticks.push(tick)
  return ticks
}

type TimedEvent = { event: RunEvent; ms: number | null; index: number }
type Window = { at: number; until: number | null; closer: RunEvent | null }

/** Each stretch a node spent waiting, closed by the first event that moved it on. */
function waitWindows(events: readonly TimedEvent[]): Window[] {
  const windows: Window[] = []
  for (const { event, ms } of events) {
    const open = windows.at(-1)
    if (event.type === 'node.waiting' && ms !== null) {
      if (!open || open.until !== null) windows.push({ at: ms, until: null, closer: null })
    } else if (open && open.until === null && WAIT_CLOSERS.has(event.type)) {
      open.until = ms ?? open.at
      open.closer = event
    }
  }
  return windows
}

function decisionOutcome(closer: RunEvent, nodeType: string | undefined): DecisionOutcome {
  return DECISION_OUTCOME[closer.type] ?? (nodeType === 'human_form' ? 'answered' : 'approved')
}

type ProjectInput = {
  run: Pick<RunSummary, 'status' | 'createdAt' | 'replayMode'>
  events: readonly RunEvent[]
  nodes: readonly RunNode[]
  map: RunMap | null
  activity: readonly RunActivityEntry[]
  now: number
}

/** The actor lanes of one run, ordered system, agent steps, people, watching agents, Janusly AI. */
export function projectActorLanes({ run, events, nodes, map, activity, now }: ProjectInput): ActorTimeline {
  const chronological = byCreatedAt(events)
  const live = !isTerminalRunStatus(run.status) && !isTerminalRunStatus(map?.run.status)
  const mapNodes = new Map((map?.nodes ?? []).map(node => [node.nodeId, node]))
  const rows = new Map(nodes.map(node => [node.nodeId, node]))
  const steps = projectRunSteps(chronological, nodes)
  const validation = Boolean(run.replayMode)

  let startMs = toMs(run.createdAt) ?? Number.POSITIVE_INFINITY
  let lastMs = Number.NEGATIVE_INFINITY
  const byNode = new Map<string, TimedEvent[]>()
  const system: LaneItem[] = []
  const people: LaneItem[] = []
  const agentSteps: Array<[string, LaneItem[]]> = []
  const clients = new Map<string, { name: string | null; items: LaneItem[] }>()
  const ai: LaneItem[] = []
  const clientLane = (id: string, name: string | null = null) => {
    const lane = clients.get(id) ?? { name, items: [] }
    lane.name ??= name
    clients.set(id, lane)
    return lane.items
  }

  chronological.forEach((event, index) => {
    const ms = toMs(event.createdAt)
    if (ms !== null) {
      startMs = Math.min(startMs, ms)
      lastMs = Math.max(lastMs, ms)
    }
    if (event.nodeId) byNode.set(event.nodeId, [...(byNode.get(event.nodeId) ?? []), { event, ms, index }])
    // Who started, cancelled or redrove the run sits in that actor's own lane.
    const act = ACTS[event.type]
    if (!act || ms === null) return
    const actor = actorOf(event)
    const key = `act:${index}`
    if (actor.kind === 'system') {
      if (act === 'started') system.push({ kind: 'trigger', key, at: ms, source: actor.id.replace(/^system:/, '') })
      return
    }
    const item: LaneItem = { kind: 'act', key, at: ms, act, nodeId: event.nodeId ?? null, actorId: actor.id }
    if (actor.kind === 'person') people.push(item)
    else if (actor.kind === 'agent') clientLane(actor.id).push(item)
    else if (actor.kind === 'ai') ai.push(item)
  })
  const runEnd = live ? now : Number.isFinite(lastMs) ? lastMs : now

  for (const step of steps.steps) {
    const nodeId = step.nodeId
    const type = mapNodes.get(nodeId)?.type
    const row = rows.get(nodeId)
    const lease = mapNodes.get(nodeId)?.writeLease ?? null
    const nodeEvents = byNode.get(nodeId) ?? []
    const first = firstStart(step)
    const openWait = row && waitsForPerson(row) ? row : null
    const windows = waitWindows(nodeEvents)
    // The row is the authority for a live wait whose node.waiting event is not on the loaded page.
    if (openWait && windows.at(-1)?.until !== null) {
      windows.push({ at: toMs(getRunWaitingInfo(openWait).waitingSince) ?? now, until: null, closer: null })
    }
    const asksPersonKind = PEOPLE_STEP_TYPES.has(type ?? '') || (row !== undefined && isPersonWaitKind(getRunWaitingInfo(row).kind))
    // A wait still open on a finished run (cancelled while waiting) ended undecided with the run.
    const personWaits = windows.filter(window => window.closer === null
      ? window.until === null && (openWait !== null || (!live && asksPersonKind))
      : window.closer.type in DECISION_OUTCOME || actorOf(window.closer).kind === 'person'
        || (PEOPLE_STEP_TYPES.has(type ?? '') && window.closer.type === 'node.resumed'))
    const waitStart = personWaits.at(-1)?.at ?? now
    const workEnd = openWait ? waitStart : step.attempts.at(-1)?.finishedAt ?? runEnd

    personWaits.forEach((window, index) => {
      const key = `wait:${nodeId}:${index}`
      if (window.until === null && openWait) {
        const info = getRunWaitingInfo(openWait)
        people.push({
          kind: 'wait', key, at: window.at, until: runEnd, nodeId,
          deadlineAt: info.deadlineAt, since: info.waitingSince, onTimeout: info.onTimeout,
          deciders: lease?.deciders ?? getToolApprovalRequest(openWait)?.eligibleApprovers ?? null,
        })
      } else if (window.closer) {
        const closer = actorOf(window.closer)
        people.push({
          kind: 'decided', key, at: window.at, until: window.until ?? window.at, nodeId,
          outcome: decisionOutcome(window.closer, type),
          actorId: closer.kind === 'person' ? closer.id : null,
        })
      } else {
        people.push({ kind: 'decided', key, at: window.at, until: Math.max(window.at, runEnd), nodeId, outcome: 'undecided', actorId: null })
      }
    })
    if (validation && lease?.asksPerson && first !== null) people.push({ kind: 'wouldAsk', key: `would:${nodeId}`, at: first, nodeId })

    // A step that asks a person before it writes is drawn as that request, linked to the wait.
    const asks = openWait !== null && lease !== null
    const writes: LaneItem[] = []
    let calls = 0
    for (const { event, ms, index } of nodeEvents) {
      if (event.type.endsWith('.tool.started')) calls += 1
      else if (event.type.endsWith('.write.attempted') && ms !== null) writes.push({ kind: 'writeAttempt', key: `write:${nodeId}:${index}`, at: ms, nodeId })
    }
    if (asks) writes.push({ kind: 'asksWrite', key: `asks:${nodeId}`, at: waitStart, nodeId, waitKey: `wait:${nodeId}:${personWaits.length - 1}` })

    if (isAgentStepType(type)) {
      const items: LaneItem[] = first === null ? [] : [{
        kind: 'plan', key: `plan:${nodeId}`, at: first, until: Math.max(first, workEnd), nodeId,
        reads: Math.max(0, calls - writes.filter(item => item.kind === 'writeAttempt').length), status: step.status,
      }]
      agentSteps.push([nodeId, [...items, ...writes]])
      continue
    }
    if (PEOPLE_STEP_TYPES.has(type ?? '')) continue
    if (first !== null && !asks) system.push({ kind: 'step', key: `step:${nodeId}`, at: first, until: Math.max(first, workEnd), nodeId, status: step.status })
    system.push(...writes)
  }

  const next = live
    ? nodes.filter(row => (row.status === 'pending' || row.status === 'queued') && !row.startedAt).map(row => row.nodeId)
    : []
  if (next.length > 0) system.push({ kind: 'next', key: 'next', at: now, nodeIds: next })

  for (const entry of activity) {
    const at = toMs(entry.at)
    if (at === null) continue
    if (entry.kind === 'ask_answer') ai.push({ kind: 'answer', key: `answer:${entry.id}`, at, askedBy: entry.askedBy })
    else if (entry.actor.id) {
      clientLane(entry.actor.id, entry.actor.name).push({
        kind: 'call', key: `call:${entry.id}`, at, tool: entry.tool ?? '', write: entry.write === true, allowed: entry.allowed !== false,
      })
    }
  }

  const byStart = (a: LaneItem, b: LaneItem) => a.at - b.at
  const lanes: ActorLane[] = [{ key: 'system', kind: 'system', id: 'system', name: null, role: null, items: system.sort(byStart) }]
  for (const [nodeId, items] of agentSteps.sort((a, b) => (a[1][0]?.at ?? 0) - (b[1][0]?.at ?? 0))) {
    lanes.push({ key: `step:${nodeId}`, kind: 'agent_step', id: nodeId, name: agentStepName(map, nodeId), role: 'inRun', items: items.sort(byStart) })
  }
  if (people.length > 0) lanes.push({ key: 'people', kind: 'people', id: 'people', name: null, role: null, items: people.sort(byStart) })
  for (const [id, lane] of clients) {
    const watching = lane.items.every(item => item.kind === 'call' && !item.write)
    lanes.push({ key: `agent:${id}`, kind: 'agent', id, name: lane.name, role: watching ? 'watching' : 'inRun', items: lane.items.sort(byStart) })
  }
  if (ai.length > 0) lanes.push({ key: 'ai', kind: 'ai', id: 'ai:janusly', name: null, role: null, items: ai.sort(byStart) })

  for (const lane of lanes) {
    for (const item of lane.items) {
      startMs = Math.min(startMs, item.at)
      lastMs = Math.max(lastMs, item.at)
    }
  }
  if (!Number.isFinite(startMs)) startMs = now
  lastMs = live ? Math.max(startMs, now) : Math.max(startMs, runEnd, lastMs)
  return { startMs, lastMs, nowMs: live ? now : null, validation, lanes }
}

/** Where the now-line sits on a live run's axis, leaving room for what comes next. */
export const NOW_FRACTION = 0.84
/** On a track too narrow to keep the now-line this far right, the next steps are left out. */
const MIN_NOW_FRACTION = 0.6
const NEXT_GAP_PX = 16
const TICK_PX = 96
const DOT_PX = 16

/** The axis end: past the now-line by enough room for the next steps, or just past the last event. */
export function axisEnd(timeline: Pick<ActorTimeline, 'startMs' | 'lastMs' | 'nowMs'>, nowFraction = NOW_FRACTION): number {
  const span = Math.max(1, timeline.lastMs - timeline.startMs)
  return timeline.nowMs !== null ? timeline.startMs + span / nowFraction : timeline.lastMs + Math.max(1, span * 0.04)
}

export type ActorLanesLayout = {
  ticks: number[]
  endMs: number
  /** Track fraction of the now-line; null once the run has finished. */
  nowFraction: number | null
  placed: PlacedItem[][]
}

/** Lays the lanes out on a track `trackPx` wide; `pillPx` is the width an item's label needs. */
export function layoutActorLanes(
  timeline: ActorTimeline,
  trackPx: number,
  pillPx: (item: LaneItem, lane: LaneKind) => number,
): ActorLanesLayout {
  const width = Math.max(1, trackPx)
  const next = timeline.lanes[0]?.items.find(item => item.kind === 'next')
  const nextAt = next ? 1 - (pillPx(next, 'system') + NEXT_GAP_PX) / width : NOW_FRACTION
  const showNext = nextAt >= MIN_NOW_FRACTION
  const nowFraction = timeline.nowMs === null ? null : showNext ? Math.min(NOW_FRACTION, nextAt) : NOW_FRACTION
  const endMs = axisEnd(timeline, nowFraction ?? undefined)
  return {
    ticks: axisTicks(timeline.startMs, timeline.lastMs, Math.max(3, Math.round(width * (nowFraction ?? 1) / TICK_PX))),
    endMs,
    nowFraction,
    placed: timeline.lanes.map(lane => placeLaneItems(
      showNext ? lane.items : lane.items.filter(item => item.kind !== 'next'),
      timeline.startMs, endMs,
      item => pillPx(item, lane.kind) / width,
      { nowFraction, dotWidth: DOT_PX / width },
    )),
  }
}

export type PlacedItem = {
  item: LaneItem
  /** Fractions of the track width. */
  left: number
  width: number
  /** Items drawn as one pill because they overlap at this scale. */
  merged: LaneItem[]
  /** Drawn as a dot because the next item needs its room. */
  compact: boolean
}

const GAP = 0.012
/** Pills stop just short of the now-line. */
const NOW_CLEARANCE = 0.008
const EPSILON = 0.002
const KEEP_OWN_PILL = new Set<LaneItem['kind']>(['wait', 'asksWrite', 'next'])

/**
 * Places a lane's items on the track. An item that would overlap the previous
 * one moves just after it while it still fits; otherwise the two share a pill.
 * Waits at the same time share one pill; a write request or the next steps keep
 * their own and shrink the previous item to a dot. Before `nowFraction`,
 * nothing but the next steps crosses the now-line. `minWidth` is the narrowest
 * readable fraction.
 */
export function placeLaneItems(
  items: readonly LaneItem[],
  startMs: number,
  endMs: number,
  minWidth: (item: LaneItem) => number,
  options: { nowFraction?: number | null; dotWidth?: number } = {},
): PlacedItem[] {
  const span = Math.max(1, endMs - startMs)
  const fraction = (ms: number) => Math.min(1, Math.max(0, (ms - startMs) / span))
  const dotWidth = options.dotWidth ?? 0.03
  const placed: PlacedItem[] = []
  for (const item of items) {
    const ceiling = item.kind === 'next' || options.nowFraction == null ? 1 : options.nowFraction - NOW_CLEARANCE
    const until = 'until' in item ? item.until : item.at
    const width = Math.min(ceiling, Math.max(minWidth(item), fraction(until) - fraction(item.at)))
    let left = item.kind === 'next' ? 1 - width : Math.max(0, Math.min(fraction(item.at), ceiling - width))
    const previous = placed.at(-1)
    if (previous && left < previous.left + previous.width - EPSILON) {
      const after = previous.left + previous.width + GAP
      const parallelWaits = previous.item.kind === 'wait' && item.kind === 'wait'
      const mergeable = parallelWaits || (!KEEP_OWN_PILL.has(previous.item.kind) && !KEEP_OWN_PILL.has(item.kind))
      if (after + width <= ceiling + EPSILON && item.kind !== 'next' && !parallelWaits) {
        left = after
      } else if (mergeable || (previous.item.kind === 'wait' && !KEEP_OWN_PILL.has(item.kind))) {
        // An item that falls inside a wait it cannot clear joins it, named in its tooltip.
        previous.merged.push(item)
        previous.width = Math.min(ceiling - previous.left, Math.max(previous.width, left + width - previous.left))
        continue
      } else if (!KEEP_OWN_PILL.has(previous.item.kind)) {
        previous.compact = true
        previous.width = dotWidth
        left = Math.max(left, Math.min(previous.left + dotWidth + GAP, ceiling - width))
      }
    }
    placed.push({ item, left, width: Math.min(width, 1 - left), merged: [], compact: false })
  }
  return placed
}
