import { describe, expect, it } from 'vitest'
import { readStepAnatomy, type StepCatalog } from './step-anatomy'

const catalog: StepCatalog = {
  writeSide: new Map([['slack.post', true], ['json.pick', false]]),
  approvalRequired: new Set(['slack.post', 'http.request']),
}
const unknown: StepCatalog = { writeSide: null, approvalRequired: new Set() }

describe('readStepAnatomy', () => {
  it.each([
    ['schedule', { cronExpression: '0 3 * * *' }, 'trigger', '0 3 * * *'],
    ['webhook_received', { endpointKey: 'charge-disputed' }, 'trigger', 'charge-disputed'],
    ['tool', { tool: 'json.pick' }, 'reads', 'json.pick'],
    ['tool', { tool: 'slack.post' }, 'writes', 'slack.post'],
    ['http', { url: 'https://api.example.com/x' }, 'reads', 'https://api.example.com/x'],
    ['http', { method: 'post', url: 'https://hooks.example.com' }, 'writes', 'POST https://hooks.example.com'],
    ['mcp_tool', { connectionAlias: 'crm', toolName: 'update' }, 'writes', 'crm · update'],
    ['agent', { maxSteps: 4 }, 'agent', 'maxSteps 4'],
    ['agent', { tool: 'json.pick', allowWriteTools: true }, 'agentWrites', 'json.pick · maxSteps 3'],
    ['multi_agent', { agents: [{}, {}] }, 'agent', '2 agents · maxSteps 2'],
    ['condition', { expression: 'input.amount < 5000' }, 'branch', 'input.amount < 5000'],
    ['approval', { assignee: 'finance-oncall', decisionTimeoutMs: 3_600_000 }, 'person', 'assignee: finance-oncall'],
    ['human_form', {}, 'person', null],
    ['transform', { mapping: { total: '', id: '' } }, 'other', '{ total, id }'],
    ['noop', {}, 'other', null],
  ])('%s %j reads as %s with call %s', (type, config, kind, call) => {
    const anatomy = readStepAnatomy(type, config, catalog)
    expect(anatomy.kind).toBe(kind)
    expect(anatomy.call).toBe(call)
  })

  it('keeps a tool neutral until the catalog says whether it writes', () => {
    expect(readStepAnatomy('tool', { tool: 'slack.post' }, unknown).kind).toBe('tool')
  })

  it('carries the approval window and the policy chip', () => {
    expect(readStepAnatomy('approval', { decisionTimeoutMs: 3_600_000 }, catalog).windowMs).toBe(3_600_000)
    expect(readStepAnatomy('tool', { tool: 'slack.post' }, catalog).needsApproval).toBe(true)
    expect(readStepAnatomy('http', { method: 'POST', url: 'https://x.test' }, catalog).needsApproval).toBe(true)
    expect(readStepAnatomy('tool', { tool: 'json.pick' }, catalog).needsApproval).toBe(false)
    expect(readStepAnatomy('agent', { tool: 'slack.post' }, catalog).needsApproval).toBe(true)
  })

  it('names a step reached only on error for that role, keeping its call', () => {
    const anatomy = readStepAnatomy('tool', { tool: 'slack.post' }, catalog, true)
    expect(anatomy).toMatchObject({ kind: 'onError', call: 'slack.post', needsApproval: true })
  })
})
