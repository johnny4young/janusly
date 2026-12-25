import { Fragment, useCallback, useEffect, useMemo, useState, type ReactNode } from 'react'

import { api, contractApi } from '../api'
import { getResolvedLocale, useT } from '../i18n'
import type { Translate } from '../i18n/resources'
import { actorFromId, actorName, type ActorNames } from '../lib/actors'
import { isGetAgentClientsIdResponse } from '../lib/api-guards/operations/GetAgentClientsId'
import { isGetAuditResponse } from '../lib/api-guards/operations/GetAudit'
import { isGetAuditActivityResponse } from '../lib/api-guards/operations/GetAuditActivity'
import { formatList } from '../lib/format-list'
import { monogramOf } from '../lib/monogram'
import { PLATFORM_TAG } from '../lib/query-cache'
import { useRead, type Read } from '../lib/use-read'
import type { McpToolDescriptor } from '../types'
import { formatWhen } from './agent-actors'
import {
  ACTIVITY_ROWS,
  ACTIVITY_WINDOW_MS,
  activityEntry,
  agentActorId,
  agentClientState,
  clientTouch,
  JANUSLY_AI_ACTOR,
  toolAreas,
  writeGroups,
  type ActivityEntry,
  type AgentCapability,
  type AgentClient,
  type OutboundConnection,
  type Selection,
  type WriteKeys,
} from './agents-access-model'
import { openAuditLogFor } from './audit-filter-bus'
import { LoadingSkeleton } from './LoadingSkeleton'
import { requestOperationsSection } from './operations-section-bus'
import type { BudgetEnvelope } from './recovery-center/recovery-center-model'
import { ActorGlyph } from './ui/ActorGlyph'
import { BudgetMeter } from './ui/BudgetMeter'
import { Button } from './ui/Button'
import { WriteKeysPanel } from './WriteKeysPanel'

const DETAIL_TAGS = [PLATFORM_TAG, 'agent-clients'] as const
const MCP_TAGS = [PLATFORM_TAG, 'mcp'] as const
const OUTCOME_TONE: Record<ActivityEntry['outcome'], string> = { read: 'neutral', write: 'primary', refused: 'danger', request: 'neutral' }

type Viewer = { userId: string | null; isAdmin: boolean; isEditor: boolean }
type Activity = (actor: string, label: string, onTransport?: (transport: string | null) => void) => ReactNode

export function AgentDetail({ selection, client, catalog, connection, writeKeys, budget, workflowNames, names, canWrite, viewer, busy, showActivity, onRotate, onRevoke }: {
  selection: Selection
  client: AgentClient | null
  catalog: readonly AgentCapability[]
  connection: OutboundConnection | null
  /** Null when the viewer cannot read the write keys. */
  writeKeys: Read<WriteKeys> | null
  budget: BudgetEnvelope | null
  workflowNames: ReadonlyMap<string, string>
  names: ActorNames
  canWrite: boolean
  viewer: Viewer
  busy: boolean
  /** The audit trail is admin-only. */
  showActivity: boolean
  onRotate: (client: AgentClient) => void
  onRevoke: (client: AgentClient) => void
}) {
  const { t } = useT()
  const keys = writeKeys?.state.kind === 'ready' ? writeKeys.state.data : null
  const activity: Activity = (actor, label, onTransport) =>
    showActivity && <ActivityCard actor={actor} label={label} workflowNames={workflowNames} onTransport={onTransport} />
  if (selection.kind === 'client') {
    return client && (
      <ClientDetail key={client.id} client={client} catalog={catalog} keys={keys} writeKeys={writeKeys} names={names}
        canWrite={canWrite} viewer={viewer} busy={busy} activity={activity} onRotate={onRotate} onRevoke={onRevoke} />
    )
  }
  if (selection.kind === 'operator') return keys?.mcp.operator ? <OperatorDetail operator={keys.mcp.operator} writeKeys={writeKeys} /> : null
  if (selection.kind === 'steps') return writeKeys && keys && <StepsDetail keys={keys} writeKeys={writeKeys} />
  if (selection.kind === 'connection') return connection && <ConnectionDetail key={connection.id} connection={connection} writeKeys={writeKeys} />
  return <AiDetail budget={budget} activity={activity(JANUSLY_AI_ACTOR, t('actor.kind.ai'))} />
}

