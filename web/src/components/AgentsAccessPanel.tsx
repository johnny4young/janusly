/**
 * Settings > Agents & access: every actor that is not a person on the left,
 * the selected one on the right with what it may touch, its write keys and
 * what it did. A token is held in component state only while its dialog is
 * open, never in a list or the store. Rotate is offered to the creator;
 * revoke to the creator or an admin.
 */

import { lazy, Suspense, useCallback, useRef, useState, type ReactNode } from 'react'
import { Ban, Bot, CalendarX, CheckCircle2, Clock, LockKeyhole, Plus, RefreshCw, ShieldAlert, UserX } from 'lucide-react'

import { api, contractApi } from '../api'
import { getResolvedLocale, tApiError, useT } from '../i18n'
import { isGetAgentClientsResponse } from '../lib/api-guards/operations/GetAgentClients'
import { isPostAgentClientsIdRevokeResponse } from '../lib/api-guards/operations/PostAgentClientsIdRevoke'
import { isPostAgentClientsIdRotateResponse } from '../lib/api-guards/operations/PostAgentClientsIdRotate'
import type { ApiResponse } from '../lib/api-types.generated'
import { readSavedWorkflowPage } from '../lib/list-contract'
import { PLATFORM_TAG } from '../lib/query-cache'
import { useRead } from '../lib/use-read'
import { relativeTime } from '../lib/relative-time'
import { useWorkflowStore } from '../store'
import { useActorNames, useViewer } from './agent-actors'
import {
  agentClientState,
  asksForWrites,
  clientBadge,
  writeBadge,
  type ClientBadge,
  sameSelection,
  stepsSummary,
  type AgentClient,
  type AgentClientList,
  type AgentClientState,
  type OutboundConnection,
  type Selection,
} from './agents-access-model'
import { AgentDetail, Segments, ServerGlyph } from './AgentsAccessDetail'
import { useConfirm } from './ConfirmDialog'
import { EmptyState } from './EmptyState'
import { LoadingSkeleton } from './LoadingSkeleton'
import { requestOperationsSection } from './operations-section-bus'
import type { BudgetEnvelope } from './recovery-center/recovery-center-model'
import { ActorGlyph } from './ui/ActorGlyph'
import { Button } from './ui/Button'
import { useWriteKeys } from './WriteKeysPanel'
import './AgentsAccessPanel.css'

const loadDialogs = () => import('./AgentClientDialogs')
const CreateAgentClientDialog = lazy(() => loadDialogs().then((module) => ({ default: module.CreateAgentClientDialog })))
const AgentTokenDialog = lazy(() => loadDialogs().then((module) => ({ default: module.AgentTokenDialog })))

type IssuedAgentClient = ApiResponse<'POST /agent-clients'>

const AGENT_CLIENT_TAGS = [PLATFORM_TAG, 'agent-clients'] as const
const AGENT_CLIENT_MUTATION_TAGS = ['agent-clients'] as const
const MCP_TAGS = [PLATFORM_TAG, 'mcp'] as const
const BUDGET_TAGS = [PLATFORM_TAG, 'org-config', 'billing'] as const
const WORKFLOW_TAGS = ['workflows'] as const

const STATE_ICON: Record<AgentClientState, ReactNode> = {
  active: <CheckCircle2 size={12} aria-hidden="true" />,
  expiring: <Clock size={12} aria-hidden="true" />,
  expired: <CalendarX size={12} aria-hidden="true" />,
  revoked: <Ban size={12} aria-hidden="true" />,
  removed: <UserX size={12} aria-hidden="true" />,
  reduced: <ShieldAlert size={12} aria-hidden="true" />,
}

const STATE_TONE: Record<AgentClientState, string> = {
  active: 'success', expiring: 'warning', expired: 'neutral', revoked: 'neutral', removed: 'danger', reduced: 'warning',
}

const CONNECTION_TONE: Record<OutboundConnection['status'], string> = {
  active: 'success', pending: 'neutral', failed: 'danger', disabled: 'neutral',
}

export type AgentsAccessPermissions = {
  readClients: boolean
  writeClients: boolean
  readMembers: boolean
  readKeys: boolean
  readConnections: boolean
}

const readClients = () => contractApi('GET /agent-clients', '/v1/agent-clients', undefined, { guard: isGetAgentClientsResponse })
const readConnections = async () => {
  const data = await api('/mcp/connections') as { connections?: OutboundConnection[] } | null
  return Array.isArray(data?.connections) ? data.connections : []
}
const readBudget = async () => await api('/billing/budget') as BudgetEnvelope
// Names the workflows an agent's calls were about; read once per visit.
const readWorkflowNames = async () => new Map((await readSavedWorkflowPage()).map((row) => [row.id, row.name]))
const NO_NAMES: ReadonlyMap<string, string> = new Map()

