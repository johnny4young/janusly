import { act, render, screen } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { useNow } from './useNow'

function Clock({ id, enabled }: { id: string; enabled?: boolean }) {
  return <span data-testid={id}>{useNow(enabled)}</span>
}

describe('useNow', () => {
  beforeEach(() => { vi.useFakeTimers(); vi.setSystemTime(Date.parse('2026-11-29T12:00:00.000Z')) })
  afterEach(() => { vi.useRealTimers() })

  it('shares one timer between subscribers and stops it when the last one leaves', () => {
    const setInterval = vi.spyOn(window, 'setInterval')
    const clearInterval = vi.spyOn(window, 'clearInterval')
    const { unmount } = render(<><Clock id="a" /><Clock id="b" /><Clock id="off" enabled={false} /></>)
    expect(setInterval).toHaveBeenCalledOnce()

    act(() => { vi.advanceTimersByTime(15_000) })
    expect(screen.getByTestId('a').textContent).toBe(String(Date.parse('2026-11-29T12:00:15.000Z')))
    expect(screen.getByTestId('b').textContent).toBe(screen.getByTestId('a').textContent)

    unmount()
    expect(clearInterval).toHaveBeenCalledOnce()
  })
})
