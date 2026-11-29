import { render, screen } from '@testing-library/react'
import { describe, expect, it } from 'vitest'

import { changeAppLanguage } from '../../i18n'
import { DeadlineRing, deadlineState } from './DeadlineRing'

const NOW = Date.parse('2026-11-29T12:00:00.000Z')
const at = (minutes: number) => new Date(NOW + minutes * 60_000).toISOString()

describe('deadlineState', () => {
  it('empties over the approval window and turns red in the last five minutes', () => {
    expect(deadlineState(NOW + 30 * 60_000, NOW)).toEqual({ tone: 'fresh', value: 30, unit: 'min', fraction: 1 })
    expect(deadlineState(NOW + 18 * 60_000, NOW)).toEqual({ tone: 'waiting', value: 18, unit: 'min', fraction: 0.6 })
    expect(deadlineState(NOW + 5 * 60_000, NOW).tone).toBe('closing')
    expect(deadlineState(NOW + 30_000, NOW)).toMatchObject({ tone: 'closing', value: 1 })
    expect(deadlineState(NOW - 1, NOW)).toEqual({ tone: 'expired', value: 0, unit: 'min', fraction: 0 })
  })

  it('counts hours and keeps the ring full past the default window', () => {
    expect(deadlineState(NOW + 23.5 * 3_600_000, NOW)).toEqual({ tone: 'fresh', value: 23, unit: 'h', fraction: 1 })
    expect(deadlineState(NOW + 61 * 60_000, NOW)).toMatchObject({ value: 1, unit: 'h' })
  })

  it('scales to the request window, turning red in its last sixth when that is under five minutes', () => {
    const day = 24 * 3_600_000
    expect(deadlineState(NOW + 12 * 3_600_000, NOW, day)).toMatchObject({ tone: 'waiting', value: 12, unit: 'h', fraction: 0.5 })
    expect(deadlineState(NOW + 30_000, NOW, 2 * 60_000)).toMatchObject({ tone: 'waiting', fraction: 0.25 })
    expect(deadlineState(NOW + 20_000, NOW, 2 * 60_000).tone).toBe('closing')
  })
})

describe('<DeadlineRing />', () => {
  it('announces the minutes left and draws the remaining arc', () => {
    render(<DeadlineRing deadlineAt={at(18)} now={NOW} testId="ring" />)
    expect(screen.getByRole('img', { name: '18 minutes left' })).toBeInTheDocument()
    expect(screen.getByTestId('ring')).toHaveAttribute('data-tone', 'waiting')
    expect(screen.getByTestId('ring').querySelector('.ui-deadline__arc')).toHaveAttribute('stroke-dasharray', '60 100')
  })

  it('empties over the window between the request and its deadline', () => {
    render(<DeadlineRing deadlineAt={at(60)} startedAt={at(-60)} now={NOW} testId="ring" />)
    expect(screen.getByTestId('ring').querySelector('.ui-deadline__arc')).toHaveAttribute('stroke-dasharray', '50 100')
    expect(screen.getByRole('img', { name: '1 hour left' })).toBeInTheDocument()
  })

  it('says what expiry means once the deadline passes', () => {
    render(<DeadlineRing deadlineAt={at(-1)} now={NOW} expiredLabel="Expired · denied" testId="ring" />)
    expect(screen.getByTestId('ring')).toHaveAttribute('data-tone', 'expired')
    expect(screen.getByRole('img', { name: 'Expired · denied' })).toBeInTheDocument()
    expect(screen.getByTestId('ring')).toHaveTextContent('Expired · denied')
  })

  it('always says it expired, once for screen readers', () => {
    render(<DeadlineRing deadlineAt={at(-1)} now={NOW} testId="ring" />)
    expect(screen.getByRole('img', { name: 'Expired' })).toBeInTheDocument()
    expect(screen.getByTestId('ring').querySelector('.ui-deadline__caption')).toHaveAttribute('aria-hidden', 'true')
    expect(screen.getByTestId('ring')).toHaveTextContent('Expired')
  })

  it('speaks Spanish and singular forms', async () => {
    await changeAppLanguage('es')
    render(<DeadlineRing deadlineAt={at(1)} now={NOW} />)
    expect(screen.getByRole('img', { name: 'Queda 1 minuto' })).toBeInTheDocument()
  })

  it('renders nothing for an unreadable deadline', () => {
    const { container } = render(<DeadlineRing deadlineAt="soon" now={NOW} />)
    expect(container).toBeEmptyDOMElement()
  })
})
