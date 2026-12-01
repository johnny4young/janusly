import { useMemo } from 'react'
import { contractApi } from '../../api'
import { useNow } from '../../hooks/useNow'
import { getResolvedLocale, useT } from '../../i18n'
import { agentActor, SYSTEM_ACTOR } from '../../lib/actors'
import { isGetAgentClientsResponse } from '../../lib/api-guards/operations/GetAgentClients'
import { compactAgo, relativeTime } from '../../lib/relative-time'
import { PLATFORM_TAG } from '../../lib/query-cache'
import { useRead } from '../../lib/use-read'
import { ACTIVITY_WINDOW_MS, asksForWrites, type AgentClientList } from '../agents-access-model'
import { ActorGlyph } from '../ui/ActorGlyph'
import './home-decision-inbox.css'

const AGENT_TAGS = [PLATFORM_TAG, 'agent-clients'] as const
const MAX_AGENTS = 3

const readClients = () => contractApi('GET /agent-clients', '/v1/agent-clients', undefined, { guard: isGetAgentClientsResponse })

type WorkingAgent = { id: string; name: string; lastUsedAt: string; readOnly: boolean }

/** Live clients that called within the last day, most recent first; read-only when no granted capability writes. */
export function workingAgents(list: AgentClientList, now: number): WorkingAgent[] {
  return list.clients
    .filter((client) => client.status === 'active' && client.lastUsedAt !== null
      && now - Date.parse(client.lastUsedAt) <= ACTIVITY_WINDOW_MS)
    .sort((a, b) => Date.parse(b.lastUsedAt!) - Date.parse(a.lastUsedAt!))
    .slice(0, MAX_AGENTS)
    .map((client) => ({
      id: client.id,
      name: client.name,
      lastUsedAt: client.lastUsedAt!,
      readOnly: !asksForWrites(client.capabilities, list.capabilities),
    }))
}

/** Who is working in the workspace right now: recently active agents and the runs in flight. */
export function HomeWorkingNow({
  canReadAgents,
  activeRunCount,
  onOpenAgents,
  onOpenRuns,
}: {
  canReadAgents: boolean
  /** Null when the viewer cannot read runs. */
  activeRunCount: number | null
  onOpenAgents: () => void
  onOpenRuns: () => void
}) {
  const { t } = useT()
  // Labels are minute-precise, so the list follows the shared clock a minute at a time.
  const minute = Math.floor(useNow() / 60_000) * 60_000
  const { state } = useRead(canReadAgents ? readClients : null, AGENT_TAGS, 'home.workingNow.title')
  const data = state.kind === 'ready' ? state.data : null
  const agents = useMemo(() => data ? workingAgents(data, minute) : [], [data, minute])
  const runs = activeRunCount ?? 0
  if (agents.length === 0 && runs === 0) return null
  const locale = getResolvedLocale()
  return (
    <section className="we-home-working" aria-labelledby="we-home-working-title" data-testid="home-working-now">
      <h2 id="we-home-working-title">{t('home.workingNow.title')}</h2>
      <ul>
        {agents.map((agent) => {
          // A call within the current minute is later than the floored clock; read it as now, not ahead.
          const lastUsed = Date.parse(agent.lastUsedAt)
          const at = Math.max(minute, lastUsed)
          // The sidebar column is narrow: the visible label drops "ago"; the title and reader keep it.
          const meta = agent.readOnly ? t('home.workingNow.readOnly') : compactAgo(agent.lastUsedAt, locale, at)
          // Under a minute the label reads "now"; the title says the same instead of counting seconds.
          const titleAt = Math.round((at - lastUsed) / 1000) < 60 ? lastUsed : at
          const title = t('home.workingNow.agentTitle', { name: agent.name, when: relativeTime(agent.lastUsedAt, locale, titleAt) })
          return (
            <li key={agent.id}>
              <button
                type="button"
                onClick={onOpenAgents}
                title={title}
                data-testid={`home-working-agent-${agent.id}`}
              >
                <span aria-hidden="true" className="we-home-working__agent">
                  <ActorGlyph actor={agentActor(agent.name)} size="sm" withName />
                  <span className="we-home-working__meta" data-read-only={agent.readOnly || undefined}>{meta}</span>
                </span>
                <span className="we-sr-only">{agent.readOnly ? `${title} · ${meta}` : title}</span>
              </button>
            </li>
          )
        })}
        {runs > 0 && (
          <li>
            <button type="button" onClick={onOpenRuns} data-testid="home-working-runs">
              <span aria-hidden="true"><ActorGlyph actor={SYSTEM_ACTOR} size="sm" /></span>
              <span className="we-home-working__runs">{t('home.workingNow.runs', { count: runs })}</span>
            </button>
          </li>
        )}
      </ul>
    </section>
  )
}