function Header({ glyph, name, meta, actions }: { glyph: ReactNode; name: ReactNode; meta?: ReactNode; actions?: ReactNode }) {
  return (
    <header className="we-agents__head">
      {glyph}
      <div className="we-agents__head-text">
        <h3 className="we-agents__title">{name}</h3>
        {meta && <div className="we-agents__head-meta">{meta}</div>}
      </div>
      {actions && <div className="we-agents__head-actions">{actions}</div>}
    </header>
  )
}

/** A square glyph with an outbound server's initials. */
export function ServerGlyph({ alias, size }: { alias: string; size: 'lg' | 'xl' }) {
  return <ActorGlyph actor={{ kind: 'system', name: null, monogram: monogramOf(alias) ?? alias.slice(0, 2).toUpperCase() }} size={size} />
}

type TouchRow = { label: string; testId: string; body: ReactNode }

function Touch({ rows, note }: { rows: TouchRow[]; note?: string }) {
  const { t } = useT()
  return (
    <section className="we-agents__touch" aria-labelledby="agents-touch-title">
      <div className="we-agents__section-head">
        <h4 id="agents-touch-title">{t('agentsAccess.touch.title')}</h4>
        {note && <span className="we-agents__section-note">{note}</span>}
      </div>
      <dl className="we-agents__touch-rows">
        {rows.map((row) => (
          <div key={row.testId} className="we-agents__touch-row" data-testid={row.testId}>
            <dt>{row.label}</dt>
            <dd>{row.body}</dd>
          </div>
        ))}
      </dl>
    </section>
  )
}

function ToolChips({ tools, tone = 'primary' }: { tools: readonly string[]; tone?: string }) {
  return tools.map((tool) => <span key={tool} className="we-pill we-agents__chip" data-tone={tone}>{tool}</span>)
}

/** Write tools as plain verbs; the exact tool ids behind each verb are its tooltip and screen-reader text. */
function WriteChips({ tools }: { tools: readonly string[] }) {
  const { t } = useT()
  return writeGroups(tools).map(({ verb, tools: ids }) => verb === null
    ? <ToolChips key={ids[0]} tools={ids} />
    : (
      <span key={verb} className="we-pill we-agents__verb" data-tone="primary" title={ids.join(', ')}
        data-testid={`agents-write-verb-${verb}`} data-tools={ids.join(' ')}>
        {t(`agentsAccess.verb.${verb}`)}
        <span className="we-sr-only"> ({ids.join(', ')})</span>
      </span>
    ))
}

function Muted({ children }: { children: ReactNode }) {
  return <span className="we-agents__muted">{children}</span>
}

/** "Can change": the write tools, held back by the keys shown below when the viewer can read them. */
function changeRow(tools: readonly string[], keysBelow: boolean, t: Translate): TouchRow {
  return {
    label: t('agentsAccess.touch.canChange'),
    testId: 'agents-touch-change',
    body: tools.length === 0 ? t('agentsAccess.touch.nothing') : (
      <><WriteChips tools={tools} /><Muted>{t(keysBelow ? 'agentsAccess.touch.whenKeysBelow' : 'agentsAccess.touch.whenKeys')}</Muted></>
    ),
  }
}

function neverRow(t: Translate): TouchRow {
  return { label: t('agentsAccess.touch.neverLabel'), testId: 'agents-touch-never', body: <Muted>{t('agentsAccess.touch.never')}</Muted> }
}

function areasText(tools: readonly string[], t: Translate): string {
  const areas = toolAreas(tools)
  return areas.length > 0 ? formatList(areas.map((area) => t(`agentsAccess.area.${area}`)), 'conjunction') : t('agentsAccess.touch.nothing')
}