export function AgentsAccessPanel({ permissions }: { permissions: AgentsAccessPermissions }) {
  const { t } = useT()
  const confirm = useConfirm()
  const addToast = useWorkflowStore((state) => state.addToast)
  const bumpPlatformVersion = useWorkflowStore((state) => state.bumpPlatformVersion)
  const viewer = useViewer()
  // The write routes also require an editor-ranked role.
  const canWrite = permissions.writeClients && viewer.isEditor
  const names = useActorNames(permissions.readMembers)
  const { state: clients, reload: retryClients } = useRead(permissions.readClients ? readClients : null, AGENT_CLIENT_TAGS, 'agentClients.error.load')
  const writeKeys = useWriteKeys(permissions.readKeys)
  const keys = writeKeys.state
  const { state: connections } = useRead(permissions.readConnections ? readConnections : null, MCP_TAGS, 'mcpConnections.errors.loadFailed')
  const { state: budget } = useRead(readBudget, BUDGET_TAGS, 'budget.errorLoad')
  const showActivity = permissions.readKeys && viewer.isAdmin
  const { state: workflowList } = useRead(showActivity ? readWorkflowNames : null, WORKFLOW_TAGS, 'agentsAccess.activity.error')
  // Later pages belong to the first page they followed; re-reading it after a change drops them.
  const [pages, setPages] = useState<{ base: AgentClientList; clients: AgentClient[]; nextCursor: string | null } | null>(null)
  const [selected, setSelectedState] = useState<Selection | null>(null)
  const detailRef = useRef<HTMLDivElement | null>(null)
  // In one column the detail sits under the roster, so a pick brings it into view.
  const setSelected = (selection: Selection) => {
    setSelectedState(selection)
    if (window.matchMedia?.('(max-width: 1100px)').matches) {
      requestAnimationFrame(() => detailRef.current?.scrollIntoView({ block: 'start' }))
    }
  }
  const [creating, setCreating] = useState(false)
  const [issued, setIssued] = useState<{ name: string; token: string; rotated: boolean } | null>(null)
  const [busyId, setBusyId] = useState<string | null>(null)
  const [loadingMore, setLoadingMore] = useState(false)
  const newButtonRef = useRef<HTMLButtonElement | null>(null)
  // The control that opened the token dialog is often gone when it closes.
  const returnFocusRef = useRef<HTMLElement | null>(null)

  const firstPage = clients.kind === 'ready' ? clients.data : null
  const catalog = firstPage?.capabilities ?? []
  const workflowNames = workflowList.kind === 'ready' ? workflowList.data : NO_NAMES
  const following = pages !== null && pages.base === firstPage
  const extra = following ? pages.clients : []
  const clientRows = firstPage ? [...firstPage.clients, ...extra] : []
  const nextCursor = following ? pages.nextCursor : firstPage?.nextCursor ?? null
  const keyData = keys.kind === 'ready' ? keys.data : null
  const operator = keyData?.mcp.operator ?? null
  const connectionRows = connections.kind === 'ready' ? connections.data : []
  const budgetData = budget.kind === 'ready' ? budget.data : null

  const fallback: Selection = clientRows[0] ? { kind: 'client', id: clientRows[0].id } : operator ? { kind: 'operator' } : { kind: 'ai' }
  const exists = (selection: Selection | null) => {
    if (!selection) return false
    if (selection.kind === 'client') return clientRows.some((client) => client.id === selection.id)
    if (selection.kind === 'operator') return operator !== null
    if (selection.kind === 'steps') return keyData !== null
    if (selection.kind === 'connection') return connectionRows.some((connection) => connection.id === selection.id)
    return true
  }
  const current = exists(selected) ? selected! : fallback

  const refresh = useCallback(() => bumpPlatformVersion(AGENT_CLIENT_MUTATION_TAGS), [bumpPlatformVersion])

  const loadMore = async () => {
    if (!nextCursor || !firstPage) return
    const base = firstPage
    setLoadingMore(true)
    try {
      const next = await contractApi('GET /agent-clients', `/v1/agent-clients?cursor=${encodeURIComponent(nextCursor)}`,
        undefined, { guard: isGetAgentClientsResponse })
      setPages({ base, clients: [...extra, ...next.clients], nextCursor: next.nextCursor })
    } catch (error) {
      addToast(tApiError(error) || t('agentClients.error.load'), 'error')
    } finally {
      setLoadingMore(false)
    }
  }

  const created = (result: IssuedAgentClient) => {
    returnFocusRef.current = newButtonRef.current
    setCreating(false)
    setSelectedState({ kind: 'client', id: result.client.id })
    setIssued({ name: result.client.name, token: result.token, rotated: false })
    refresh()
  }

  const rotate = async (client: AgentClient) => {
    if (!(await confirm({
      title: t('agentClients.rotate.title', { name: client.name }),
      body: t('agentClients.rotate.body', { last4: client.tokenLast4 }),
      confirmLabel: t('agentClients.action.rotate'),
      tone: 'danger',
    }))) return
    returnFocusRef.current = document.getElementById(`agent-client-rotate-${client.id}`)
    setBusyId(client.id)
    try {
      // The new token must have a dialog to land in before the old one dies.
      await loadDialogs()
      // A private signal keeps the token-bearing response out of request dedup.
      const result = await contractApi('POST /agent-clients/{id}/rotate', `/v1/agent-clients/${encodeURIComponent(client.id)}/rotate`, {},
        { guard: isPostAgentClientsIdRotateResponse, signal: new AbortController().signal })
      setIssued({ name: result.client.name, token: result.token, rotated: true })
      refresh()
    } catch (error) {
      addToast(tApiError(error) || t('agentClients.error.rotate'), 'error')
    } finally {
      setBusyId(null)
    }
  }

  const revoke = async (client: AgentClient) => {
    const capabilities = client.capabilities.map((capability) => t(`agentClients.capability.${capability}.label`)).join(', ')
    if (!(await confirm({
      title: t('agentClients.revoke.title', { name: client.name }),
      body: client.origin === 'oauth'
        ? t('agentClients.revoke.bodyOauth', { capabilities })
        : t('agentClients.revoke.body', { last4: client.tokenLast4, capabilities }),
      confirmLabel: t('agentClients.action.revoke'),
      tone: 'danger',
    }))) return
    setBusyId(client.id)
    try {
      await contractApi('POST /agent-clients/{id}/revoke', `/v1/agent-clients/${encodeURIComponent(client.id)}/revoke`, undefined,
        { guard: isPostAgentClientsIdRevokeResponse })
      addToast(t('agentClients.revoke.done', { name: client.name }), 'success')
      refresh()
    } catch (error) {
      addToast(tApiError(error) || t('agentClients.error.revoke'), 'error')
    } finally {
      setBusyId(null)
    }
  }

  const closeToken = () => {
    setIssued(null)
    const target = returnFocusRef.current
    returnFocusRef.current = null
    requestAnimationFrame(() => (target?.isConnected ? target : newButtonRef.current)?.focus())
  }

  const locale = getResolvedLocale()
  const selectedClient = current.kind === 'client' ? clientRows.find((client) => client.id === current.id) ?? null : null
  const selectedConnection = current.kind === 'connection' ? connectionRows.find((connection) => connection.id === current.id) ?? null : null
  const steps = keyData ? stepsSummary(keyData) : null

  return (
    <div className="we-agents" data-testid="agents-access">
      <nav className="we-agents__roster" aria-label={t('agentsAccess.roster')} data-testid="agent-clients-panel">
        <Group
          label={t('agentsAccess.group.external')}
          action={canWrite && clients.kind === 'ready' && (
            <Button ref={newButtonRef} size="sm" variant="ghost" onClick={() => setCreating(true)} data-testid="agent-client-new"
              aria-label={t('agentClients.action.new')} title={t('agentClients.action.new')}>
              <Plus size={15} aria-hidden="true" />
            </Button>
          )}
        >
          {permissions.readClients && clients.kind === 'loading' && <LoadingSkeleton rows={2} label={t('common.loading')} />}
          {clients.kind === 'forbidden' && (
            <EmptyState icon={<LockKeyhole size={18} />} kicker={t('agentClients.forbidden.kicker')} body={t('agentClients.forbidden.body')} testId="agent-clients-forbidden" />
          )}
          {clients.kind === 'error' && (
            <div className="we-agents__error" role="alert">
              <span>{clients.message}</span>
              <Button size="sm" variant="secondary" onClick={retryClients}>
                <RefreshCw size={13} aria-hidden="true" /> {t('common.retry')}
              </Button>
            </div>
          )}
          {clients.kind === 'ready' && clientRows.length === 0 && !operator && (
            <EmptyState icon={<Bot size={18} />} kicker={t('agentClients.empty.kicker')} body={t('agentClients.empty.body')} testId="agent-clients-empty" />
          )}
          {clientRows.map((client) => {
            const state = agentClientState(client)
            const writes = asksForWrites(client.capabilities, catalog)
            const lastCall = client.lastUsedAt
              ? t('agentsAccess.lastCall', { when: relativeTime(client.lastUsedAt, locale) })
              : t('agentsAccess.neverCalled')
            return (
              <RosterItem
                key={client.id}
                selected={sameSelection(current, { kind: 'client', id: client.id })}
                onSelect={() => setSelected({ kind: 'client', id: client.id })}
                glyph={<ActorGlyph actor={{ kind: 'agent', name: client.name, monogram: null }} size="lg" />}
                name={<span className="we-agents__mono">{client.name}</span>}
                meta={[t(writes ? 'agentsAccess.readWrite' : 'agentsAccess.readOnly'), lastCall]}
                testId={`agent-client-${client.id}`}
                openTestId={`agent-client-open-${client.id}`}
                state={state}
                badge={<RosterBadge badge={clientBadge(client, keyData, catalog)} testId={`agent-client-state-${client.id}`} />}
              />
            )
          })}
          {nextCursor && (
            <div className="we-agents__more">
              <Button size="sm" variant="secondary" loading={loadingMore} loadingLabel={t('common.loading')} onClick={() => void loadMore()}>
                {t('agentClients.action.more')}
              </Button>
            </div>
          )}
          {operator && (
            <RosterItem
              selected={current.kind === 'operator'}
              onSelect={() => setSelected({ kind: 'operator' })}
              glyph={<ActorGlyph actor={{ kind: 'system', name: null, monogram: null }} size="lg" />}
              name={t('agentsAccess.operator.name')}
              meta={[t('agentsAccess.operator.meta')]}
              testId="agents-access-operator"
              badge={<RosterBadge badge={writeBadge(operator.writeTools, operator.result)} />}
            />
          )}
        </Group>

        <Group label={t('actor.kind.ai')}>
          <RosterItem
            selected={current.kind === 'ai'}
            onSelect={() => setSelected({ kind: 'ai' })}
            glyph={<ActorGlyph actor={{ kind: 'ai', name: null, monogram: null }} size="lg" />}
            name={t('agentsAccess.ai.name')}
            meta={[
              t('agentsAccess.ai.proposesOnly'),
              budgetData && typeof budgetData.monthlyUsdSpent === 'number'
                ? typeof budgetData.monthlyUsdLimit === 'number' && budgetData.monthlyUsdLimit > 0
                  ? t('agentsAccess.ai.spentOf', { spent: Math.round(budgetData.monthlyUsdSpent), limit: Math.round(budgetData.monthlyUsdLimit) })
                  : t('agentsAccess.ai.spent', { spent: Math.round(budgetData.monthlyUsdSpent) })
                : null,
            ]}
            testId="agents-access-ai"
            badge={<span className="we-pill we-agents__badge" data-tone="neutral">{t('agentsAccess.badge.propose')}</span>}
          />
        </Group>

        {steps && (
          <Group label={t('agentsAccess.group.steps')}>
            <RosterItem
              selected={current.kind === 'steps'}
              onSelect={() => setSelected({ kind: 'steps' })}
              glyph={<ActorGlyph actor={{ kind: 'agent', name: null, monogram: null }} size="lg" />}
              name={steps.steps === 0 ? t('agentsAccess.steps.none') : t('agentsAccess.steps.count', { count: steps.steps })}
              meta={steps.steps === 0
                ? [t('writeKeys.kind.agent.hint')]
                : [t('agentsAccess.steps.workflows', { count: steps.workflows }), t(`writeKeys.result.${keyData!.agent.result}`)]}
              testId="agents-access-steps"
              badge={steps.blocked > 0 && (
                <span className="we-pill we-agents__badge" data-tone="warning">{t('agentsAccess.steps.blocked', { count: steps.blocked })}</span>
              )}
            />
          </Group>
        )}

        {permissions.readConnections && connections.kind === 'ready' && (
          <Group label={t('agentsAccess.group.outbound')}>
            {connectionRows.length === 0 && <p className="we-agents__empty">{t('mcpConnections.list.empty')}</p>}
            {connectionRows.map((connection) => (
              <RosterItem
                key={connection.id}
                selected={sameSelection(current, { kind: 'connection', id: connection.id })}
                onSelect={() => setSelected({ kind: 'connection', id: connection.id })}
                glyph={<ServerGlyph alias={connection.alias} size="lg" />}
                name={<span className="we-agents__mono">{connection.alias}</span>}
                meta={[
                  connection.transport,
                  t('agentsAccess.outbound.tools', { count: connection.toolCount ?? 0 }),
                  t('agentsAccess.outbound.shown', { count: connection.shownToAiCount ?? 0 }),
                  // Only an enabled, healthy connection's write tools can be called.
                  connection.enabled && connection.status === 'active' && (connection.writeSideCount ?? 0) > 0
                    ? t('agentsAccess.outbound.writeSide', { count: connection.writeSideCount })
                    : null,
                ]}
                testId={`agents-access-connection-${connection.id}`}
                badge={(
                  <span className="we-pill we-agents__badge" data-tone={CONNECTION_TONE[connection.status]}>
                    {t(`agentsAccess.outbound.status.${connection.status}`)}
                  </span>
                )}
              />
            ))}
          </Group>
        )}

        <p className="we-agents__footnote">
          {t('agentsAccess.footnote.before')}
          <button type="button" className="we-agents__link" onClick={() => requestOperationsSection('access')}>{t('operations.section.access.label')}</button>
          {t('agentsAccess.footnote.after')}
        </p>
      </nav>

      <div ref={detailRef} className="we-agents__detail" data-testid="agents-access-detail">
        {permissions.readClients && clients.kind === 'loading' ? <LoadingSkeleton rows={4} label={t('common.loading')} /> : <AgentDetail
          selection={current}
          client={selectedClient}
          catalog={catalog.map((capability) => capability.name)}
          workflowNames={workflowNames}
          connection={selectedConnection}
          budget={budgetData}
          names={names}
          canWrite={canWrite}
          viewer={viewer}
          busy={busyId !== null}
          writeKeys={permissions.readKeys ? writeKeys : null}
          showActivity={showActivity}
          onRotate={(client) => void rotate(client)}
          onRevoke={(client) => void revoke(client)}
        />}
      </div>

      {creating && firstPage && (
        <Suspense fallback={null}>
          <CreateAgentClientDialog catalog={firstPage} onClose={() => setCreating(false)} onCreated={created} />
        </Suspense>
      )}
      {issued && (
        <Suspense fallback={null}>
          <AgentTokenDialog clientName={issued.name} token={issued.token} rotated={issued.rotated} onClose={closeToken} />
        </Suspense>
      )}
    </div>
  )
}

