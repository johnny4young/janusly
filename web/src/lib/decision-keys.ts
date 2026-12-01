import { useCallback, useEffect, useRef, type KeyboardEvent } from 'react'
import { isKeyboardShortcutTypingTarget } from '../keyboard-shortcut-target'

/** A decision shown less than this long ago ignores its keys, so a key meant for the last one never decides the next. */
const DECISION_KEY_SETTLE_MS = 1_000
const DEFAULT_KEYS = ['a', 'd', 'o']
const ENABLED_SHORTCUTS = '[aria-keyshortcuts]:not(:disabled)'

/**
 * The enabled button inside root that a plain key press names through
 * aria-keyshortcuts. Nothing is picked while focus is in a field or dialog,
 * or before the decision has been on screen for DECISION_KEY_SETTLE_MS.
 */
function decisionKeyButton(
  event: KeyboardEvent<HTMLElement>,
  root: HTMLElement | null,
  keys: readonly string[],
  shownAt: number,
): HTMLButtonElement | null {
  const key = event.key.toLowerCase()
  if (!keys.includes(key) || event.repeat || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return null
  if (isKeyboardShortcutTypingTarget(event.target) || (event.target as HTMLElement).closest?.('[role="dialog"]')) return null
  if (Date.now() - shownAt < DECISION_KEY_SETTLE_MS) return null
  return root?.querySelector<HTMLButtonElement>(`[aria-keyshortcuts="${key}"]:not(:disabled)`) ?? null
}

function enabledShortcuts(root: HTMLElement): Set<Element> {
  return new Set(root.querySelectorAll(ENABLED_SHORTCUTS))
}

/** Each key presses the matching button inside paneRef from anywhere under the element given onKeyDown. */
export function useDecisionKeys(selection: string | null, keys: readonly string[] = DEFAULT_KEYS) {
  const paneRef = useRef<HTMLDivElement>(null)
  const shownAt = useRef(0)
  useEffect(() => {
    shownAt.current = Date.now()
    // A button that appears or re-enables after a slow read starts the wait again.
    const pane = paneRef.current
    if (!pane || typeof MutationObserver === 'undefined') return
    let seen = enabledShortcuts(pane)
    const observer = new MutationObserver(() => {
      const next = enabledShortcuts(pane)
      if ([...next].some((button) => !seen.has(button))) shownAt.current = Date.now()
      seen = next
    })
    observer.observe(pane, { subtree: true, childList: true, attributes: true, attributeFilter: ['disabled', 'aria-keyshortcuts'] })
    return () => observer.disconnect()
  }, [selection])
  const onKeyDown = useCallback((event: KeyboardEvent<HTMLElement>) => {
    const button = decisionKeyButton(event, paneRef.current, keys, shownAt.current)
    if (!button) return
    event.preventDefault()
    button.click()
  }, [keys])
  return { paneRef, onKeyDown }
}
