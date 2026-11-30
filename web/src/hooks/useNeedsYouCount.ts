import { useEffect, useState } from 'react'
import { contractApi } from '../api'
import { isGetNeedsYouResponse } from '../lib/api-guards/operations/GetNeedsYou'
import { PLATFORM_TAG, useResourceRefresh } from '../lib/query-cache'

const NEEDS_YOU_TAGS = [PLATFORM_TAG, 'runs', 'recovery'] as const
const REFRESH_MS = 60_000

/** How many decisions wait on the signed-in person; null until the first read lands or after it fails. */
export function useNeedsYouCount(enabled: boolean): number | null {
  const [nonce, refresh] = useResourceRefresh(NEEDS_YOU_TAGS)
  const [count, setCount] = useState<number | null>(null)

  useEffect(() => {
    if (!enabled) return
    const timer = window.setInterval(() => {
      if (document.visibilityState === 'visible') refresh()
    }, REFRESH_MS)
    return () => window.clearInterval(timer)
  }, [enabled, refresh])

  useEffect(() => {
    // Off, the last count stays so the chip does not blink when the shell shows again.
    if (!enabled) return
    const controller = new AbortController()
    contractApi('GET /needs-you', '/v1/needs-you', undefined, { signal: controller.signal, guard: isGetNeedsYouResponse })
      .then((inbox) => setCount(inbox.items.length))
      // A failed read hides the count rather than showing a stale one.
      .catch(() => { if (!controller.signal.aborted) setCount(null) })
    return () => controller.abort()
  }, [enabled, nonce])

  return count
}
