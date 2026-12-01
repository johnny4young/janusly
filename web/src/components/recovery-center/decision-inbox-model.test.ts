import { describe, expect, it } from 'vitest'
import { inboxItems } from '../../test/needs-you-fixture'
import { decisionKey, expiringApprovals, filterCounts, filterOf, sectionInbox, step } from './decision-inbox-model'

describe('decision inbox model', () => {
  it('counts each filter, with recovery patches among approvals', () => {
    expect(filterCounts(inboxItems())).toEqual({ all: 6, approvals: 3, drafts: 1, handoffs: 1, forms: 1 })
    expect(inboxItems().map(filterOf)).toEqual(['approvals', 'approvals', 'handoffs', 'approvals', 'drafts', 'forms'])
  })

  it('puts real deadlines first, soonest on top, then the rest oldest first', () => {
    const { closing, open } = sectionInbox(inboxItems(), 'all')
    expect(closing.map((item) => item.title)).toEqual(['Refund $49.00', 'POST crm.acme.io/contacts', 'Churn digest'])
    expect(open.map((item) => item.title)).toEqual([
      'Approve a 25% discount for Northwind', 'Recovery patch for Invoice sync', 'Which timezone should the on-call window use?',
    ])
    expect(sectionInbox(inboxItems(), 'forms')).toEqual({ closing: [], open: [expect.objectContaining({ kind: 'human_form' })] })
  })

  it('counts only approvals that lapse within thirty minutes', () => {
    const now = Date.now()
    expect(expiringApprovals(inboxItems(), now)).toBe(2)
    expect(expiringApprovals(inboxItems(), now + 20 * 60_000)).toBe(1)
    expect(expiringApprovals(inboxItems(), now + 60 * 60_000)).toBe(0)
  })

  it('keys run steps by run and node, and every other decision by its id', () => {
    const [late, , handoff, , , form] = inboxItems()
    expect(decisionKey(late!)).toBe('tool_approval:ta-late')
    expect(decisionKey(handoff!)).toBe('handoff:ho-1')
    expect(decisionKey(form!)).toBe('human_form:run-5:sign')
  })

  it('moves through rows without wrapping and enters from either end', () => {
    const keys = ['a', 'b', 'c']
    expect(step(keys, 'a', 1)).toBe('b')
    expect(step(keys, 'c', 1)).toBe('c')
    expect(step(keys, 'a', -1)).toBe('a')
    expect(step(keys, null, 1)).toBe('a')
    expect(step(keys, 'gone', -1)).toBe('c')
    expect(step([], null, 1)).toBeNull()
  })
})
