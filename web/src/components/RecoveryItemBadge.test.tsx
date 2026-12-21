import { fireEvent, render, screen } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

import { RecoveryItemBadge, type RecoveryItemBadgeData } from './RecoveryItemBadge'

function makeItem(overrides: Partial<RecoveryItemBadgeData> = {}): RecoveryItemBadgeData {
  return {
    id: 'ri_1',
    owner: 'alice',
    severity: 'p2',
    status: 'acknowledged',
    slaTargetAtIso: new Date(Date.now() + 60 * 60 * 1_000).toISOString(),
    occurrenceCount: 1,
    ...overrides,
  }
}

describe('<RecoveryItemBadge />', () => {
  it('renders nothing when item is null (legacy DLQ row)', () => {
    const { container } = render(<RecoveryItemBadge item={null} />)
    expect(container.firstChild).toBeNull()
  })

  it('renders severity + status + owner', () => {
    render(<RecoveryItemBadge item={makeItem()} />)
    expect(screen.getByTestId('recovery-item-severity').textContent).toMatch(/P2/)
    expect(screen.getByTestId('recovery-item-status').textContent).toMatch(/Acknowledged/)
    expect(screen.getByTitle('alice')).toBeInTheDocument()
  })

  it('opens without bubbling into its containing queue row', () => {
    const onOpen = vi.fn()
    const onRowClick = vi.fn()
    render(
      <div onClick={onRowClick}>
        <RecoveryItemBadge item={makeItem()} onOpen={onOpen} />
      </div>,
    )

    fireEvent.click(screen.getByTestId('recovery-item-badge'))

    expect(onOpen).toHaveBeenCalledOnce()
    expect(onRowClick).not.toHaveBeenCalled()
  })

  it('SLA tone is red when target is in the past', () => {
    const past = new Date(Date.now() - 30 * 60 * 1_000).toISOString()
    render(<RecoveryItemBadge item={makeItem({ slaTargetAtIso: past })} />)
    expect(screen.getByTestId('recovery-item-sla').getAttribute('data-tone')).toBe('red')
  })

  it('SLA tone is green when more than 4h remain', () => {
    const far = new Date(Date.now() + 6 * 60 * 60 * 1_000).toISOString()
    render(<RecoveryItemBadge item={makeItem({ slaTargetAtIso: far })} />)
    expect(screen.getByTestId('recovery-item-sla').getAttribute('data-tone')).toBe('green')
  })

  it('does not render the SLA timer for resolved items', () => {
    render(<RecoveryItemBadge item={makeItem({ status: 'resolved' })} />)
    expect(screen.queryByTestId('recovery-item-sla')).toBeNull()
  })

  it('shows the occurrence count pill only during a failure storm (count > 1)', () => {
    const { rerender } = render(<RecoveryItemBadge item={makeItem({ occurrenceCount: 1 })} />)
    expect(screen.queryByTestId('recovery-item-occurrences')).toBeNull()
    rerender(<RecoveryItemBadge item={makeItem({ occurrenceCount: 12 })} />)
    expect(screen.getByTestId('recovery-item-occurrences').textContent).toMatch(/12/)
  })

  it('names the item from what it shows and announces overdue SLA urgency', () => {
    const past = new Date(Date.now() - 30 * 60 * 1_000).toISOString()
    render(<RecoveryItemBadge item={makeItem({ slaTargetAtIso: past })} />)
    const badge = screen.getByTestId('recovery-item-badge')
    expect(badge).not.toHaveAttribute('aria-label')
    expect(badge).toHaveAccessibleName(/^Recovery item P2 — high Acknowledged alice SLA .*overdue$/) // the urgency the red band conveys
    expect(badge).not.toHaveAccessibleName(/\bp2\b/) // raw enum code never reaches AT
  })

  it('folds the SLA time-remaining into the name for an active item', () => {
    const future = new Date(Date.now() + 6 * 60 * 60 * 1_000).toISOString()
    render(<RecoveryItemBadge item={makeItem({ slaTargetAtIso: future })} />)
    const badge = screen.getByTestId('recovery-item-badge')
    expect(badge).toHaveAccessibleName(/SLA .*\d/)
    expect(badge).not.toHaveAccessibleName(/overdue/)
  })

  it('omits the SLA clause for a resolved item', () => {
    render(<RecoveryItemBadge item={makeItem({ status: 'resolved' })} />)
    const badge = screen.getByTestId('recovery-item-badge')
    expect(badge).not.toHaveAccessibleName(/SLA/)
    expect(badge).toHaveAccessibleName(/Resolved/)
  })
})