function ClientDetail({ client, catalog, keys, writeKeys, names, canWrite, viewer, busy, activity, onRotate, onRevoke }: {
  client: AgentClient
  catalog: readonly AgentCapability[]
  keys: WriteKeys | null
  writeKeys: Read<WriteKeys> | null
  names: ActorNames
  canWrite: boolean
  viewer: Viewer
  busy: boolean
  activity: Activity
  onRotate: (client: AgentClient) => void
  onRevoke: (client: AgentClient) => void
}) {
  const { t } = useT()
  const read = useCallback(() => contractApi('GET /agent-clients/{id}', `/v1/agent-clients/${encodeURIComponent(client.id)}`,
    undefined, { guard: isGetAgentClientsIdResponse }), [client.id])
  const { state: load } = useRead(read, DETAIL_TAGS, 'agentClients.error.detail')
  const [transport, setTransport] = useState<string | null>(null)

  const own = viewer.userId !== null && client.createdBy === viewer.userId
  // An OAuth grant refreshes its own token; the API refuses a rotation.
  const canRotate = canWrite && own && client.status === 'active' && client.origin !== 'oauth'
  const canRevoke = canWrite && (own || viewer.isAdmin) && client.status !== 'revoked'
  const person = (id: string) => actorName(actorFromId(id, names, t), t)
  const owner = person(client.createdBy)
  const state = agentClientState(client)
  const scope = client.scope.workflowIds.length + client.scope.tags.length === 0
    ? t('agentClients.scope.organization')
    : [
        client.scope.workflowIds.length > 0 ? t('agentClients.scope.workflows', { count: client.scope.workflowIds.length }) : null,
        ...client.scope.tags.map((tag) => `#${tag}`),
      ].filter(Boolean).join(' · ')
  const gate = keys?.mcp.agents.find((agent) => agent.id === client.id)
  // A revoked or expired client writes nothing, whatever its ceiling says.
  const live = state !== 'revoked' && state !== 'expired'
  const touch = load.kind === 'ready' ? clientTouch(load.data, catalog, live ? gate?.writeTools ?? null : []) : null
  const activityCard = activity(agentActorId(client.id), client.name, setTransport)

  return (
    <div className="we-agents__panel" data-testid={`agent-client-detail-${client.id}`}>
      <Header
        glyph={<ActorGlyph actor={{ kind: 'agent', name: client.name, monogram: null }} size="xl" />}
        name={<span className="we-agents__mono">{client.name}</span>}
        meta={(
          <Segments parts={[
            t(client.origin === 'oauth' ? 'agentsAccess.client.oauth' : 'agentsAccess.client.token'),
            transport,
            client.origin !== 'oauth' && <>{t('agentsAccess.client.tokenLabel')} <code className="we-agents__code">…{client.tokenLast4}</code></>,
            t('agentsAccess.client.owner', { name: owner }),
            scope,
            t('agentClients.detail.expires', { when: formatWhen(client.expiresAt) }),
            t('agentsAccess.client.rate', { count: client.rateLimitPerMinute }),
            state !== 'active' && <strong className="we-agents__state" data-tone={state}>{t(`agentClients.state.${state}`)}</strong>,
          ]} />
        )}
        actions={(canRotate || canRevoke) && (
          <>
            {canRotate && (
              <Button id={`agent-client-rotate-${client.id}`} size="sm" variant="secondary" disabled={busy} onClick={() => onRotate(client)}
                aria-label={t('agentClients.action.rotateNamed', { name: client.name })}>
                {t('agentsAccess.client.rotate')}
              </Button>
            )}
            {canRevoke && (
              <Button size="sm" variant="danger-outline" disabled={busy} onClick={() => onRevoke(client)}
                aria-label={t('agentClients.action.revokeNamed', { name: client.name })}>
                {t('agentClients.action.revoke')}
              </Button>
            )}
          </>
        )}
      />
      {client.creatorAccess.state === 'removed' && (
        <p className="we-agents__notice" role="status">{t('agentClients.detail.removed')}</p>
      )}
      {client.gateTools.length > 0 && (
        <p className="we-agents__notice" data-testid={`agent-client-gates-${client.id}`}>
          {t('agentClients.detail.gates', { tools: client.gateTools.join(', ') })}
          {client.captureContent && ` · ${t('agentClients.detail.gatesContent')}`}
          {client.gateAssignee && ` · ${t('agentClients.detail.assignee', { name: person(client.gateAssignee) })}`}
          {client.gateEscalateTo && ` · ${t('agentClients.detail.escalation', { name: person(client.gateEscalateTo), seconds: client.escalateAfterSeconds })}`}
        </p>
      )}
      {load.kind === 'loading' && <LoadingSkeleton rows={3} label={t('common.loading')} />}
      {load.kind === 'error' && <p className="we-agents__notice" data-tone="danger" role="alert">{load.message}</p>}
      {touch && (
        <Touch
          note={t('agentsAccess.touch.setAtCreation')}
          rows={[
            { label: t('agentsAccess.touch.canRead'), testId: 'agents-touch-read', body: areasText(touch.readTools, t) },
            changeRow(touch.writeTools, writeKeys !== null, t),
            ...(touch.notGranted.length > 0 || touch.lost.length > 0 ? [{
              label: t('agentsAccess.touch.notGranted'),
              testId: 'agents-touch-not-granted',
              body: (
                <>
                  {touch.notGranted.length > 0 && formatList(touch.notGranted.map((capability) => t(`agentClients.capability.${capability}.label`)), 'conjunction')}
                  {touch.lost.map(({ capability, permissions }) => (
                    <span key={capability} className="we-pill" data-tone="warning" data-testid={`agent-client-lost-${capability}`}>
                      {t('agentClients.detail.lost', { permissions: permissions.join(', ') })}
                    </span>
                  ))}
                </>
              ),
            }] : []),
            neverRow(t),
          ]}
        />
      )}
      {writeKeys && <WriteKeysPanel keys={writeKeys} focus={{ kind: 'mcp', agent: { id: client.id, name: client.name } }} />}
      {load.kind === 'ready' && load.data.openRequests !== null && load.data.openRequests.length > 0 && (
        <section className="we-agents__card" aria-labelledby={`${client.id}-requests`}>
          <h4 id={`${client.id}-requests`}>{t('agentClients.detail.requests')}</h4>
          <ul className="we-agents__requests">
            {load.data.openRequests.map((request) => (
              <li key={request.id}>
                <code className="we-agents__code">{request.workflowId}</code>
                <Muted>{t('agentClients.detail.expires', { when: formatWhen(request.expiresAt) })}</Muted>
              </li>
            ))}
          </ul>
        </section>
      )}
      {activityCard || (load.kind === 'ready' && load.data.recentCalls !== null && load.data.recentCalls.length > 0 && (
        <section className="we-agents__card" aria-labelledby={`${client.id}-calls`} data-testid={`agent-client-calls-${client.id}`}>
          <h4 id={`${client.id}-calls`}>{t('agentClients.detail.calls')}</h4>
          <ul className="we-agents__requests">
            {load.data.recentCalls.map((call, index) => (
              <li key={`${call.at ?? ''}-${index}`}>
                <code className="we-agents__code">{call.tool}</code>
                <span className="we-pill" data-tone={call.allowed ? 'neutral' : 'danger'}>
                  {t(call.allowed ? 'agentClients.detail.allowed' : 'agentClients.detail.denied')}
                </span>
                <Muted>{formatWhen(call.at)}</Muted>
              </li>
            ))}
          </ul>
        </section>
      ))}
    </div>
  )
}

