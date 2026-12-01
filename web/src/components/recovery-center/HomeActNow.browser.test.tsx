import { fireEvent, render, screen } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

import { HomeActNow } from './HomeActNow'
import type { RecommendedAction } from './recovery-center-model'

const actions: RecommendedAction[] = [
  {
    id: 'triage_failures',
    kind: 'failure_cluster',
    priority: 1,
    title: 'Recover 2 related failures',
    body: 'A recurring failure signature has enough evidence for grouped triage.',
    ctaLabel: 'Open recovery queue',
    severity: 'warning',
    target: { kind: 'failure_cluster', id: 'c-1', runId: 'run-failed', destination: 'recover' },
    allowedActions: ['dlq.inspect'],
  },
  {
    id: 'review_semantic_cases',
    kind: 'semantic_case',
    priority: 2,
    title: 'Review one outcome incident',
    body: 'A declared business outcome did not hold.',
    ctaLabel: 'Review case',
    severity: 'danger',
    target: { kind: 'recovery_case', id: 'case-1', destination: 'recoveryCase' },
    allowedActions: ['recovery.cases.inspect'],
  },
]

describe('<HomeActNow /> (browser smoke)', () => {
  it('lists ranked work without clipping and keeps each handoff tappable at phone width', () => {
    const onSelectAction = vi.fn()
    const onInvestigate = vi.fn()
    render(
      <div style={{ width: 343 }}>
        <HomeActNow actions={actions} status="available" warnings={[]} onSelectAction={onSelectAction} onInvestigate={onInvestigate} />
      </div>,
    )
    const card = screen.getByTestId('home-priority-inbox')
    expect(card.scrollWidth).toBeLessThanOrEqual(card.clientWidth + 1)
    const cta = screen.getByTestId('recovery-center-action-cta-triage_failures')
    expect(cta.getBoundingClientRect().height).toBeGreaterThanOrEqual(32)
    fireEvent.click(cta)
    fireEvent.click(screen.getByTestId('recovery-center-action-investigate-triage_failures'))
    expect(onSelectAction).toHaveBeenCalledWith(actions[0])
    expect(onInvestigate).toHaveBeenCalledWith(actions[0])
    // A case has its own review flow, so it offers no investigation.
    expect(screen.queryByTestId('recovery-center-action-investigate-review_semantic_cases')).toBeNull()
  })

  it('shows nothing while loading or when nothing is ranked, and says so when the brief is down', () => {
    const { rerender, container } = render(<HomeActNow actions={[]} status="loading" warnings={[]} onSelectAction={() => {}} />)
    expect(container).toBeEmptyDOMElement()
    rerender(<HomeActNow actions={[]} status="available" warnings={[]} onSelectAction={() => {}} />)
    expect(container).toBeEmptyDOMElement()
    rerender(<HomeActNow actions={[]} status="unavailable" warnings={[]} onSelectAction={() => {}} />)
    expect(screen.getByTestId('home-priority-inbox')).toHaveTextContent('Priority brief is temporarily unavailable')
    rerender(<HomeActNow actions={[]} status="available" warnings={['dlq']} onSelectAction={() => {}} />)
    expect(screen.getByRole('status')).toHaveTextContent('Some operational sources were unavailable')
  })
})
