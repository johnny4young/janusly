import { useEffect } from 'react'
import { onRouteChange, readRoute, writeRoute, type WorkspaceRoute } from '../lib/route'
import { useWorkflowStore } from '../store'

function applyIfMoved(route: WorkspaceRoute | null): void {
  if (!route) return
  const state = useWorkflowStore.getState()
  if (route.tab === state.activeTab && (route.recoveryCaseId ?? null) === (route.tab === 'recoveryCase' ? state.activeRecoveryCaseId : null)) return
  state.applyRoute(route)
}

/**
 * Keeps the store and the URL hash telling the same story: a cold load with
 * no hash writes the restored tab so the first link is already shareable,
 * and browser navigation (back, forward, a typed hash) lands in the store
 * without writing the hash again.
 */
export function useRouteSync(): void {
  useEffect(() => {
    // The hash can change between store creation and this subscription; read it again.
    const route = readRoute()
    if (route) applyIfMoved(route)
    else writeRoute({ tab: useWorkflowStore.getState().activeTab }, 'replace')
    return onRouteChange(applyIfMoved)
  }, [])
}
