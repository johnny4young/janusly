import { useEffect, useLayoutEffect, useRef, type RefObject } from 'react'

export type DismissReason = 'outside' | 'escape'

/** While `open`, a press outside every ref, or Escape, calls `onDismiss`. An Escape already
 *  handled by something inside (default prevented) is left alone. */
export function useDismiss(
  open: boolean,
  refs: ReadonlyArray<RefObject<Element | null>>,
  onDismiss: (reason: DismissReason) => void,
): void {
  const latest = useRef({ refs, onDismiss })
  useLayoutEffect(() => {
    latest.current = { refs, onDismiss }
  })

  useEffect(() => {
    if (!open) return
    const onPointer = (event: PointerEvent) => {
      const target = event.target as Node
      if (latest.current.refs.some((ref) => ref.current?.contains(target))) return
      latest.current.onDismiss('outside')
    }
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== 'Escape' || event.defaultPrevented) return
      event.preventDefault()
      latest.current.onDismiss('escape')
    }
    document.addEventListener('pointerdown', onPointer)
    document.addEventListener('keydown', onKey)
    return () => {
      document.removeEventListener('pointerdown', onPointer)
      document.removeEventListener('keydown', onKey)
    }
  }, [open])
}
