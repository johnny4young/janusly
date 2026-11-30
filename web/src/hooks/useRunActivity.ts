import { useEffect, useState } from 'react'

import { contractApi } from '../api'
import { isGetRunsRunIdActivityResponse } from '../lib/api-guards/operations/GetRunsRunIdActivity'
import { isTerminalRunStatus } from '../lib/status'
import type { RunActivityEntry } from '../run-actor-lanes'
import { useRunMap } from './useRunMap'

const EMPTY_ACTIVITY: RunActivityEntry[] = []

/**
 * Agent calls and Ask answers about a run: read with each run map refresh
 * while the run is live and once after. Readers of the same refresh share
 * one request, since an unsignalled read joins the API's in-flight GET.
 */
export function useRunActivity(runId: string): readonly RunActivityEntry[] {
  const snapshot = useRunMap(runId)
  const refreshKey = snapshot === null ? undefined : isTerminalRunStatus(snapshot.map.run.status) ? 'final' : snapshot.receivedAt
  const [state, setState] = useState<{ runId: string; entries: RunActivityEntry[] } | null>(null)
  useEffect(() => {
    if (refreshKey === undefined) return
    let cancelled = false
    contractApi('GET /runs/{runId}/activity', `/v1/runs/${encodeURIComponent(runId)}/activity`, undefined, {
      guard: isGetRunsRunIdActivityResponse,
    }).then(data => { if (!cancelled) setState({ runId, entries: data.entries }) }, () => undefined)
    return () => { cancelled = true }
  }, [runId, refreshKey])
  return state?.runId === runId ? state.entries : EMPTY_ACTIVITY
}
