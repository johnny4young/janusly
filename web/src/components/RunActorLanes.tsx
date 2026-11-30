import { useEffect, useId, useMemo, useState, type CSSProperties } from 'react'
import { Bot } from 'lucide-react'

import { contractApi } from '../api'
import { formatCompactDuration } from '../constants'
import { useNow } from '../hooks/useNow'
import { useRunMap, useRunMapFailed } from '../hooks/useRunMap'
import { useT } from '../i18n'
import { getResolvedLocale } from '../i18n/runtime'
import { sessionCan } from '../identity-context'
import { actorFromId, actorFromView, actorName, agentActor, JANUSLY_AI, type Actor } from '../lib/actors'
import { runtimeLabel } from '../lib/agent-sessions'
import { isGetRunsRunIdActivityResponse } from '../lib/api-guards/operations/GetRunsRunIdActivity'
import { isTerminalRunStatus } from '../lib/status'
import { writeRoute } from '../lib/route'
import { layoutActorLanes, projectActorLanes, type ActorLane, type LaneItem, type PlacedItem, type RunActivityEntry } from '../run-actor-lanes'
import { projectAgentLanes } from '../run-map'
import { useWorkflowStore } from '../store'
import type { RunEvent, RunNode, RunSummary } from '../types'
import { useActorNames } from './agent-actors'
import { LoadOlderEvents } from './LoadOlderEvents'
import { AgentLanes } from './RunAgentLanes'
import { ActorGlyph } from './ui/ActorGlyph'
import { Button } from './ui/Button'
import { DeadlineRing } from './ui/DeadlineRing'
import './RunActorLanes.css'

const EMPTY_ACTIVITY: RunActivityEntry[] = []
const CLOCK_AXIS_MIN_MS = 2_000
/** Rough pill width for a label, so short labels never truncate at small scales. */
const CHAR_PX = 6.4
const PILL_PAD_PX = 20
const EXTRA_PX: Partial<Record<LaneItem['kind'], number>> = { wait: 44, call: 14, act: 14 }
const NOW_LABEL_PX = 96
/** Below this track width the wait pill drops its decider count. */
const WAIT_META_MIN_PX = 380

/** The track's width in pixels, followed as the sheet resizes. */
function useTrackWidth(): [number, (element: HTMLElement | null) => void] {
  const [width, setWidth] = useState(480)
  const [element, setElement] = useState<HTMLElement | null>(null)
  useEffect(() => {
    if (!element || typeof ResizeObserver === 'undefined') return
    const observer = new ResizeObserver(([entry]) => {
      if (entry && entry.contentRect.width > 0) setWidth(entry.contentRect.width)
    })
    observer.observe(element)
    return () => observer.disconnect()
  }, [element])
  return [width, setElement]
}

/** Agent calls and Ask answers about this run: refreshed with the run map while live, read once after. */
function useRunActivity(runId: string, refreshKey: number | 'final' | undefined): readonly RunActivityEntry[] {
  const [state, setState] = useState<{ runId: string; entries: RunActivityEntry[] } | null>(null)
  useEffect(() => {
    if (refreshKey === undefined) return
    const controller = new AbortController()
    contractApi('GET /runs/{runId}/activity', `/v1/runs/${encodeURIComponent(runId)}/activity`, undefined, {
      signal: controller.signal,
      guard: isGetRunsRunIdActivityResponse,
    }).then(data => setState({ runId, entries: data.entries }), () => undefined)
    return () => controller.abort()
  }, [runId, refreshKey])
  return state?.runId === runId ? state.entries : EMPTY_ACTIVITY
}

type RunActorLanesProps = {
  runId: string
  run: RunSummary | undefined
  events: RunEvent[]
  nodes: RunNode[]
  eventsHasMore?: boolean
  onLoadOlderEvents?: () => void | Promise<void>
  /** Opens the step's decision; the wait pill is its shortcut. */
  onOpenDecision: () => void
}

