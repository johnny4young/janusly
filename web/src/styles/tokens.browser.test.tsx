import { render } from '@testing-library/react'
import { describe, expect, it } from 'vitest'

describe('numeral face', () => {
  it('gives every digit the same width so counting numbers do not shift', () => {
    const { container } = render(
      <div style={{ fontSize: '40px' }}>
        {['1111', '0000', '7474', '8888'].map((digits) => (
          <span key={digits} className="we-numeral" style={{ display: 'inline-block' }}>{digits}</span>
        ))}
      </div>,
    )
    const widths = [...container.querySelectorAll('span')].map((span) => span.getBoundingClientRect().width)
    expect(getComputedStyle(container.querySelector('span')!).fontFamily).toContain('Fraunces Numerals')
    for (const width of widths) expect(width).toBeCloseTo(widths[0]!, 1)
  })
})

describe('page surfaces inside the navy bar', () => {
  it('resolve the dark-theme aliases in dark mode', () => {
    document.documentElement.dataset.theme = 'dark'
    try {
      const { getByTestId } = render(
        <header className="top-bar"><div data-surface="page" data-testid="popover" /></header>,
      )
      const styles = getComputedStyle(getByTestId('popover'))
      expect(styles.getPropertyValue('--we-primary-ring')).toContain('28%')
      expect(styles.color).toBe('rgb(241, 243, 249)')
    } finally {
      delete document.documentElement.dataset.theme
    }
  })
})
