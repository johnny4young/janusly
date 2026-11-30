import { useEffect, useRef } from 'react'
import { readRoute, writeRoute } from '../lib/route'
import { useWorkflowStore } from '../store'
import type { ActiveTab } from '../types'

type RunPageRouteOptions = {
  /** The final tenant and its permissions are known; opening earlier would be undone. */
  ready: boolean
  activeTab: ActiveTab
  runId: string | null
  openRun: (id: string) => unknown
  clearActiveRun: () => void
}

/**
 * Keeps a run's page and `#/runs/<runId>` telling the same story. A cold load
 * or browser navigation to a run page opens that run, and navigating back to
 * the bare list closes it; an open run on Activity writes its own hash.
 */
export function useRunPageRoute({ ready, activeTab, runId, openRun, clearActiveRun }: RunPageRouteOptions): void {
  const actions = useRef({ openRun, clearActiveRun })
  actions.current = { openRun, clearActiveRun }

  useEffect(() => {
    if (!ready) return
    const follow = () => {
      const route = readRoute()
      if (route?.tab !== 'runs') return
      const current = useWorkflowStore.getState().runId
      if (route.runId) {
        if (route.runId !== current) void actions.current.openRun(route.runId)
      } else if (current && !route.queueFocus && !route.deadLetterId && !route.focusDay) {
        actions.current.clearActiveRun()
      }
    }
    follow()
    // In-app writes come from openRun itself; only the browser's navigation is followed here.
    window.addEventListener('popstate', follow)
    window.addEventListener('hashchange', follow)
    return () => {
      window.removeEventListener('popstate', follow)
      window.removeEventListener('hashchange', follow)
    }
  }, [ready])

  const previous = useRef(runId)
  useEffect(() => {
    const was = previous.current
    previous.current = runId
    if (activeTab !== 'runs') return
    const route = readRoute()
    if (runId && route?.runId !== runId) writeRoute({ tab: 'runs', runId }, 'replace')
    else if (!runId && was && route?.runId === was) writeRoute({ tab: 'runs' }, 'replace')
  }, [activeTab, runId])
}
