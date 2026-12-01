import { fireEvent, render, screen } from '@testing-library/react'
import { useRef } from 'react'
import { describe, expect, it, vi } from 'vitest'

import { useDismiss } from './useDismiss'

function Popover({ open, onDismiss }: { open: boolean; onDismiss: (reason: string) => void }) {
  const inside = useRef<HTMLDivElement>(null)
  const trigger = useRef<HTMLButtonElement>(null)
  useDismiss(open, [inside, trigger], onDismiss)
  return (
    <>
      <button ref={trigger} type="button">trigger</button>
      <div ref={inside}><button type="button">inside</button></div>
      <button type="button">outside</button>
    </>
  )
}

describe('useDismiss', () => {
  it('dismisses on a press outside every ref and on Escape', () => {
    const onDismiss = vi.fn()
    render(<Popover open onDismiss={onDismiss} />)
    fireEvent.pointerDown(screen.getByRole('button', { name: 'inside' }))
    fireEvent.pointerDown(screen.getByRole('button', { name: 'trigger' }))
    expect(onDismiss).not.toHaveBeenCalled()
    fireEvent.pointerDown(screen.getByRole('button', { name: 'outside' }))
    expect(onDismiss).toHaveBeenLastCalledWith('outside')
    fireEvent.keyDown(document, { key: 'Escape' })
    expect(onDismiss).toHaveBeenLastCalledWith('escape')
  })

  it('stays quiet while closed and leaves an Escape that something inside already handled', () => {
    const onDismiss = vi.fn()
    const { rerender } = render(<Popover open={false} onDismiss={onDismiss} />)
    fireEvent.pointerDown(screen.getByRole('button', { name: 'outside' }))
    fireEvent.keyDown(document, { key: 'Escape' })
    expect(onDismiss).not.toHaveBeenCalled()

    rerender(<Popover open onDismiss={onDismiss} />)
    const inside = screen.getByRole('button', { name: 'inside' })
    inside.addEventListener('keydown', (event) => event.preventDefault())
    fireEvent.keyDown(inside, { key: 'Escape' })
    expect(onDismiss).not.toHaveBeenCalled()
  })
})
