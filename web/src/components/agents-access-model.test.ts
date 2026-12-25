import { describe, expect, it } from 'vitest'

import {
  activityEntry,
  asksForWrites,
  clientBadge,
  clientTouch,
  sameSelection,
  writeBadge,
  stepsSummary,
  toolAreas,
  writeGroups,
  type AgentClient,
  type AgentClientDetail,
  type AuditRow,
  type CapabilityCatalog,
  type WriteKeys,
} from './agents-access-model'

const client = (overrides: Partial<AgentClient> = {}) => ({
  id: 'c1', name: 'ops', status: 'active', capabilities: ['read', 'operate'], scope: { workflowIds: [], tags: [] },
  rateLimitPerMinute: 60, tokenLast4: 'abcd', createdBy: 'me', createdAt: '', tokenIssuedAt: '', expiresAt: '2099-01-01T00:00:00Z',
  revokedAt: null, lastUsedAt: null, gateTools: [], captureContent: false,
  gateAssignee: null, gateEscalateTo: null, escalateAfterSeconds: null, origin: 'static',
  creatorAccess: { state: 'member', missingPermissions: [] }, ...overrides,
}) as AgentClient

const catalog = [
  { name: 'read', writes: false }, { name: 'propose', writes: false }, { name: 'operate', writes: true },
] as unknown as CapabilityCatalog

const keys = (result: string, writeTools = ['runs.start']) => ({
  mcp: { agents: [{ id: 'c1', name: 'ops', result, writeTools }] },
  agent: { steps: [] },
}) as unknown as WriteKeys

const row = (overrides: Omit<Partial<AuditRow>, 'metadata'> & { metadata?: Record<string, unknown> | null }): AuditRow => ({
  id: 'r', orgId: 'o', userId: 'agent:c1', action: 'mcp.tool.invoked', targetType: 'mcp_tool', targetId: 'runs.status',
  createdAt: '2026-11-30T10:00:00Z', ...overrides, metadata: (overrides.metadata ?? null) as AuditRow['metadata'],
})

