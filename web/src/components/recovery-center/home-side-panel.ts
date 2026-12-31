import { useEffect, type RefObject } from 'react'

const PANEL = '.we-home-operator-panel'

/**
 * Closes a non-modal Home side panel on Escape from anywhere on Home. A menu or modal on top goes
 * first; with two panels open, one closes per key press: the focused one, else the one on top.
 */
export function useSidePanelEscape(panelRef: RefObject<HTMLElement | null>, onClose: () => void) {
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== 'Escape' || event.isComposing || event.defaultPrevented) return
      if (document.querySelector('[aria-modal="true"]')) return
      const target = document.activeElement?.closest(PANEL) ?? [...document.querySelectorAll(PANEL)].at(-1)
      if (target !== panelRef.current) return
      event.preventDefault()
      onClose()
    }
    window.addEventListener('keydown', onKeyDown)
    return () => { window.removeEventListener('keydown', onKeyDown) }
  }, [panelRef, onClose])
}

/** Returns focus to a closing panel's opener, unless someone is typing elsewhere on Home. */
export function returnFocusFromPanel(opener: HTMLElement | null) {
  const focused = document.activeElement
  if (!focused || focused === document.body || focused.closest(PANEL)) opener?.focus()
}
