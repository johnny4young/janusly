import { createContext, useContext, useEffect, useMemo, useRef, useState } from 'react'
import { currentSavedWorkflowAuthority, ownCanvas, ownsScope } from '../lib/canvas-authority'
import { readWorkflowVersionPage, type WorkflowVersionRow } from '../lib/list-contract'
import { attributeSteps, stepFingerprint, type StepAuthorship } from '../lib/node-authorship'
import { useResourceRefresh, PLATFORM_TAG } from '../lib/query-cache'
import { useRead } from '../lib/use-read'
import type { StepCatalog } from '../lib/step-anatomy'
import { readToolApprovalList } from '../lib/tool-approval-policy'
import { useWorkflowStore } from '../store'
import type { ToolSchema, WorkflowGraphNode } from '../types'
import { VERSION_TAGS } from './version-canvas'

/** What every step on a canvas reads besides its own config. */
export type CanvasStepFacts = {
  catalog: StepCatalog
  /** Who last changed each step; null when the canvas holds no saved version. */
  authors: ReadonlyMap<string, StepAuthorship<WorkflowVersionRow>> | null
}

const NO_APPROVALS: ReadonlySet<string> = new Set()
const UNKNOWN_CATALOG: StepCatalog = { writeSide: null, approvalRequired: NO_APPROVALS }

export const CanvasStepFactsContext = createContext<CanvasStepFacts>({ catalog: UNKNOWN_CATALOG, authors: null })
export const useCanvasStepFacts = () => useContext(CanvasStepFactsContext)

const POLICY_TAGS = [PLATFORM_TAG, 'org-config'] as const

/** Which built-in tools write, and which the organization makes wait for a person. */
export function useStepCatalog(tools: readonly ToolSchema[] | undefined, active: boolean): StepCatalog {
  // Without the policy the canvas only leaves the chip off.
  const { state } = useRead(active ? readToolApprovalList : null, POLICY_TAGS, 'common.unknown')
  const listed = state.kind === 'ready' ? state.data : null
  return useMemo(() => ({
    writeSide: tools && tools.length > 0 ? new Map(tools.map(tool => [tool.name, tool.writeSide])) : null,
    approvalRequired: listed ? new Set(listed) : NO_APPROVALS,
  }), [listed, tools])
}

const fingerprints = new WeakMap<WorkflowGraphNode['data'], string>()
function dataFingerprint(data: WorkflowGraphNode['data']): string {
  let known = fingerprints.get(data)
  if (known === undefined) fingerprints.set(data, known = stepFingerprint({ type: data.type, label: data.label, config: data.config }))
  return known
}

const PAGE = 50
const MAX_PAGES = 4

type History = { key: string; rows: WorkflowVersionRow[]; complete: boolean }

/** Who last changed each step on the canvas, read from its saved versions. */
export function useStepAuthors(nodes: readonly WorkflowGraphNode[], active: boolean): CanvasStepFacts['authors'] {
  const scope = useWorkflowStore(currentSavedWorkflowAuthority)
  const saved = useWorkflowStore(state => state.currentWorkflowSaved)
  const onCanvas = useWorkflowStore(state => state.currentWorkflowVersion)
  const [refreshNonce, refresh] = useResourceRefresh(VERSION_TAGS)
  const [history, setHistory] = useState<History | null>(null)
  // Keyed on content, so a drag or a selection keeps the steps' authors and their identity.
  const contentKey = JSON.stringify(nodes.map(node => [node.id, dataFingerprint(node.data)]))
  const canvas = useMemo(() => new Map(JSON.parse(contentKey) as [string, string][]), [contentKey])
  const latest = useRef(canvas)
  latest.current = canvas
  const versionId = onCanvas?.id
  const version = onCanvas?.version
  const key = saved && versionId ? `${scope}\u0000${versionId}` : null

  useEffect(() => {
    if (!active || !key || version === undefined) return
    const request = ownCanvas(refresh, currentSavedWorkflowAuthority)
    const current = () => ownsScope(request, currentSavedWorkflowAuthority, scope)
    const workflowId = useWorkflowStore.getState().currentWorkflowId
    void (async () => {
      const rows: WorkflowVersionRow[] = []
      let complete = false
      for (let page = 0; page < MAX_PAGES && !complete; page += 1) {
        const before = rows.length > 0 ? rows[rows.length - 1].version : version + 1
        const next = await readWorkflowVersionPage(workflowId, { beforeVersion: before, limit: PAGE }, request.signal)
        rows.push(...next)
        complete = next.length < PAGE || next[next.length - 1]?.version === 1
        // Stop once every step on the canvas has its version.
        if (attributeSteps(latest.current, rows, complete).size === latest.current.size) break
      }
      if (current() && rows[0]?.id === versionId) setHistory({ key, rows, complete })
    })().catch(() => { if (current()) setHistory(null) })
    return () => request.abort()
  }, [active, key, refresh, refreshNonce, scope, version, versionId])

  return useMemo(
    () => history && history.key === key ? attributeSteps(canvas, history.rows, history.complete) : null,
    [canvas, history, key],
  )
}
