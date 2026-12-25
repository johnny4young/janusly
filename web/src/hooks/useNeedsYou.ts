import { useEffect, useState } from 'react'
import { contractApi } from '../api'
import { isGetNeedsYouResponse } from '../lib/api-guards/operations/GetNeedsYou'
import type { NeedsYou } from '../lib/api-types.generated'
import { PLATFORM_TAG, useResourceRefresh } from '../lib/query-cache'
import { useWorkflowStore } from '../store'

export const NEEDS_YOU_TAGS = [PLATFORM_TAG, 'runs', 'recovery', 'workflows', 'agent-clients'] as const
const REFRESH_MS = 60_000
// A held agent call escalates, and gives up, within minutes.
const GATE_REFRESH_MS = 15_000

export type NeedsYouRead =
  | { status: 'loading'; inbox: null }
  | { status: 'error'; inbox: null }
  | { status: 'ready'; inbox: NeedsYou }

export const NEEDS_YOU_LOADING: NeedsYouRead = { status: 'loading', inbox: null }

/** The viewer's local midnight, so "decided today" follows their day. */
function localDayStart(now = new Date()): string {
  return new Date(now.getFullYear(), now.getMonth(), now.getDate()).toISOString()
}

/** Decisions waiting on the signed-in person; the shell count and Home's inbox share this one read. */
export function useNeedsYou(enabled: boolean): NeedsYouRead {
  const [nonce, refresh] = useResourceRefresh(NEEDS_YOU_TAGS)
  const orgId = useWorkflowStore((state) => state.orgId)
  // Keyed by workspace so a switch never shows the previous workspace's inbox.
  const [read, setRead] = useState<{ orgId: string | null; value: NeedsYouRead } | null>(null)

  const gated = read?.value.inbox?.items.some((item) => item.kind === 'agent_gate')

  useEffect(() => {
    if (!enabled) return
    const timer = window.setInterval(() => {
      if (document.visibilityState === 'visible') refresh()
    }, gated ? GATE_REFRESH_MS : REFRESH_MS)
    return () => window.clearInterval(timer)
  }, [enabled, gated, refresh])

  useEffect(() => {
    // Off, the last read stays so the count does not blink when the shell shows again.
    if (!enabled) return
    const controller = new AbortController()
    contractApi('GET /needs-you', `/v1/needs-you?dayStart=${encodeURIComponent(localDayStart())}`, undefined, {
      signal: controller.signal, guard: isGetNeedsYouResponse,
    })
      .then((inbox) => { if (!controller.signal.aborted) setRead({ orgId, value: { status: 'ready', inbox } }) })
      // A failed read hides the count rather than showing a stale one.
      .catch(() => { if (!controller.signal.aborted) setRead({ orgId, value: { status: 'error', inbox: null } }) })
    return () => controller.abort()
  }, [enabled, nonce, orgId])

  return read?.orgId === orgId ? read.value : NEEDS_YOU_LOADING
}

/** How many decisions wait; null until the first read lands or after it fails. */
export function needsYouCount(read: NeedsYouRead): number | null {
  return read.status === 'ready' ? read.inbox.items.length : null
}