function OperatorDetail({ operator, writeKeys }: { operator: NonNullable<WriteKeys['mcp']['operator']>; writeKeys: Read<WriteKeys> | null }) {
  const { t } = useT()
  return (
    <div className="we-agents__panel" data-testid="agents-access-operator-detail">
      <Header
        glyph={<ActorGlyph actor={{ kind: 'system', name: null, monogram: null }} size="xl" />}
        name={t('agentsAccess.operator.name')}
        meta={<Segments parts={[t('agentsAccess.operator.meta'), operator.setting && <code className="we-agents__code">{operator.setting}</code>]} />}
      />
      <Touch note={t('agentsAccess.touch.setByOperator')} rows={[changeRow(operator.writeTools, writeKeys !== null, t), neverRow(t)]} />
      {writeKeys && <WriteKeysPanel keys={writeKeys} focus={{ kind: 'mcp' }} />}
    </div>
  )
}

function AiDetail({ budget, activity }: { budget: BudgetEnvelope | null; activity: ReactNode }) {
  const { t } = useT()
  const limited = typeof budget?.monthlyUsdLimit === 'number' && budget.monthlyUsdLimit > 0 && typeof budget.monthlyUsdSpent === 'number'
  return (
    <div className="we-agents__panel" data-testid="agents-access-ai-detail">
      <Header
        glyph={<ActorGlyph actor={{ kind: 'ai', name: null, monogram: null }} size="xl" />}
        name={t('actor.kind.ai')}
        actions={<Button size="sm" variant="secondary" onClick={() => requestOperationsSection('ai')}>{t('agentsAccess.ai.configure')}</Button>}
      />
      <Touch
        rows={[
          { label: t('agentsAccess.touch.canRead'), testId: 'agents-touch-read', body: t('agentsAccess.ai.reads') },
          { label: t('agentsAccess.touch.canChange'), testId: 'agents-touch-change', body: <>{t('agentsAccess.touch.nothing')} · <Muted>{t('agentsAccess.ai.applies')}</Muted></> },
          neverRow(t),
        ]}
      />
      {budget && (
        <section className="we-agents__card" aria-labelledby="agents-ai-budget">
          <h4 id="agents-ai-budget">{t('agentsAccess.ai.budget')}</h4>
          {limited
            ? <BudgetMeter envelope={budget} testId="agents-ai-budget-meter" />
            : <p className="we-agents__muted">{t('agentsAccess.ai.noLimit', { spent: (budget.monthlyUsdSpent ?? 0).toFixed(2) })}</p>}
        </section>
      )}
      {activity}
    </div>
  )
}

