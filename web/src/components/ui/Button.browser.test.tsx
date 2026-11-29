import { userEvent } from 'vitest/browser'
import { render, screen } from '@testing-library/react'
import { describe, expect, it } from 'vitest'
import { Plus } from 'lucide-react'
import type { ReactElement } from 'react'
import { Button } from './Button'
import { contrastRatio } from '../../test/contrast'

describe('<Button /> contrast (browser)', () => {
  it('keeps primary hover copy WCAG AA in the dark theme', async () => {
    render(
      <div data-theme="dark">
        <Button variant="primary">Add connection</Button>
      </div>,
    )
    const button = screen.getByRole('button', { name: 'Add connection' })

    await userEvent.hover(button)
    const styles = getComputedStyle(button)
    expect(contrastRatio(styles.color, styles.backgroundColor)).toBeGreaterThanOrEqual(4.5)
  })
})

describe('<Button /> layout (browser)', () => {
  it('spaces a child icon like a slot icon, on the label row', () => {
    const measure = (element: ReactElement) => {
      const { unmount } = render(element)
      const button = screen.getByRole('button', { name: 'New workflow' })
      const icon = button.querySelector('svg')!.getBoundingClientRect()
      const range = document.createRange()
      range.selectNodeContents(button.querySelector('.ui-button__label')!.lastChild!)
      const text = range.getBoundingClientRect()
      unmount()
      return {
        gap: text.left - icon.right,
        centerOffset: Math.abs((icon.top + icon.bottom) / 2 - (text.top + text.bottom) / 2),
      }
    }

    const child = measure(<Button><Plus size={14} aria-hidden="true" />New workflow</Button>)
    const slot = measure(<Button leadingIcon={<Plus size={14} />}>New workflow</Button>)

    expect(child.centerOffset).toBeLessThanOrEqual(2)
    expect(child.gap).toBeCloseTo(slot.gap, 0)
    expect(child.gap).toBeGreaterThan(0)
  })

  it('keeps the start of an unwrappable label visible in a narrow button', () => {
    render(<Button style={{ width: 80 }}>A label wider than its button</Button>)
    const button = screen.getByRole('button')
    const range = document.createRange()
    range.selectNodeContents(button.querySelector('.ui-button__label')!)

    expect(range.getBoundingClientRect().left).toBeGreaterThanOrEqual(button.getBoundingClientRect().left)
  })
})