/** The Timeline tab: one lane per actor on a shared time axis. */
export function RunActorLanes({ runId, run, events, nodes, eventsHasMore, onLoadOlderEvents, onOpenDecision }: RunActorLanesProps) {
  const { t } = useT()
  const snapshot = useRunMap(runId)
  const failed = useRunMapFailed(runId)
  const live = !isTerminalRunStatus(run?.status) && !isTerminalRunStatus(snapshot?.map.run.status)
  const now = useNow(live)
  const activity = useRunActivity(runId, snapshot === null ? undefined : live ? snapshot.receivedAt : 'final')
  const canReadMembers = useWorkflowStore(state => sessionCan(state.identityContext, 'members.read'))
  const names = useActorNames(canReadMembers)
  const idPrefix = useId()
  const [trackPx, trackRef] = useTrackWidth()
  const locale = getResolvedLocale()
  const clock = useMemo(
    () => new Intl.DateTimeFormat(locale, { hour: '2-digit', minute: '2-digit', second: '2-digit', hourCycle: 'h23' }),
    [locale],
  )
  const timeline = useMemo(() => projectActorLanes({
    run: run ?? { status: snapshot?.map.run.status ?? 'running', createdAt: null, replayMode: null },
    events, nodes, map: snapshot?.map ?? null, activity, now,
  }), [run, snapshot, events, nodes, activity, now])
  const agentLanes = useMemo(() => projectAgentLanes(snapshot?.map.lanes ?? []), [snapshot])
  const waitMeta = trackPx >= WAIT_META_MIN_PX
  const labels = useMemo(() => new Map(timeline.lanes.flatMap(lane => lane.items.map(item => [item.key, itemText(item, lane.kind, names, t)]))), [timeline, names, t])
  const { ticks, endMs, nowFraction, placed } = useMemo(() => layoutActorLanes(timeline, trackPx, item => {
    const extra = waitMeta && item.kind === 'wait' && item.deciders !== null
      ? t('runWorkspace.lanes.canDecide', { count: item.deciders }).length + 3
      : 0
    return ((labels.get(item.key) ?? '').length + extra) * CHAR_PX + PILL_PAD_PX + (EXTRA_PX[item.kind] ?? 0)
  }), [timeline, labels, t, trackPx, waitMeta])

  if (!snapshot && !failed) return <p className="we-card helper-text">{t('common.loading')}</p>

  const span = endMs - timeline.startMs
  const fraction = (ms: number) => (ms - timeline.startMs) / Math.max(1, span)
  const tickLabel = (ms: number) => span >= CLOCK_AXIS_MIN_MS ? clock.format(ms) : formatCompactDuration(ms - timeline.startMs)
  const waitId = (key: string) => `${idPrefix}-${key}`
  const people = timeline.lanes.findIndex(lane => lane.kind === 'people')
  const waitPill = (key: string) => placed[people]?.find(entry => entry.item.key === key || entry.merged.some(other => other.key === key))
  // The dotted link drops from the write request into its wait, inside the wait's span.
  const links = placed.flatMap((items, laneIndex) => items.flatMap(asks => {
    const { item } = asks
    if (item.kind !== 'asksWrite' || !item.waitKey || people < 0) return []
    const wait = waitPill(item.waitKey)
    if (!wait) return []
    const left = Math.min(Math.max(asks.left, wait.left), wait.left + wait.width)
    return [{ key: item.key, left, from: laneIndex, to: people }]
  }))
  const sessions = snapshot?.map.sessions ?? []

  return (
    <div className="we-card we-actor-lanes" data-testid="run-actor-lanes" data-validation={timeline.validation || undefined}>
      {failed && <p className="helper-text" role="alert" data-testid="run-agent-lanes-failed">{t('runWorkspace.lanes.loadFailed')}</p>}
      {(sessions.length > 0 || timeline.validation) && (
        <div className="we-actor-lanes__head">
          {timeline.validation && (
            <span className="we-pill we-actor-lanes__validation" data-testid="run-lanes-validation">{t('runWorkspace.lanes.validation')}</span>
          )}
          {sessions.length > 0 && (
            <nav className="we-actor-lanes__sessions" aria-label={t('agentSessions.observedIn')} data-testid="run-agent-sessions">
              {sessions.map(session => (
                <Button key={session.id} size="sm" variant="ghost" leadingIcon={<Bot size={14} aria-hidden="true" />}
                  onClick={() => writeRoute({ tab: 'multiAgent', agentSessions: true, agentSessionId: session.id })}>
                  {t('agentSessions.openSession', { client: session.agentClientName || runtimeLabel(session.runtime) })}
                </Button>
              ))}
            </nav>
          )}
        </div>
      )}
      <div className="we-actor-lanes__axis" aria-hidden="true">
        <span>{t('runWorkspace.lanes.actor')}</span>
        <div className="we-actor-lanes__ticks">
          {ticks.map(tick => (
            <span key={tick} style={{ left: `${fraction(tick) * 100}%` }}>{tickLabel(tick)}</span>
          ))}
        </div>
      </div>
      <div className="we-actor-lanes__body">
        <ol className="we-actor-lanes__list" aria-label={t('runWorkspace.lanes.aria')}>
          {timeline.lanes.map((lane, index) => (
            <li key={lane.key} className="we-actor-lane" data-kind={lane.kind} data-testid={`run-lane-${lane.key}`}>
              <LaneWho lane={lane} names={names} />
              <ul className="we-actor-lane__track" ref={index === 0 ? trackRef : undefined}>
                {(placed[index] ?? []).map(entry => (
                  <LaneItemView
                    key={entry.item.key}
                    entry={entry}
                    labels={labels}
                    waitMeta={waitMeta}
                    id={entry.item.kind === 'wait' ? waitId(entry.item.key) : undefined}
                    waitId={entry.item.kind === 'asksWrite' && entry.item.waitKey ? waitId(waitPill(entry.item.waitKey)?.item.key ?? entry.item.waitKey) : undefined}
                    onOpenDecision={onOpenDecision}
                  />
                ))}
              </ul>
            </li>
          ))}
        </ol>
        <div className="we-actor-lanes__overlay" aria-hidden="true">
          {links.map(link => (
            <span
              key={link.key}
              className="we-actor-lanes__link"
              style={{ left: `${link.left * 100}%`, '--from': link.from, '--to': link.to } as CSSProperties}
            />
          ))}
          {timeline.nowMs !== null && nowFraction !== null && (
            <span
              className="we-actor-lanes__now"
              data-testid="run-lanes-now"
              data-label={(1 - nowFraction) * trackPx < NOW_LABEL_PX ? 'before' : undefined}
              style={{ left: `${nowFraction * 100}%` }}
            >
              <i>{t('runWorkspace.lanes.now', { time: tickLabel(timeline.nowMs) })}</i>
            </span>
          )}
        </div>
      </div>
      {eventsHasMore && onLoadOlderEvents && <LoadOlderEvents onLoad={onLoadOlderEvents} />}
      {agentLanes.length > 0 && (
        <details className="we-actor-lanes__calls" data-testid="run-lane-calls">
          <summary>{t('runWorkspace.lanes.toolCalls', { count: agentLanes.reduce((total, lane) => total + lane.stepCount, 0) })}</summary>
          <AgentLanes lanes={agentLanes} testId="run-agent-lanes" />
        </details>
      )}
    </div>
  )
}

