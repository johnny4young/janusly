import { fireEvent, render, screen } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

import { initI18n } from '../../i18n'
import { inboxItems } from '../../test/needs-you-fixture'
import { RecoveryCenterHero } from './RecoveryCenterHero'

const baseProps = {
  salutation: 'Good afternoon, Jane.',
  subline: 'One run needs recovery.',
  healthScore: 87,
  openFailures: 0,
  metricsStatus: 'available' as const,
  streak: { current: 0, longest: 0 },
}

describe('<RecoveryCenterHero /> (browser smoke)', () => {
  it('renders the pending memory purge countdown and governance handoff', () => {
    const onOpenMemoryGovernance = vi.fn()
    render(<RecoveryCenterHero
      {...baseProps}
      memoryPurgeCountdown="Memory deletion in 6d 23h"
      onOpenMemoryGovernance={onOpenMemoryGovernance}
    />)
    expect(screen.getByTestId('memory-purge-countdown')).toHaveTextContent('Memory deletion scheduled')
    fireEvent.click(screen.getByRole('button', { name: 'Review memory governance' }))
    expect(onOpenMemoryGovernance).toHaveBeenCalledTimes(1)
  })

  it('leads with the decision count, the viewer name and the approvals about to lapse', () => {
    const { rerender } = render(<RecoveryCenterHero {...baseProps} displayName="Ana" decisions={inboxItems()} />)
    expect(screen.getByTestId('home-hero-count')).toHaveTextContent('6')
    expect(screen.getByRole('heading', { level: 1 })).toHaveTextContent('6 decisions are waiting for you, Ana.')
    expect(screen.getByTestId('home-hero-expiring')).toHaveTextContent('2 approvals expire in under 30 minutes.')
    rerender(<RecoveryCenterHero {...baseProps} decisions={[inboxItems()[2]!]} />)
    expect(screen.getByRole('heading', { level: 1 })).toHaveTextContent('1 decision is waiting for you.')
    expect(screen.queryByTestId('home-hero-expiring')).toBeNull()
  })

  it('keeps the greeting while the count is unknown', () => {
    render(<RecoveryCenterHero {...baseProps} decisions={null} />)
    expect(screen.queryByTestId('home-hero-count')).toBeNull()
    expect(screen.getByTestId('recovery-center-greeting')).toHaveTextContent('Good afternoon, Jane.')
  })

  it('shows the clean streak in real Chromium', () => {
    render(<RecoveryCenterHero {...baseProps} streak={{ current: 6, longest: 12 }} />)
    const streak = screen.getByTestId('recovery-center-clean-streak')
    expect(streak).toHaveTextContent('6-day clean streak')
    expect(streak.getBoundingClientRect().height).toBeGreaterThan(0)
  })

  it('renders the all-clear summary and animated burst as a focused hero state', () => {
    render(
      <main>
        <RecoveryCenterHero
          {...baseProps}
          streak={{ current: 9, longest: 14 }}
          allClear
          allClearDowntimeMs={3_660_000}
          celebrationTrigger={1}
        />
      </main>,
    )

    const hero = screen.getByTestId('recovery-center-hero')
    const burst = screen.getByTestId('celebration-burst')
    expect(hero).toHaveAttribute('data-all-clear', 'true')
    expect(screen.queryByRole('banner')).toBeNull()
    expect(screen.getByTestId('recovery-center-all-clear-summary')).toHaveTextContent(
      '1h 1m of downtime ended this window · 9-day clean streak',
    )
    expect(burst.children).toHaveLength(10)
    expect(hero.getBoundingClientRect().height).toBeGreaterThan(0)
  })

  it('suppresses stale all-clear presentation when a failure is open', () => {
    render(<RecoveryCenterHero
      {...baseProps}
      openFailures={1}
      allClear
      allClearDowntimeMs={3_660_000}
      celebrationTrigger={1}
    />)

    const hero = screen.getByTestId('recovery-center-hero')
    expect(hero).not.toHaveAttribute('data-all-clear')
    expect(screen.getByTestId('recovery-center-greeting')).toHaveTextContent(
      'Good afternoon, Jane.',
    )
    expect(screen.queryByTestId('celebration-burst')).toBeNull()
  })

  it('does not promote a sub-threshold streak inside the all-clear summary', () => {
    render(<RecoveryCenterHero
      {...baseProps}
      streak={{ current: 2, longest: 2 }}
      allClear
      allClearDowntimeMs={3_660_000}
    />)

    expect(screen.getByTestId('recovery-center-all-clear-summary')).toHaveTextContent(
      '1h 1m of downtime ended this window',
    )
    expect(screen.getByTestId('recovery-center-all-clear-summary')).not.toHaveTextContent('clean streak')
  })

  it('shows personal recovery momentum only in the calm hero state', () => {
    const personalWins = { recovered: 3, windowDays: 30 }
    const { rerender } = render(<RecoveryCenterHero {...baseProps} personalWins={personalWins} decisions={[]} />)

    const wins = screen.getByTestId('recovery-center-personal-wins')
    expect(wins).toHaveTextContent('You recovered 3 failures in the last 30 days')
    expect(wins.getBoundingClientRect().height).toBeGreaterThan(0)

    rerender(<RecoveryCenterHero {...baseProps} personalWins={personalWins} openFailures={1} decisions={[inboxItems()[2]!]} />)
    expect(screen.queryByTestId('recovery-center-personal-wins')).toBeNull()

    rerender(<RecoveryCenterHero {...baseProps} personalWins={personalWins} allClear />)
    expect(screen.queryByTestId('recovery-center-personal-wins')).toBeNull()
  })
})


describe('Home evidence truth in Chromium', () => {
  it.each(['en', 'es'] as const)('does not celebrate empty, stale or unavailable evidence in %s', locale => {
    initI18n(locale)
    const { rerender } = render(<RecoveryCenterHero {...baseProps} metricsStatus="empty" healthScore={null} allClear streak={{ current: 5, longest: 5 }} />)
    for (const status of ['empty', 'loading', 'unavailable', 'stale'] as const) {
      rerender(<RecoveryCenterHero {...baseProps} metricsStatus={status} allClear decisions={[]}
        streak={{ current: 5, longest: 5 }} personalWins={{ recovered: 4, windowDays: 30 }} />)
      expect(screen.queryByTestId('recovery-center-all-clear-summary')).toBeNull()
      expect(screen.queryByTestId('recovery-center-clean-streak')).toBeNull()
      expect(screen.queryByTestId('recovery-center-personal-wins')).toBeNull()
    }
    initI18n('en')
  })
})