function Group({ label, action, children }: { label: string; action?: ReactNode; children: ReactNode }) {
  return (
    <section className="we-agents__group" aria-label={label}>
      <header className="we-agents__group-head">
        <h4>{label}</h4>
        {action}
      </header>
      <ul className="we-agents__items">{children}</ul>
    </section>
  )
}

function RosterBadge({ badge, testId }: { badge: ClientBadge; testId?: string }) {
  const { t } = useT()
  if (badge.kind === 'state') {
    return (
      <span className="we-pill we-agents__badge" data-tone={STATE_TONE[badge.state]} data-testid={testId}>
        {STATE_ICON[badge.state]} {t(`agentClients.state.${badge.state}`)}
      </span>
    )
  }
  const label = badge.kind === 'read' ? 'agentsAccess.badge.read'
    : badge.on === null ? 'agentsAccess.badge.canWrite' : badge.on ? 'agentsAccess.badge.writesOn' : 'agentsAccess.badge.writesOff'
  return <span className="we-pill we-agents__badge" data-tone={badge.kind === 'writes' && badge.on ? 'success' : 'neutral'} data-testid={testId}>{t(label)}</span>
}

function RosterItem({ selected, onSelect, glyph, name, meta, badge, testId, openTestId, state }: {
  selected: boolean
  onSelect: () => void
  glyph: ReactNode
  name: ReactNode
  meta: (string | null)[]
  badge: ReactNode
  testId: string
  openTestId?: string
  state?: AgentClientState
}) {
  const dimmed = state === 'revoked' || state === 'expired'
  return (
    <li className="we-agents__item" data-testid={testId} data-state={state} data-dimmed={dimmed || undefined} data-selected={selected || undefined}>
      <button type="button" className="we-agents__select" aria-current={selected || undefined} onClick={onSelect} data-testid={openTestId}>
        {glyph}
        <span className="we-agents__item-text">
          <span className="we-agents__item-name">{name}</span>
          <span className="we-agents__item-meta"><Segments parts={meta} /></span>
        </span>
      </button>
      {badge}
    </li>
  )
}