describe('agents access model', () => {
  it('badges a client by state first, then by whether the write keys let it write', () => {
    expect(clientBadge(client({ status: 'revoked' }), keys('allowed'), catalog)).toEqual({ kind: 'state', state: 'revoked' })
    expect(clientBadge(client({ capabilities: ['read', 'propose'] }), null, catalog)).toEqual({ kind: 'read' })
    expect(clientBadge(client(), keys('allowed'), catalog)).toEqual({ kind: 'writes', on: true })
    expect(clientBadge(client(), keys('blocked_by_consent'), catalog)).toEqual({ kind: 'writes', on: false })
    expect(clientBadge(client(), keys('allowed', []), catalog)).toEqual({ kind: 'read' })
    expect(clientBadge(client(), null, catalog)).toEqual({ kind: 'writes', on: null })
    expect(asksForWrites(['read', 'propose'], catalog)).toBe(false)
    expect(writeBadge(['runs.start'], 'blocked_by_server')).toEqual({ kind: 'writes', on: false })
  })

  it('splits tools by the write keys, lists what was not granted and what the creator lost', () => {
    const detail = {
      client: client({ capabilities: ['read', 'operate'] }),
      capabilities: [
        { name: 'read', tools: ['workflows.list', 'runs.status', 'dlq.list'], writeTools: [], missingPermissions: [] },
        { name: 'operate', tools: ['runs.start', 'runs.cancel'], writeTools: ['runs.cancel', 'runs.start'], missingPermissions: ['runs.cancel'] },
      ],
      recentCalls: null,
      openRequests: null,
    } as unknown as AgentClientDetail
    const touch = clientTouch(detail, ['read', 'propose', 'operate', 'report'], ['runs.start'])
    // runs.cancel is a write the creator lost: it is neither a live write nor a read.
    expect(touch.writeTools).toEqual(['runs.start'])
    expect(touch.readTools).toEqual(['dlq.list', 'runs.status', 'workflows.list'])
    expect(touch.notGranted).toEqual(['propose', 'report'])
    expect(touch.lost).toEqual([{ capability: 'operate', permissions: ['runs.cancel'] }])
    expect(clientTouch(detail, [], null).writeTools).toEqual(['runs.cancel', 'runs.start'])
    expect(toolAreas(touch.readTools)).toEqual(['workflows', 'runs', 'dlq'])
  })

  it('reads an audit row as a read, a write, a refusal or a Janusly AI request', () => {
    expect(activityEntry(row({ metadata: { allowed: true, write: false, transport: 'http', subject: { runId: 'r1', note: 1 } } })))
      .toMatchObject({ name: 'runs.status', outcome: 'read', transport: 'http', subject: { runId: 'r1' } })
    expect(activityEntry(row({ metadata: { allowed: true, write: true } })).outcome).toBe('write')
    expect(activityEntry(row({ metadata: { allowed: false, phase: 'rate_limit' } }))).toMatchObject({ outcome: 'refused', rateLimited: true })
    expect(activityEntry(row({ metadata: { allowed: false, refusedBy: { result: 'blocked_by_server', key: 'JANUSLY_MCP_WRITES_ENABLED' } } })).refusedBy)
      .toEqual({ result: 'blocked_by_server', key: 'JANUSLY_MCP_WRITES_ENABLED' })
    expect(activityEntry(row({ metadata: { allowed: false, refusedBy: { result: 'odd', key: 'x' } } })).refusedBy).toBeNull()
    expect(activityEntry(row({ metadata: null })).outcome).toBe('refused')
    expect(activityEntry(row({ action: 'ai.workflow.generated', targetType: 'workflow', targetId: 'wf-1' })))
      .toMatchObject({ outcome: 'request', name: 'ai.workflow.generated', subject: { workflowId: 'wf-1' } })
    expect(activityEntry(row({ action: 'ai.workflow.proposal_guarded', targetType: null, targetId: null })).outcome).toBe('refused')
  })

  it('counts agent steps and compares selections', () => {
    expect(stepsSummary({ agent: { steps: [
      { workflowId: 'a', result: 'allowed' }, { workflowId: 'a', result: 'blocked_by_consent' }, { workflowId: 'b', result: 'blocked_by_server' },
    ] } } as unknown as WriteKeys)).toEqual({ steps: 3, workflows: 2, blocked: 2 })
    expect(sameSelection({ kind: 'client', id: 'a' }, { kind: 'client', id: 'a' })).toBe(true)
    expect(sameSelection({ kind: 'client', id: 'a' }, { kind: 'client', id: 'b' })).toBe(false)
    expect(sameSelection({ kind: 'ai' }, { kind: 'ai' })).toBe(true)
    expect(sameSelection(null, { kind: 'ai' })).toBe(false)
  })

  it('groups write tools under one verb each and keeps an unknown tool by its id', () => {
    expect(writeGroups([
      'workflows.resume', 'runs.cancel', 'stripe.refund', 'recovery.cases.apply', 'workflows.pause',
      'recovery.cases.validate', 'recovery.cases.diagnose', 'runs.start', 'workflows.save',
    ])).toEqual([
      { verb: 'saveWorkflows', tools: ['workflows.save'] },
      { verb: 'startRuns', tools: ['runs.start'] },
      { verb: 'cancelRuns', tools: ['runs.cancel'] },
      { verb: 'applyRecovery', tools: ['recovery.cases.diagnose', 'recovery.cases.validate', 'recovery.cases.apply'] },
      { verb: 'pauseWorkflows', tools: ['workflows.pause', 'workflows.resume'] },
      { verb: null, tools: ['stripe.refund'] },
    ])
    expect(writeGroups([])).toEqual([])
    // A verb never claims a group the actor holds only part of.
    expect(writeGroups(['recovery.cases.diagnose', 'workflows.pause'])).toEqual([
      { verb: null, tools: ['recovery.cases.diagnose'] },
      { verb: null, tools: ['workflows.pause'] },
    ])
  })
})
