import { useEffect, useState } from 'react'

import { contractApi } from '../api'
import { isGetRunsRunIdActivityResponse } from '../lib/api-guards/operations/GetRunsRunIdActivity'
import { isTerminalRunStatus } from '../lib/status'
import type { RunActivityEntry } from '../run-actor-lanes'
import { useRunMap } from './useRunMap'

const EMPTY_ACTIVITY: RunActivityEntry[] = []
const pending = new Map<string, Promise<RunActivityEntry[]>>()

/**
 * One read per run map refresh, shared by its readers while in flight. The
 * signal opts out of api()'s settled-GET reuse, so a later refresh is fresh.
 */
function readActivity(runId: string, refreshKey: number | 'final'): Promise<RunActivityEntry[]> {
  const key = `${runId}:${refreshKey}`
  let read = pending.get(key)
  if (!read) {
    read = contractApi('GET /runs/{runId}/activity', `/v1/runs/${encodeURIComponent(runId)}/activity`, undefined, {
      signal: new AbortController().signal,
      guard: isGetRunsRunIdActivityResponse,
    }).then(data => data.entries)
    pending.set(key, read)
    const settled = () => { pending.delete(key) }
    read.then(settled, settled)
  }
  return read
}

/** Agent calls and Ask answers about a run: read with each run map refresh while the run is live and once after. */
export function useRunActivity(runId: string): readonly RunActivityEntry[] {
  const snapshot = useRunMap(runId)
  const refreshKey = snapshot === null ? undefined : isTerminalRunStatus(snapshot.map.run.status) ? 'final' : snapshot.receivedAt
  const [state, setState] = useState<{ runId: string; entries: RunActivityEntry[] } | null>(null)
  useEffect(() => {
    if (refreshKey === undefined) return
    let cancelled = false
    readActivity(runId, refreshKey).then(entries => { if (!cancelled) setState({ runId, entries }) }, () => undefined)
    return () => { cancelled = true }
  }, [runId, refreshKey])
  return state?.runId === runId ? state.entries : EMPTY_ACTIVITY
}