function StepsDetail({ keys, writeKeys }: { keys: WriteKeys; writeKeys: Read<WriteKeys> }) {
  const { t } = useT()
  const steps = keys.agent.steps
  return (
    <div className="we-agents__panel" data-testid="agents-access-steps-detail">
      <Header
        glyph={<ActorGlyph actor={{ kind: 'agent', name: null, monogram: null }} size="xl" />}
        name={t('agentsAccess.group.steps')}
        meta={t('writeKeys.kind.agent.hint')}
      />
      <section className="we-agents__card" aria-labelledby="agents-steps-title">
        <h4 id="agents-steps-title">{t('agentsAccess.steps.title')}</h4>
        {steps.length === 0
          ? <p className="we-agents__muted">{t('writeKeys.actor.agent.off')}</p>
          : (
            <ul className="we-agents__steps">
              {steps.map((step) => (
                <li key={`${step.workflowId}:${step.nodeId}`} data-testid={`agents-step-${step.workflowId}-${step.nodeId}`}>
                  <span className="we-agents__step-name">{step.workflowName} › {step.label || step.nodeId}</span>
                  <Muted>{t(step.approvalOnEveryPath ? 'agentsAccess.steps.approval' : 'agentsAccess.steps.noApproval')}</Muted>
                  <span className="we-pill" data-tone={step.result === 'allowed' ? 'success' : step.result === 'blocked_by_ceiling' ? 'warning' : 'danger'}>
                    {t(`writeKeys.result.${step.result}`)}
                  </span>
                </li>
              ))}
            </ul>
          )}
      </section>
      <WriteKeysPanel keys={writeKeys} focus={{ kind: 'agent' }} />
    </div>
  )
}

