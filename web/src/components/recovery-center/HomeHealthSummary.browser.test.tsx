import { fireEvent, render, screen } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

import { initI18n } from '../../i18n'
import { HomeHealthSummary } from './HomeHealthSummary'

const baseProps = {
  healthScore: 87,
  metricsStatus: 'available' as const,
  openFailures: 0,
  pendingWork: 0,
}

describe('<HomeHealthSummary /> (browser)', () => {
  it('reads "Needs attention" while decisions or ranked work are open', () => {
    const { rerender } = render(<HomeHealthSummary {...baseProps} />)
    expect(screen.getByTestId('home-health-summary')).toHaveTextContent('On track')
    rerender(<HomeHealthSummary {...baseProps} pendingWork={2} />)
    expect(screen.getByTestId('home-health-summary')).toHaveTextContent('Needs attention')
    expect(screen.getByLabelText('Health score 87 of 100')).toBeVisible()
  })

  it.each(['en', 'es'] as const)('never reads on track without current evidence in %s', (locale) => {
    initI18n(locale)
    const { rerender } = render(<HomeHealthSummary {...baseProps} metricsStatus="empty" healthScore={null} />)
    expect(screen.getByTestId('home-health-summary')).toHaveTextContent(locale === 'en' ? 'No evidence yet' : 'Aún sin evidencia')
    for (const status of ['empty', 'loading', 'unavailable', 'stale'] as const) {
      rerender(<HomeHealthSummary {...baseProps} metricsStatus={status} />)
      expect(screen.queryByLabelText(/87/)).toBeNull()
      expect(screen.getByTestId('home-health-summary')).not.toHaveTextContent(locale === 'en' ? 'On track' : 'Todo encaminado')
    }
    initI18n('en')
  })

  it('distinguishes a first failed sample from missing evidence', () => {
    render(<HomeHealthSummary {...baseProps} healthScore={0} />)
    expect(screen.getByTestId('home-health-summary')).toHaveTextContent('Needs attention')
    expect(screen.getByLabelText('Health score 0 of 100')).toBeVisible()
  })

  it('offers a keyboard retry when the evidence is incomplete or stale', async () => {
    const { userEvent } = await import('vitest/browser')
    const retry = vi.fn()
    const { rerender } = render(<HomeHealthSummary {...baseProps} metricsStatus="unavailable" onRefreshStatus={retry} />)
    expect(screen.getByTestId('home-health-summary')).toHaveTextContent('Status is incomplete')
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }))
    rerender(<HomeHealthSummary {...baseProps} metricsStatus="stale" onRefreshStatus={retry} />)
    screen.getByRole('button', { name: 'Retry' }).focus()
    await userEvent.keyboard('{Enter}')
    expect(retry).toHaveBeenCalledTimes(2)
  })

  it('explains the score with contributors that open where to act, at the minimum pointer target', () => {
    const onOpenRuns = vi.fn()
    const onOpenRecoveryQueue = vi.fn()
    render(<HomeHealthSummary
      {...baseProps}
      healthScore={71}
      openFailures={2}
      longestOpenMs={6 * 60 * 1000}
      longestOpenSeverity="danger"
      successRateDisplay="71.4%"
      onOpenRuns={onOpenRuns}
      onOpenRecoveryQueue={onOpenRecoveryQueue}
    />)
    expect(screen.getByTestId('home-contributor-success')).toHaveTextContent('Success rate71.4%')
    expect(screen.getByTestId('home-contributor-failures')).toHaveTextContent('Open failures2')
    expect(screen.getByTestId('recovery-center-longest-downtime')).toHaveAttribute('data-severity', 'danger')
    fireEvent.click(screen.getByTestId('home-contributor-success'))
    fireEvent.click(screen.getByTestId('home-contributor-failures'))
    fireEvent.click(screen.getByTestId('recovery-center-longest-downtime'))
    expect(onOpenRuns).toHaveBeenCalledTimes(1)
    expect(onOpenRecoveryQueue).toHaveBeenCalledTimes(2)
    const targets = screen.getByRole('list', { name: 'Health contributors' }).querySelectorAll('button')
    expect(targets).toHaveLength(3)
    for (const target of targets) expect(target.getBoundingClientRect().height).toBeGreaterThanOrEqual(24)
  })

  it('keeps open failures and downtime without metrics evidence, but no success rate', () => {
    render(<HomeHealthSummary {...baseProps} healthScore={null} metricsStatus="unavailable" openFailures={1} longestOpenMs={60_000} successRateDisplay="71.4%" />)
    expect(screen.queryByTestId('home-contributor-success')).toBeNull()
    expect(screen.getByTestId('home-contributor-failures')).toHaveTextContent('1')
    expect(screen.getByTestId('recovery-center-longest-downtime')).toBeVisible()
  })
})
