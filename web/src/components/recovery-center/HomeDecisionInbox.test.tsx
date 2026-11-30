import { fireEvent, render, screen, within } from '@testing-library/react'
import { useState } from 'react'
import { describe, expect, it, vi } from 'vitest'
import { initI18n } from '../../i18n'
import type { NeedsYouRead } from '../../hooks/useNeedsYou'
import type { NeedsYouItem } from '../../lib/api-types.generated'
import { inbox } from '../../test/needs-you-fixture'
import { decisionKey } from './decision-inbox-model'
import { HomeDecisionInbox } from './HomeDecisionInbox'

function Harness({ read = { status: 'ready', inbox: inbox() }, onOpenActivity = vi.fn(), initial = 'tool_approval:ta-soon' }: { read?: NeedsYouRead; onOpenActivity?: () => void; initial?: string | null }) {
  const [selected, setSelected] = useState<string | null>(initial)
  return (
    <HomeDecisionInbox
      read={read}
      userId="viewer"
      selectedKey={selected}
      onSelect={(item: NeedsYouItem) => setSelected(decisionKey(item))}
      setup={<div data-testid="setup-step">Install a pack</div>}
      onOpenActivity={onOpenActivity}
    />
  )
}

const rowTitles = () => screen.getAllByTestId(/^home-inbox-row-/).map((row) => row.querySelector('strong')?.textContent)

describe('<HomeDecisionInbox />', () => {
  it('splits decisions into closing soon and no deadline, with the requester, the ask and the kind', () => {
    render(<Harness />)
    expect(within(screen.getByTestId('home-inbox-section-closing')).getAllByRole('button').map((b) => b.querySelector('strong')?.textContent))
      .toEqual(['Refund $49.00', 'POST crm.acme.io/contacts', 'Churn digest'])
    const refund = screen.getByTestId('home-inbox-row-tool_approval:ta-soon')
    expect(refund).toHaveTextContent('triage-agent asks to run a write · Customer refunds')
    expect(refund).toHaveTextContent('min left')
    expect(refund).toHaveTextContent('approval')
    expect(screen.getByTestId('home-inbox-row-handoff:ho-1')).toHaveTextContent('Janusly AI needs an answer to finish a draft · PagerDuty snooze')
    const form = screen.getByTestId('home-inbox-row-human_form:run-5:sign')
    expect(form).toHaveTextContent('A form assigned to you · Quote approval')
    expect(form).toHaveTextContent('waiting 4 h')
    expect(form).not.toHaveTextContent('jon@acme.test')
    // Churn digest is its own workflow, so it is not repeated after the ask.
    expect(screen.getByTestId('home-inbox-row-publish_request:pr-1')).toHaveTextContent('ops-claude saved it · not live until reviewed')
  })

  it('filters by kind with counts and disables an empty filter', () => {
    render(<Harness read={{ status: 'ready', inbox: inbox(inbox().items.filter((item) => item.kind !== 'human_form')) }} />)
    expect(screen.getByTestId('home-inbox-filter-all')).toHaveTextContent('All 5')
    expect(screen.getByTestId('home-inbox-filter-all')).toHaveAttribute('aria-pressed', 'true')
    expect(screen.getByTestId('home-inbox-filter-forms')).toBeDisabled()
    fireEvent.click(screen.getByTestId('home-inbox-filter-approvals'))
    expect(screen.getByTestId('home-inbox-filter-approvals')).toHaveAttribute('aria-pressed', 'true')
    expect(rowTitles()).toEqual(['Refund $49.00', 'POST crm.acme.io/contacts', 'Recovery patch for Invoice sync'])
  })

  it('selects with a full outline and moves with J and K inside the list', () => {
    render(<Harness />)
    const refund = screen.getByTestId('home-inbox-row-tool_approval:ta-soon')
    expect(refund).toHaveAttribute('aria-current', 'true')
    expect(refund).toHaveAttribute('data-selected', 'true')
    refund.focus()
    fireEvent.keyDown(refund, { key: 'j' })
    const next = screen.getByTestId('home-inbox-row-tool_approval:ta-late')
    expect(next).toHaveAttribute('aria-current', 'true')
    expect(next).toHaveFocus()
    fireEvent.keyDown(next, { key: 'K' })
    expect(refund).toHaveAttribute('aria-current', 'true')
    fireEvent.keyDown(refund, { key: 'j', metaKey: true })
    expect(refund).toHaveAttribute('aria-current', 'true')
    fireEvent.click(screen.getByTestId('home-inbox-row-handoff:ho-1'))
    expect(screen.getByTestId('home-inbox-row-handoff:ho-1')).toHaveAttribute('aria-current', 'true')
    expect(refund).not.toHaveAttribute('aria-current')
  })

  it('falls back to the first row the filter shows when the pick is gone', () => {
    render(<Harness initial="tool_approval:decided" />)
    expect(screen.getByTestId('home-inbox-row-tool_approval:ta-soon')).toHaveAttribute('aria-current', 'true')
  })

  it('totals the day in the footer and keeps the setup step inside the inbox', () => {
    render(<Harness />)
    expect(screen.getByTestId('home-inbox-decided')).toHaveTextContent('Decided today: 14 · 9 by you · 5 by others')
    expect(screen.getByTestId('home-decision-inbox')).toContainElement(screen.getByTestId('setup-step'))
  })

  it('celebrates nothing pending with a primary way on, and states loading and failure', () => {
    const onOpenActivity = vi.fn()
    const { rerender } = render(<Harness read={{ status: 'ready', inbox: inbox([], 0, 0) }} onOpenActivity={onOpenActivity} />)
    expect(screen.getByTestId('home-priority-clear')).toHaveTextContent('No decision is waiting on you right now.')
    expect(screen.queryByRole('group')).toBeNull()
    fireEvent.click(screen.getByRole('button', { name: 'Activity' }))
    expect(onOpenActivity).toHaveBeenCalledOnce()
    rerender(<Harness read={{ status: 'loading', inbox: null }} />)
    expect(screen.getByRole('status')).toHaveTextContent('Loading your decisions')
    expect(screen.queryByTestId('home-inbox-decided')).toBeNull()
    rerender(<Harness read={{ status: 'error', inbox: null }} />)
    expect(screen.getByRole('status')).toHaveTextContent('Your decisions could not load')
  })

  it('reads in Spanish', () => {
    initI18n('es')
    render(<Harness />)
    expect(screen.getByTestId('home-inbox-filter-drafts')).toHaveTextContent('Borradores de agentes 1')
    expect(screen.getByTestId('home-inbox-section-closing')).toHaveTextContent('Vencen pronto')
    expect(screen.getByTestId('home-inbox-decided')).toHaveTextContent('Decididas hoy: 14 · 9 por ti · 5 por otros')
    initI18n('en')
  })
})
