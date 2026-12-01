import type { ApiResponse } from '../lib/api-types.generated'
import type { McpConnection } from '../types'

export type AgentClientList = ApiResponse<'GET /agent-clients'>
export type AgentClient = AgentClientList['clients'][number]
export type AgentCapability = AgentClient['capabilities'][number]
export type AgentClientDetail = ApiResponse<'GET /agent-clients/{id}'>
export type WriteKeys = ApiResponse<'GET /write-keys'>
export type WriteResult = WriteKeys['mcp']['result']
export type AuditRow = ApiResponse<'GET /audit'>['rows'][number]
export type OutboundConnection = McpConnection & {
  exposeToAi?: boolean
  toolCount?: number
  shownToAiCount?: number
  writeSideCount?: number
}

/** The roster row on the left; `client` and `connection` carry their id. */
export type Selection =
  | { kind: 'client'; id: string }
  | { kind: 'operator' }
  | { kind: 'ai' }
  | { kind: 'steps' }
  | { kind: 'connection'; id: string }

export function sameSelection(a: Selection | null, b: Selection): boolean {
  if (!a || a.kind !== b.kind) return false
  return !('id' in a) || a.id === (b as { id: string }).id
}

export const JANUSLY_AI_ACTOR = 'ai:janusly'
export const ACTIVITY_WINDOW_MS = 24 * 60 * 60 * 1000
export const ACTIVITY_ROWS = 5

export function agentActorId(clientId: string): string {
  return `agent:${clientId}`
}

const EXPIRING_MS = 7 * 24 * 60 * 60 * 1000

export type AgentClientState = 'active' | 'expiring' | 'expired' | 'revoked' | 'removed' | 'reduced'

/** One state per client, most severe first; the server already enforces each. */
export function agentClientState(client: AgentClient, now = Date.now()): AgentClientState {
  if (client.status === 'revoked') return 'revoked'
  if (client.status === 'expired') return 'expired'
  if (client.creatorAccess.state === 'removed') return 'removed'
  if (client.creatorAccess.state === 'reduced') return 'reduced'
  const expiresAt = Date.parse(client.expiresAt)
  if (Number.isFinite(expiresAt) && expiresAt - now <= EXPIRING_MS) return 'expiring'
  return 'active'
}

export type CapabilityCatalog = AgentClientList['capabilities']

/** Whether any capability reaches a business write, as the server classifies it. */
export function asksForWrites(capabilities: readonly AgentCapability[], catalog: CapabilityCatalog): boolean {
  return catalog.some((entry) => entry.writes && capabilities.includes(entry.name))
}

export type ClientBadge =
  | { kind: 'state'; state: Exclude<AgentClientState, 'active'> }
  /** `on` is null when the viewer cannot read the write keys. */
  | { kind: 'writes'; on: boolean | null }
  | { kind: 'read' }

/** The badge for a write ceiling: read-only, or whether the write keys let it write. */
export function writeBadge(writeTools: readonly string[], result: WriteResult): ClientBadge {
  return writeTools.length > 0 ? { kind: 'writes', on: result === 'allowed' } : { kind: 'read' }
}

/** The roster badge: a state that stops or limits the client wins over its write posture. */
export function clientBadge(client: AgentClient, keys: WriteKeys | null, catalog: CapabilityCatalog, now = Date.now()): ClientBadge {
  const state = agentClientState(client, now)
  if (state !== 'active') return { kind: 'state', state }
  const gate = keys?.mcp.agents.find((agent) => agent.id === client.id)
  if (gate) return writeBadge(gate.writeTools, gate.result)
  return asksForWrites(client.capabilities, catalog) ? { kind: 'writes', on: null } : { kind: 'read' }
}

/** Tool namespaces a reader recognizes, in the order they are listed. */
const AREAS = ['workflows', 'drafts', 'runs', 'dlq', 'recovery', 'credentials', 'publish', 'qualifications', 'sessions'] as const
export type Area = typeof AREAS[number]

/** The areas a set of tools touches, in a fixed order. */
export function toolAreas(tools: readonly string[]): Area[] {
  const prefixes = new Set(tools.map((tool) => tool.split('.')[0]))
  return AREAS.filter((area) => prefixes.has(area))
}

export type ClientTouch = {
  readTools: string[]
  writeTools: string[]
  notGranted: AgentCapability[]
  lost: { capability: AgentCapability; permissions: string[] }[]
}

/**
 * What a client may touch: its read tools, and the business writes it can
 * still make (the write keys' list, which drops what the creator lost, when
 * the viewer can read it, else the server's per-capability list), plus the
 * capabilities it was not given.
 */