function ConnectionDetail({ connection, writeKeys }: { connection: OutboundConnection; writeKeys: Read<WriteKeys> | null }) {
  const { t } = useT()
  const read = useCallback(async () => {
    const data = await api(`/mcp/connections/${encodeURIComponent(connection.alias)}/tools`) as { tools?: McpToolDescriptor[] } | null
    return Array.isArray(data?.tools) ? data.tools : []
  }, [connection.alias])
  const { state: tools } = useRead(read, MCP_TAGS, 'agentsAccess.outbound.toolsError')

  const list = tools.kind === 'ready' ? tools.data : []
  const enabled = list.filter((tool) => tool.enabled)
  const shown = connection.enabled && connection.exposeToAi ? enabled.filter((tool) => tool.exposeToAi).map((tool) => tool.name) : []
  // Only an enabled, healthy connection's tools are callable, as the write keys count them.
  const callable = connection.enabled && connection.status === 'active'
  const writes = callable ? enabled.filter((tool) => tool.writeSide).map((tool) => tool.name) : []
  const off = list.filter((tool) => !tool.enabled).map((tool) => tool.name)
  return (
    <div className="we-agents__panel" data-testid={`agents-access-connection-detail-${connection.id}`}>
      <Header
        glyph={<ServerGlyph alias={connection.alias} size="xl" />}
        name={<span className="we-agents__mono">{connection.alias}</span>}
        meta={(
          <Segments parts={[
            t('agentsAccess.outbound.kind'),
            connection.transport,
            connection.status !== 'active' && connection.statusReason,
          ]} />
        )}
        actions={<Button size="sm" variant="secondary" onClick={() => requestOperationsSection('integrations')}>{t('agentsAccess.outbound.manage')}</Button>}
      />
      {tools.kind === 'loading' && <LoadingSkeleton rows={2} label={t('common.loading')} />}
      {(tools.kind === 'error' || tools.kind === 'forbidden') && (
        <p className="we-agents__notice" data-tone="danger" role="alert">{t('agentsAccess.outbound.toolsError')}</p>
      )}
      {tools.kind === 'ready' && (
        <Touch
          note={t('agentsAccess.touch.setInConnections')}
          rows={[
            { label: t('agentsAccess.touch.shownToAi'), testId: 'agents-touch-shown', body: shown.length > 0 ? <ToolChips tools={shown} tone="neutral" /> : t('agentsAccess.touch.nothing') },
            changeRow(writes, writeKeys !== null, t),
            { label: t('agentsAccess.touch.off'), testId: 'agents-touch-off', body: off.length > 0 ? <Muted>{formatList(off, 'unit')}</Muted> : t('agentsAccess.touch.nothing') },
          ]}
        />
      )}
      {writeKeys && <WriteKeysPanel keys={writeKeys} focus={{ kind: 'client', connection: connection.alias }} />}
    </div>
  )
}

