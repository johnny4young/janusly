import type { NeedsYou, NeedsYouItem } from '../lib/api-types.generated'

const at = (offsetMs: number) => new Date(Date.now() + offsetMs).toISOString()
const MIN = 60_000

/** One decision of every inbox kind, with real deadlines on the approvals. */
export function inboxItems(): NeedsYouItem[] {
  return [
    {
      kind: 'tool_approval', id: 'ta-late', runId: 'run-2', nodeId: 'post', workflowId: 'wf-2', tool: 'http.request',
      title: 'POST crm.acme.io/contacts', workflowName: 'Lead enrichment', requester: { kind: 'agent', id: 'agent:a2', name: 'ops-claude' },
      since: at(-4 * MIN), expiresAt: at(26 * MIN), onTimeout: 'auto_reject',
    },
    {
      kind: 'tool_approval', id: 'ta-soon', runId: 'run-1', nodeId: 'refund', workflowId: 'wf-1', tool: 'http.request',
      title: 'Refund $49.00', workflowName: 'Customer refunds', requester: { kind: 'agent', id: 'agent:a1', name: 'triage-agent' },
      since: at(-12 * MIN), expiresAt: at(18 * MIN), onTimeout: 'auto_reject',
    },
    {
      kind: 'handoff', id: 'ho-1', handoffKind: 'authoring_question', workflowId: null, askedBy: { kind: 'person', id: 'marco', name: 'marco@acme.test' },
      title: 'Which timezone should the on-call window use?', workflowName: 'PagerDuty snooze', requester: { kind: 'ai', id: 'ai:janusly', name: 'Janusly AI' },
      since: at(-30 * MIN), expiresAt: null, onTimeout: null,
    },
    {
      kind: 'recovery_patch', id: 'case-1', runId: 'run-3', nodeId: 'post', workflowId: 'wf-3', title: 'Recovery patch for Invoice sync',
      workflowName: 'Invoice sync', requester: { kind: 'agent', id: 'agent:a2', name: 'ops-claude' },
      since: at(-120 * MIN), expiresAt: null, onTimeout: null,
    },
    {
      kind: 'publish_request', id: 'pr-1', workflowId: 'wf-4', reasons: ['writes'], requestedBy: 'agent:a2',
      title: 'Churn digest', workflowName: 'Churn digest', requester: { kind: 'agent', id: 'agent:a2', name: 'ops-claude' },
      since: at(-50 * MIN), expiresAt: at(20 * 60 * MIN), onTimeout: 'expire',
    },
    {
      kind: 'human_form', runId: 'run-5', nodeId: 'sign', workflowId: 'wf-5', title: 'Approve a 25% discount for Northwind',
      workflowName: 'Quote approval', requester: { kind: 'person', id: 'jon', name: 'jon@acme.test' },
      since: at(-240 * MIN), expiresAt: null, onTimeout: null,
    },
  ]
}

export function inbox(items = inboxItems(), byYou = 9, byOthers = 5): NeedsYou {
  return { items, decidedToday: { since: at(-8 * 60 * MIN), byYou, byOthers } }
}
