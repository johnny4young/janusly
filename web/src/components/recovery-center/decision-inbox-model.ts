import type { NeedsYouItem } from '../../lib/api-types.generated'

export type InboxFilter = 'all' | 'approvals' | 'drafts' | 'handoffs' | 'forms'

export const INBOX_FILTERS: readonly InboxFilter[] = ['all', 'approvals', 'drafts', 'handoffs', 'forms']

type Kind = NeedsYouItem['kind']

/** How the decision pane frames a kind: its kind line and how it is answered. */
export type DecisionFamily = 'write' | 'step' | 'recovery' | 'draft' | 'handoff' | 'form'

/** Per kind: the label a row carries, its filter, what the requester asks (an i18n suffix) and its pane family. */
const KINDS: Record<Kind, { label: string; filter: Exclude<InboxFilter, 'all'>; ask: string; family: DecisionFamily }> = {
  tool_approval: { label: 'approval', filter: 'approvals', ask: 'write', family: 'write' },
  agent_gate: { label: 'approval', filter: 'approvals', ask: 'write', family: 'write' },
  approval: { label: 'approval', filter: 'approvals', ask: 'approval', family: 'step' },
  // A recovery patch is a write a person approves before it runs.
  recovery_patch: { label: 'recovery', filter: 'approvals', ask: 'patch', family: 'recovery' },
  publish_request: { label: 'draft', filter: 'drafts', ask: 'publish', family: 'draft' },
  handoff: { label: 'handoff', filter: 'handoffs', ask: 'handoff', family: 'handoff' },
  human_form: { label: 'form', filter: 'forms', ask: 'form', family: 'form' },
}

export function familyOf(item: NeedsYouItem): DecisionFamily {
  return KINDS[item.kind].family
}

export function kindLabel(item: NeedsYouItem): string {
  return KINDS[item.kind].label
}

export function filterOf(item: NeedsYouItem): Exclude<InboxFilter, 'all'> {
  return KINDS[item.kind].filter
}

/** The i18n key for what the requester is asking. */
export function askKey(item: NeedsYouItem): string {
  return `home.inbox.ask.${KINDS[item.kind].ask}`
}

/** The workflow a decision belongs to, when its title does not already name it. */
export function contextName(item: NeedsYouItem): string | null {
  return item.workflowName && item.workflowName !== item.title ? item.workflowName : null
}

export type DecisionTarget =
  | { kind: 'run'; runId: string }
  | { kind: 'recovery'; caseId: string }
  | { kind: 'draft' }
  | { kind: 'session' }

/** Where a decision is made today; handoffs have no answer surface yet. */
export function decisionTarget(item: NeedsYouItem): DecisionTarget | null {
  switch (item.kind) {
    case 'tool_approval':
    case 'approval':
    case 'human_form': return { kind: 'run', runId: item.runId }
    case 'recovery_patch': return { kind: 'recovery', caseId: item.id }
    case 'publish_request': return { kind: 'draft' }
    case 'agent_gate': return { kind: 'session' }
    case 'handoff': return null
  }
}

/** A stable key per decision; run steps have no id of their own. */
export function decisionKey(item: NeedsYouItem): string {
  return 'id' in item && item.id ? `${item.kind}:${item.id}` : `${item.kind}:${item.runId}:${item.nodeId}`
}

export function filterCounts(items: readonly NeedsYouItem[]): Record<InboxFilter, number> {
  const counts: Record<InboxFilter, number> = { all: items.length, approvals: 0, drafts: 0, handoffs: 0, forms: 0 }
  for (const item of items) counts[filterOf(item)] += 1
  return counts
}

function instant(value: string | null | undefined): number {
  return value ? Date.parse(value) : Number.NaN
}

/** Real deadlines soonest first, then the rest oldest first. */
export function sectionInbox(items: readonly NeedsYouItem[], filter: InboxFilter): { closing: NeedsYouItem[]; open: NeedsYouItem[] } {
  const shown = filter === 'all' ? items : items.filter((item) => filterOf(item) === filter)
  const closing = shown.filter((item) => Number.isFinite(instant(item.expiresAt)))
    .sort((a, b) => instant(a.expiresAt) - instant(b.expiresAt))
  const open = shown.filter((item) => !Number.isFinite(instant(item.expiresAt)))
    .sort((a, b) => (instant(a.since) || Infinity) - (instant(b.since) || Infinity))
  return { closing, open }
}

/** The first row a filter shows, as the list orders it. */
export function firstDecision(items: readonly NeedsYouItem[], filter: InboxFilter): NeedsYouItem | null {
  const { closing, open } = sectionInbox(items, filter)
  return closing[0] ?? open[0] ?? null
}

const EXPIRING_SOON_MS = 30 * 60_000

/** Approvals that lapse within the next thirty minutes. */
export function expiringApprovals(items: readonly NeedsYouItem[], now: number): number {
  return items.filter((item) => {
    if (kindLabel(item) !== 'approval') return false
    const left = instant(item.expiresAt) - now
    return left > 0 && left <= EXPIRING_SOON_MS
  }).length
}

/** The next selection when J/K moves through the visible rows. */
export function step(keys: readonly string[], current: string | null, delta: 1 | -1): string | null {
  if (keys.length === 0) return null
  const index = current === null ? -1 : keys.indexOf(current)
  if (index === -1) return keys[delta === 1 ? 0 : keys.length - 1]!
  return keys[Math.min(keys.length - 1, Math.max(0, index + delta))]!
}
