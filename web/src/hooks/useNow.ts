import { useSyncExternalStore } from 'react'

const TICK_MS = 5_000

let now = Date.now()
let timer: number | undefined
const listeners = new Set<() => void>()

function subscribe(listener: () => void): () => void {
  listeners.add(listener)
  if (timer === undefined) {
    now = Date.now()
    timer = window.setInterval(() => {
      now = Date.now()
      for (const notify of listeners) notify()
    }, TICK_MS)
  }
  return () => {
    listeners.delete(listener)
    if (listeners.size === 0) {
      window.clearInterval(timer)
      timer = undefined
    }
  }
}

const idle = () => () => {}
const snapshot = () => now

/** A coarse clock shared by every subscriber, so a list of deadlines runs one timer. */
export function useNow(enabled = true): number {
  // With no timer running the cached instant is stale; refresh it before the first render reads it.
  if (timer === undefined) now = Date.now()
  return useSyncExternalStore(enabled ? subscribe : idle, snapshot)
}