type Names = ReturnType<typeof useActorNames>

function laneActor(lane: ActorLane, names: Names, t: ReturnType<typeof useT>['t']): Actor {
  switch (lane.kind) {
    case 'system': return { kind: 'system', name: null, monogram: null }
    case 'people': return { kind: 'person', name: t('runWorkspace.lanes.people'), monogram: null }
    case 'ai': return JANUSLY_AI
    case 'agent_step': return agentActor(lane.name ?? lane.id)
    case 'agent': {
      const actor = actorFromId(lane.id, names, t)
      return lane.name ? { ...actor, name: lane.name } : actor
    }
  }
}

function LaneWho({ lane, names }: { lane: ActorLane; names: Names }) {
  const { t } = useT()
  return (
    <div className="we-actor-lane__who">
      <ActorGlyph actor={laneActor(lane, names, t)} withName />
      {lane.role && <small>{t(`runWorkspace.lanes.role.${lane.role}`)}</small>}
    </div>
  )
}

function itemText(item: LaneItem, lane: ActorLane['kind'], names: Names, t: ReturnType<typeof useT>['t']): string {
  switch (item.kind) {
    case 'step': return item.nodeId
    case 'trigger': return item.source === 'engine' ? t('runWorkspace.lanes.started') : item.source
    case 'next': return t('runWorkspace.lanes.next', { steps: item.nodeIds.join(', ') })
    case 'plan': return item.reads > 0 ? t('runWorkspace.lanes.plan', { count: item.reads }) : t('runWorkspace.lanes.step.planned')
    case 'asksWrite': return t('runWorkspace.lanes.asksWrite')
    case 'writeAttempt': return t('runWorkspace.lanes.writeAttempt')
    case 'wait': return t('runWorkspace.lanes.waiting')
    case 'decided': {
      const name = item.actorId ? actorName(actorFromId(item.actorId, names, t), t) : null
      return name ? t(`runWorkspace.lanes.decided.${item.outcome}By`, { name }) : t(`runWorkspace.lanes.decided.${item.outcome}`)
    }
    case 'wouldAsk': return t('runWorkspace.lanes.wouldAsk')
    case 'act': return lane === 'people'
      ? t(`runWorkspace.lanes.act.${item.act}By`, { nodeId: item.nodeId ?? '', name: actorName(actorFromId(item.actorId, names, t), t) })
      : t(`runWorkspace.lanes.act.${item.act}`, { nodeId: item.nodeId ?? '' })
    case 'call': return item.tool
    case 'answer': {
      if (!item.askedBy) return t('runWorkspace.lanes.answered')
      const asker = actorFromView(item.askedBy, names.userId, t)
      return names.userId && item.askedBy.id === names.userId
        ? t('runWorkspace.lanes.answeredYou')
        : t('runWorkspace.lanes.answeredBy', { name: actorName(asker, t) })
    }
  }
}