/** The actor's last 24 hours: counts, the latest calls and a way into the full trail. */
function ActivityCard({ actor, label, workflowNames, onTransport }: {
  actor: string
  label: string
  workflowNames: ReadonlyMap<string, string>
  onTransport?: (transport: string | null) => void
}) {
  const { t } = useT()
  const ai = actor === JANUSLY_AI_ACTOR
  const read = useCallback(async () => {
    const query = new URLSearchParams({
      actor,
      since: new Date(Date.now() - ACTIVITY_WINDOW_MS).toISOString(),
      limit: String(ACTIVITY_ROWS),
    })
    if (!ai) query.set('action', 'mcp.tool.invoked')
    const [counts, page] = await Promise.all([
      contractApi('GET /audit/activity', `/v1/audit/activity?${new URLSearchParams({ actor })}`, undefined, { guard: isGetAuditActivityResponse }),
      contractApi('GET /audit', `/v1/audit?${query}`, undefined, { guard: isGetAuditResponse }),
    ])
    return { counts, entries: page.rows.map(activityEntry) }
  }, [actor, ai])
  const { state: load } = useRead(read, DETAIL_TAGS, 'agentsAccess.activity.error')

  const transport = load.kind === 'ready' ? load.data.entries.find((entry) => entry.transport)?.transport ?? null : null
  useEffect(() => { onTransport?.(transport) }, [onTransport, transport])

  const locale = getResolvedLocale()
  const when = useMemo(() => {
    const time = new Intl.DateTimeFormat(locale, { hour: '2-digit', minute: '2-digit', hourCycle: 'h23' })
    const dated = new Intl.DateTimeFormat(locale, { month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit', hourCycle: 'h23' })
    const today = new Date().toDateString()
    // The window spans two days, so a call from yesterday names its day.
    return (at: string) => (new Date(at).toDateString() === today ? time : dated).format(new Date(at))
  }, [locale])

  return (
    <section className="we-agents__card we-agents__activity" aria-labelledby="agents-activity-title" data-testid="agents-activity">
      <div className="we-agents__section-head">
        <h4 id="agents-activity-title">{t('agentsAccess.activity.title')}</h4>
        {load.kind === 'ready' && (
          <span className="we-agents__counts" data-testid="agents-activity-counts">
            {ai
              ? t('agentsAccess.activity.requests', { count: load.data.counts.calls })
              : <>{t('agentsAccess.activity.calls', { count: load.data.counts.calls })} · {t('agentsAccess.activity.writes', { count: load.data.counts.writes })}</>}
            {' · '}
            <span data-refused={load.data.counts.refused > 0 || undefined}>{t('agentsAccess.activity.refused', { count: load.data.counts.refused })}</span>
          </span>
        )}
        <button type="button" className="we-agents__link we-agents__audit-link" onClick={() => openAuditLogFor({ actor, label })} data-testid="agents-activity-audit">
          {t('agentsAccess.activity.openAudit')}
        </button>
      </div>
      {load.kind === 'loading' && <LoadingSkeleton rows={3} label={t('common.loading')} />}
      {(load.kind === 'error' || load.kind === 'forbidden') && (
        <p className="we-agents__notice" data-tone="danger" role="alert">{load.kind === 'error' ? load.message : t('agentsAccess.activity.error')}</p>
      )}
      {load.kind === 'ready' && load.data.entries.length === 0 && <p className="we-agents__muted">{t('agentsAccess.activity.empty')}</p>}
      {load.kind === 'ready' && load.data.entries.length > 0 && (
        <ul className="we-agents__activity-rows">
          {load.data.entries.map((entry) => (
            <li key={entry.id} data-testid="agents-activity-row" data-outcome={entry.outcome}>
              <time className="we-agents__code" dateTime={entry.at ?? undefined}>{entry.at ? when(entry.at) : '—'}</time>
              <code className="we-agents__code">{entry.name}</code>
              <span className="we-agents__activity-subject">{subjectText(entry, workflowNames, t)}</span>
              <span className="we-pill" data-tone={OUTCOME_TONE[entry.outcome]}>{t(`agentsAccess.activity.outcome.${entry.outcome}`)}</span>
            </li>
          ))}
        </ul>
      )}
    </section>
  )
}

/** What a call was about, then why it was refused. */
function subjectText(entry: ActivityEntry, workflowNames: ReadonlyMap<string, string>, t: Translate): string {
  const { workflowId, runId, caseId, draftId, deadLetterId } = entry.subject
  const parts = [
    workflowId ? workflowNames.get(workflowId) ?? workflowId : null,
    runId ? t('agentsAccess.activity.run', { id: runId.slice(0, 8) }) : null,
    caseId ? t('agentsAccess.activity.case', { id: caseId.slice(0, 8) }) : null,
    draftId ? t('agentsAccess.activity.draft', { id: draftId.slice(0, 8) }) : null,
    deadLetterId ? t('agentsAccess.activity.deadLetter', { id: deadLetterId.slice(0, 8) }) : null,
  ]
  if (entry.outcome === 'refused') {
    parts.push(entry.rateLimited ? t('agentsAccess.activity.rateLimited')
      : entry.refusedBy ? `${t(`writeKeys.result.${entry.refusedBy.result}`)} · ${entry.refusedBy.key}` : null)
  }
  return parts.filter(Boolean).join(' · ')
}

/** Parts joined by " · ", each kept whole so a line breaks only between them. */
export function Segments({ parts }: { parts: readonly ReactNode[] }) {
  return parts.filter((part) => part !== null && part !== false && part !== '').map((part, index) => (
    <Fragment key={index}>{index > 0 && ' · '}<span>{part}</span></Fragment>
  ))
}