export function clientTouch(
  detail: AgentClientDetail,
  catalog: readonly AgentCapability[],
  liveWriteTools: readonly string[] | null,
): ClientTouch {
  const tools = [...new Set(detail.capabilities.flatMap((capability) => capability.tools))].sort()
  const writes = new Set(detail.capabilities.flatMap((capability) => capability.writeTools))
  const live = liveWriteTools && new Set(liveWriteTools)
  const granted = new Set(detail.client.capabilities)
  return {
    readTools: tools.filter((tool) => !writes.has(tool)),
    writeTools: tools.filter((tool) => writes.has(tool) && (!live || live.has(tool))),
    notGranted: catalog.filter((capability) => !granted.has(capability)),
    lost: detail.capabilities
      .filter((capability) => capability.missingPermissions.length > 0)
      .map((capability) => ({ capability: capability.name, permissions: capability.missingPermissions })),
  }
}

export type ActivityOutcome = 'read' | 'write' | 'refused' | 'request'

export type ActivityEntry = {
  id: string
  at: string | null
  name: string
  outcome: ActivityOutcome
  subject: { workflowId?: string; runId?: string; caseId?: string; draftId?: string; deadLetterId?: string }
  refusedBy: { result: WriteResult; key: string } | null
  rateLimited: boolean
  transport: string | null
}

const RESULTS: ReadonlySet<string> = new Set(['allowed', 'blocked_by_server', 'blocked_by_consent', 'blocked_by_ceiling'])
const SUBJECT_KEYS = ['workflowId', 'runId', 'caseId', 'draftId', 'deadLetterId'] as const

function record(value: unknown): Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value) ? value as Record<string, unknown> : {}
}

/** One audit row as the activity list reads it. Janusly AI rows are requests. */
export function activityEntry(row: AuditRow): ActivityEntry {
  const metadata = record(row.metadata)
  const subject: ActivityEntry['subject'] = {}
  for (const key of SUBJECT_KEYS) {
    const value = record(metadata.subject)[key]
    if (typeof value === 'string') subject[key] = value
  }
  if (row.action !== 'mcp.tool.invoked') {
    const workflowId = row.targetType === 'workflow' && row.targetId ? row.targetId : undefined
    return {
      id: row.id,
      at: row.createdAt,
      name: row.action,
      outcome: row.action === 'ai.workflow.proposal_guarded' ? 'refused' : 'request',
      subject: workflowId ? { workflowId } : subject,
      refusedBy: null,
      rateLimited: false,
      transport: null,
    }
  }
  const refused = record(metadata.refusedBy)
  return {
    id: row.id,
    at: row.createdAt,
    name: row.targetId ?? row.action,
    outcome: metadata.allowed !== true ? 'refused' : metadata.write === true ? 'write' : 'read',
    subject,
    refusedBy: typeof refused.result === 'string' && RESULTS.has(refused.result) && typeof refused.key === 'string'
      ? { result: refused.result as WriteResult, key: refused.key }
      : null,
    rateLimited: metadata.phase === 'rate_limit',
    transport: typeof metadata.transport === 'string' ? metadata.transport : null,
  }
}

export type StepsSummary = { steps: number; workflows: number; blocked: number }

export function stepsSummary(keys: WriteKeys): StepsSummary {
  const steps = keys.agent.steps
  return {
    steps: steps.length,
    workflows: new Set(steps.map((step) => step.workflowId)).size,
    blocked: steps.filter((step) => step.result !== 'allowed').length,
  }
}

/** Plain verbs for the server's write tools, in the order "Can change" lists them. */
const WRITE_VERBS = [
  ['saveWorkflows', ['workflows.save']],
  ['publishWorkflows', ['workflows.publish']],
  ['startRuns', ['runs.start']],
  ['cancelRuns', ['runs.cancel']],
  ['retryDeadLetters', ['dlq.redrive']],
  ['applyRecovery', ['recovery.cases.diagnose', 'recovery.cases.validate', 'recovery.cases.apply']],
  ['pauseWorkflows', ['workflows.pause', 'workflows.resume']],
  ['switchWorkflows', ['workflows.deactivate', 'workflows.reactivate']],
  ['rollBackWorkflows', ['workflows.rollback']],
] as const satisfies readonly (readonly [string, readonly string[]])[]

export type WriteVerb = typeof WRITE_VERBS[number][0]

/** Write tools grouped under one verb each; a tool no verb fully covers stays by its exact id. */
export type WriteGroup = { verb: WriteVerb | null; tools: string[] }

export function writeGroups(tools: readonly string[]): WriteGroup[] {
  const left = new Set(tools)
  const groups: WriteGroup[] = []
  for (const [verb, members] of WRITE_VERBS) {
    // A verb names its whole group, so it only stands for tools the actor holds all of.
    if (!members.every((tool) => left.has(tool))) continue
    for (const tool of members) left.delete(tool)
    groups.push({ verb, tools: [...members] })
  }
  return [...groups, ...[...left].sort().map((tool) => ({ verb: null, tools: [tool] }))]
}