function LaneItemView({ entry, labels, waitMeta, id, waitId, onOpenDecision }: {
  entry: PlacedItem
  labels: ReadonlyMap<string, string>
  waitMeta: boolean
  id?: string
  waitId?: string
  onOpenDecision: () => void
}) {
  const { t } = useT()
  const { item, merged } = entry
  const text = labels.get(item.key) ?? ''
  const all = [text, ...merged.map(other => labels.get(other.key) ?? '')]
  const waits = item.kind === 'wait' ? merged.filter(other => other.kind === 'wait').length : 0
  const label = item.kind === 'wait'
    ? waits > 0 ? t('runWorkspace.lanes.waitingMany', { count: waits + 1 }) : text
    : merged.length > 0 ? t('runWorkspace.lanes.merged', { first: text, count: merged.length }) : text
  const style = { left: `${entry.left * 100}%`, width: `${entry.width * 100}%` }
  const tone = 'status' in item ? item.status : undefined
  const dot = item.kind === 'call' || item.kind === 'act' || entry.compact
  const tool = item.kind === 'call' || item.kind === 'step'
  const body = (
    <>
      {dot && <span className="we-lane-item__dot" aria-hidden="true" />}
      {item.kind === 'wait' && item.deadlineAt && (
        <DeadlineRing
          deadlineAt={item.deadlineAt}
          startedAt={item.since}
          size={28}
          expiredLabel={t(item.onTimeout === 'auto_reject' ? 'deadline.expiredDenied' : 'deadline.expired')}
        />
      )}
      <span className={entry.compact ? 'we-sr-only' : 'we-lane-item__label'}>
        {tool ? <code>{label}</code> : item.kind === 'wait' ? <b>{label}</b> : label}
        {waitMeta && item.kind === 'wait' && item.deciders !== null && (
          <span className="we-lane-item__meta">{t('runWorkspace.lanes.canDecide', { count: item.deciders })}</span>
        )}
      </span>
    </>
  )
  const common = {
    'data-kind': item.kind,
    'data-compact': entry.compact || undefined,
    'data-status': tone,
    'data-write': item.kind === 'call' && item.write ? true : undefined,
    'data-refused': item.kind === 'call' && !item.allowed ? true : undefined,
    'data-testid': `run-lane-item-${item.key}`,
    title: all.join('\n'),
  }
  if (item.kind === 'wait') {
    return (
      <li style={style}>
        <button {...common} className="we-lane-item" id={id} type="button" onClick={onOpenDecision}>{body}</button>
      </li>
    )
  }
  if (item.kind === 'asksWrite' && waitId) {
    return (
      <li style={style}>
        <button {...common} className="we-lane-item" type="button" aria-describedby={waitId} onClick={() => document.getElementById(waitId)?.focus()}>{body}</button>
      </li>
    )
  }
  return <li style={style}><span {...common} className="we-lane-item">{body}</span></li>
}
