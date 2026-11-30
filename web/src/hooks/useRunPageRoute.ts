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

/** The list takes focus back when a run's page closes, so keyboard and screen reader users keep their place. */
export function focusActivityFeed(): void {
  requestAnimationFrame(() => document.getElementById('activity-feed-heading')?.focus())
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
        focusActivityFeed()
      }
    }
    follow()
    // In-app writes come from openRun itself; only the browser's navigation is followed here.
    // A traversal fires popstate and then hashchange for the same URL; follow it once.
    let popped: string | null = null
    const onPopState = () => {
      popped = window.location.hash
      follow()
    }
    const onHashChange = () => {
      const paired = popped === window.location.hash
      popped = null
      if (!paired) follow()
    }
    window.addEventListener('popstate', onPopState)
    window.addEventListener('hashchange', onHashChange)
    return () => {
      window.removeEventListener('popstate', onPopState)
      window.removeEventListener('hashchange', onHashChange)
    }
  }, [ready])

  const previous = useRef(runId)
  useEffect(() => {
    const was = previous.current
    previous.current = runId
    if (activeTab !== 'runs') return
    const route = readRoute()
    // A pending queue or day handoff is consumed by the list; never overwrite it.
    if (route?.queueFocus || route?.deadLetterId || route?.focusDay) return
    // A run that replaced the one on its page (a rerun or a fork) is a new entry, so Back returns to the first.
    if (runId && route?.runId !== runId) writeRoute({ tab: 'runs', runId }, was && route?.runId === was ? 'push' : 'replace')
    else if (!runId && was && route?.runId === was) writeRoute({ tab: 'runs' }, 'replace')
  }, [activeTab, runId])
}
