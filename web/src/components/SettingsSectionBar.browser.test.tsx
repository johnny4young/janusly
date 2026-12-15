import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import { beforeEach, describe, expect, it } from 'vitest'

import { initI18n } from '../i18n'
import { ADMIN_ACCESS } from '../test/admin-access'
import { SettingsSectionBar } from './SettingsSectionBar'


beforeEach(() => {
  initI18n('en')
  window.history.replaceState(null, '', '/')
})

describe('<SettingsSectionBar /> browser layout', () => {
  it('scrolls a narrow bar to the open section and fades its end only while more follows', async () => {
    render(<div style={{ width: 320 }}><SettingsSectionBar active="usage" access={ADMIN_ACCESS} /></div>)
    const bar = screen.getByTestId('settings-section-bar')
    const current = screen.getByTestId('settings-section-usage')

    expect(bar.scrollWidth).toBeGreaterThan(bar.clientWidth)
    expect(current.offsetLeft + current.offsetWidth).toBeLessThanOrEqual(bar.scrollLeft + bar.clientWidth)
    expect(current.offsetLeft).toBeGreaterThanOrEqual(bar.scrollLeft)
    expect(bar.scrollLeft).toBeGreaterThan(0)

    bar.scrollLeft = 0
    fireEvent.scroll(bar)
    await waitFor(() => expect(bar).toHaveAttribute('data-overflow'))

    bar.scrollLeft = bar.scrollWidth
    fireEvent.scroll(bar)
    await waitFor(() => expect(bar).not.toHaveAttribute('data-overflow'))
  })

  it('keeps a wide bar whole, on one line, with no fade', () => {
    render(<div style={{ width: 1200 }}><SettingsSectionBar active="agents" access={ADMIN_ACCESS} /></div>)
    const bar = screen.getByTestId('settings-section-bar')

    expect(bar.scrollWidth).toBeLessThanOrEqual(bar.clientWidth)
    expect(bar).not.toHaveAttribute('data-overflow')
    const tops = new Set([...bar.querySelectorAll('button')].map((tab) => tab.getBoundingClientRect().top))
    expect(tops.size).toBe(1)
    expect(screen.getByTestId('settings-section-agents')).toHaveAttribute('aria-current', 'page')
  })
})
