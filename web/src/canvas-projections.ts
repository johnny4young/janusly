/**
 * Pure projection helpers for the React Flow canvas. The App-level
 * memos call into these to build the `visibleNodes` / `visibleEdges`
 * arrays React Flow consumes. By design these functions:
 *
 * - Do NOT depend on the current UI locale (no `t`, no `i18n.language`
 *   in the function signature). Locale-dependent rendering (the step's
 *   kicker and title, and the edge labels) lives inside the
 *   leaf components `WorkflowStepNode` and `WorkflowEdge`, both of
 *   which subscribe via `useT()` and re-render on language change.
 * - Do NOT emit React-Flow style objects. Visual selection state is
 *   encoded via the `selected` field that the custom edge component
 *   projects onto a `data-selected` DOM attribute; the stroke + width
 *   changes live in `web/src/styles/canvas.css` keyed on
 *   `.we-edge[data-selected="true"]`.
 *
 * Together those two choices preserve React Flow's identity-based memo
 * across `platformVersion` bumps and locale toggles, so the canvas
 * stops re-rendering N-per-tick.
 *
 * Used by `web/src/App.tsx`.
 */

import { isNonEmptyString } from './lib/guards'
import type { JsonObject, WorkflowDefinition, WorkflowGraphEdge, WorkflowGraphNode, WorkflowInputSchemaShape, RunNode, RunSummary } from './types'

function asObject(value: unknown): JsonObject | null {
  return value && typeof value === 'object' && !Array.isArray(value) ? value as JsonObject : null
}

const WORKFLOW_INPUT_TYPES = new Set<WorkflowInputSchemaShape['type']>(['string', 'number', 'boolean', 'object', 'array'])
const WORKFLOW_INPUT_SCHEMA_NODE_MAX = 512

/**
 * Validate the recursive workflow-input subset without pulling Zod into the
 * web boot chunk. The explicit work list avoids overflowing the JS stack when
 * localStorage or a historical payload contains maliciously deep JSON.
 */
function isWorkflowInputSchema(value: unknown): value is WorkflowInputSchemaShape {
  const pending: unknown[] = [value]
  let visited = 0

  while (pending.length > 0) {
    const schema = asObject(pending.pop())
    if (!schema || !WORKFLOW_INPUT_TYPES.has(schema.type as WorkflowInputSchemaShape['type'])) return false
    if (schema.description !== undefined && typeof schema.description !== 'string') return false
    if (schema.required !== undefined && (!Array.isArray(schema.required) || !schema.required.every(item => typeof item === 'string'))) return false
    if (schema.enum !== undefined && !Array.isArray(schema.enum)) return false
    if (schema.items !== undefined) pending.push(schema.items)

    if (schema.properties !== undefined) {
      const properties = asObject(schema.properties)
      if (!properties) return false
      pending.push(...Object.values(properties))
    }

    // Match the Go contract boundary so a stored/run snapshot cannot be valid
    // on one side and monopolise the browser main thread on the other.
    visited += 1
    if (visited > WORKFLOW_INPUT_SCHEMA_NODE_MAX) return false
  }

  return true
}

/** Validate a persisted run workflow as a complete graph, never a partial one. */
export function getRunWorkflowSnapshot(inputJson: RunSummary['inputJson']): WorkflowDefinition | null {
  const workflow = asObject(asObject(inputJson)?.workflow)
  let positionKeys: string[] = []
  if (!workflow || !Array.isArray(workflow.nodes) || !Array.isArray(workflow.edges)) return null
  if (workflow.dslVersion !== undefined && workflow.dslVersion !== '1.0') return null
  if (workflow.id !== undefined && !isNonEmptyString(workflow.id)) return null
  if (workflow.name !== undefined && !isNonEmptyString(workflow.name)) return null
  if (workflow.metadata !== undefined) {
    const metadata = asObject(workflow.metadata)
    if (!metadata) return null
    if (metadata.description !== undefined && typeof metadata.description !== 'string') return null
    if (metadata.tags !== undefined && (!Array.isArray(metadata.tags)
      || !metadata.tags.every(tag => isNonEmptyString(tag)))) return null
  }
  if (workflow.inputs !== undefined && !isWorkflowInputSchema(workflow.inputs)) return null
  if (workflow.outputs !== undefined) {
    const outputs = asObject(workflow.outputs)
    if (!outputs || !Object.values(outputs).every(output => typeof output === 'string')) return null
  }
  if (workflow.templatePolicy !== undefined
    && workflow.templatePolicy !== 'lenient'
    && workflow.templatePolicy !== 'strict') return null
  if (workflow.ui !== undefined) {
    const ui = asObject(workflow.ui)
    if (!ui) return null
    if (ui.positions !== undefined) {
      const positions = asObject(ui.positions)
      if (!positions) return null
      positionKeys = Object.keys(positions)
      for (const positionValue of Object.values(positions)) {
        const position = asObject(positionValue)
        if (!position || typeof position.x !== 'number' || !Number.isFinite(position.x)
          || typeof position.y !== 'number' || !Number.isFinite(position.y)) return null
      }
    }
  }

  const nodeIds = new Set<string>()
  for (const rawNode of workflow.nodes) {
    const node = asObject(rawNode)
    if (!isNonEmptyString(node?.id) || !isNonEmptyString(node.type)) return null
    if (node.label !== undefined && (!isNonEmptyString(node.label) || node.label.length > 80)) return null
    if (node.config !== undefined && !asObject(node.config)) return null
    if (nodeIds.has(node.id)) return null
    nodeIds.add(node.id)
  }
  if (positionKeys.some(nodeId => !nodeIds.has(nodeId))) return null

  for (const rawEdge of workflow.edges) {
    const edge = asObject(rawEdge)
    if (!isNonEmptyString(edge?.from) || !isNonEmptyString(edge.to)) return null
    if (!nodeIds.has(edge.from) || !nodeIds.has(edge.to)) return null
    if (edge.id !== undefined && !isNonEmptyString(edge.id)) return null
    if (edge.condition !== undefined && !isNonEmptyString(edge.condition)) return null
    if (edge.onError !== undefined && typeof edge.onError !== 'boolean') return null
  }

  return workflow as WorkflowDefinition
}

/**
 * Convert a persisted workflow snapshot into the editor-neutral React Flow
 * graph shape. New workflow JSON may persist visual positions; a step without
 * one is laid out left to right by `layoutSteps`.
 * It is deliberately topology-agnostic: invalid cycles still render every
 * persisted step instead of silently omitting evidence from the run snapshot.
 */
export function workflowToGraph(workflow: WorkflowDefinition): {
  nodes: WorkflowGraphNode[]
  edges: WorkflowGraphEdge[]
} {
  const links = workflow.edges.map(edge => ({ from: edge.from, to: edge.to, down: routesDown(edge) }))
  const positions = layoutSteps(workflow.nodes.map(node => node.id), links, workflow.ui?.positions ?? {})
  const nodes = workflow.nodes.map(node => ({
      id: node.id,
      position: positions.get(node.id)!,
      // Empty labels keep resolving localized type copy at render time.
      data: { label: node.label ?? '', type: node.type, config: node.config ?? {} },
    }))

  const usedCanvasEdgeIds = new Set<string>()
  const edges = workflow.edges.map((edge, index) => {
    const contractId = edge.id?.trim()
    const fallbackBase = `e${index}`
    let canvasId = contractId || fallbackBase
    if (usedCanvasEdgeIds.has(canvasId)) canvasId = fallbackBase
    let suffix = 1
    while (usedCanvasEdgeIds.has(canvasId)) {
      canvasId = `${fallbackBase}-${suffix}`
      suffix += 1
    }
    usedCanvasEdgeIds.add(canvasId)
    return {
      id: canvasId,
      source: edge.from,
      target: edge.to,
      label: edge.condition ? 'condition' : undefined,
      animated: Boolean(edge.condition),
      data: {
        condition: edge.condition,
        onError: edge.onError,
        ...(contractId ? { contractId } : {}),
      },
    }
  })

  return { nodes, edges }
}

const NODE_FOOTPRINT = { width: 240, height: 170 }
const ORIGIN = { x: 80, y: 80 }
const COLUMN = 260
const ROW = 190

type Point = { x: number; y: number }
type Link = { from: string; to: string; down: boolean }

const overlaps = (point: Point, placed: Iterable<Point>) => {
  for (const other of placed) {
    if (Math.abs(other.x - point.x) < NODE_FOOTPRINT.width && Math.abs(other.y - point.y) < NODE_FOOTPRINT.height) return true
  }
  return false
}

/**
 * A path that only tests its own step's boolean result reads as yes or no;
 * any other condition keeps its expression.
 */
export function branchAnswer(condition: string | undefined, source: string): 'yes' | 'no' | null {
  if (!condition) return null
  const ref = `context.${source}.output.result`
  switch (condition.replace(/\s+/g, ' ').trim()) {
    case ref: case `${ref} === true`: case `${ref} == true`: return 'yes'
    case `!${ref}`: case `${ref} === false`: case `${ref} == false`: return 'no'
    default: return null
  }
}

/** A path drawn downward: an error route, or a branch's "no". */
export function routesDown(edge: { from: string; condition?: string; onError?: boolean }): boolean {
  return edge.onError === true || branchAnswer(edge.condition, edge.from) === 'no'
}

/** The targets every path into which is `only`, such as an error route. */
export function targetsOnlyReachedBy<L extends { to: string }>(links: readonly L[], only: (link: L) => boolean): Set<string> {
  const other = new Set(links.filter(link => !only(link)).map(link => link.to))
  return new Set(links.filter(link => only(link) && !other.has(link.to)).map(link => link.to))
}

/**
 * Positions for steps that have none, left to right: a step's column follows
 * its longest path from a start and it sits level with its first placed parent,
 * or under it when only downward paths reach it. Stored positions never move.
 */
export function layoutSteps(ids: readonly string[], links: readonly Link[], stored: Readonly<Record<string, Point>>): Map<string, Point> {
  const out = new Map<string, Point>()
  for (const id of ids) if (stored[id]) out.set(id, { x: stored[id].x, y: stored[id].y })
  if (out.size === ids.length) return out
  const known = new Set(ids)
  const valid = links.filter(link => known.has(link.from) && known.has(link.to))
  // Longest path in topological order; a path back into a step already
  // placed closes a cycle and does not push columns.
  const depth = new Map(ids.map(id => [id, 0]))
  const pending = new Map(ids.map(id => [id, 0]))
  const outgoing = new Map<string, Link[]>()
  const parents = new Map<string, string[]>()
  for (const link of valid) {
    pending.set(link.to, pending.get(link.to)! + 1)
    if (outgoing.has(link.from)) outgoing.get(link.from)!.push(link)
    else outgoing.set(link.from, [link])
    if (parents.has(link.to)) parents.get(link.to)!.push(link.from)
    else parents.set(link.to, [link.from])
  }
  const done = new Set<string>()
  const ready = ids.filter(id => pending.get(id) === 0)
  for (let next = 0, cycle = 0; done.size < ids.length;) {
    // Advance only over queued steps, so one queued after a cycle break is still taken in order.
    let id = next < ready.length ? ready[next++] : undefined
    if (id === undefined) {
      while (done.has(ids[cycle])) cycle += 1
      id = ids[cycle]
    }
    if (done.has(id)) continue
    done.add(id)
    for (const link of outgoing.get(id) ?? []) {
      if (done.has(link.to)) continue
      depth.set(link.to, Math.max(depth.get(link.to)!, depth.get(id)! + (link.down ? 0 : 1)))
      pending.set(link.to, pending.get(link.to)! - 1)
      if (pending.get(link.to) === 0) ready.push(link.to)
    }
  }
  const below = targetsOnlyReachedBy(valid, link => link.down)
  const order = ids.filter(id => !out.has(id))
    .map((id, index) => ({ id, index, late: below.has(id) }))
    .sort((left, right) => depth.get(left.id)! - depth.get(right.id)! || Number(left.late) - Number(right.late) || left.index - right.index)
  // A step under its parent waits for that parent, so a chain of downward paths stacks in order.
  const deferred = new Map<string, number>()
  for (let index = 0; index < order.length; index += 1) {
    const { id, late } = order[index]
    const parent = parents.get(id)?.map(from => out.get(from)).find(Boolean)
    if (late && !parent && (deferred.get(id) ?? 0) < order.length && parents.get(id)?.some(from => !out.has(from))) {
      deferred.set(id, (deferred.get(id) ?? 0) + 1)
      order.push(order[index])
      continue
    }
    const point = late && parent
      ? { x: parent.x, y: parent.y + ROW }
      : { x: ORIGIN.x + depth.get(id)! * COLUMN, y: parent?.y ?? ORIGIN.y }
    while (overlaps(point, out.values())) point.y += ROW
    out.set(id, point)
  }
  return out
}

/** A deleted step keeps its old position unless a step of the newer side now sits there. */
export function placeRemoved(position: { x: number; y: number }, placed: { x: number; y: number }[]) {
  const next = { ...position }
  while (placed.some(other => Math.abs(other.x - next.x) < NODE_FOOTPRINT.width && Math.abs(other.y - next.y) < NODE_FOOTPRINT.height)) {
    next.x += NODE_FOOTPRINT.width
  }
  return next
}

const DOWN_HANDLES = { sourceHandle: 'down', targetHandle: 'down-in' }

/**
 * Project the raw workflow edges into the React-Flow shape. The
 * returned objects carry `type: 'workflowEdge'` so React Flow routes
 * them to the custom edge component (registered in
 * `WorkflowCanvas.tsx`). `selected` is set on the matching edge so
 * the component can flip `data-selected` for CSS-driven styling.
 * A downward path (on error, a branch's "no") leaves the bottom of its
 * step and enters the top of the next, while the flow runs left to right.
 *
 * Locale-independent: identical inputs produce identical outputs
 * regardless of UI language. Identity stable when `edges` +
 * `selectedEdgeId` are unchanged across calls — that's what React
 * Flow needs to skip downstream work.
 */
export function projectVisibleEdges(
  edges: WorkflowGraphEdge[],
  selectedEdgeId: string | null,
): WorkflowGraphEdge[] {
  return edges.map((edge) => {
    const hasCondition = Boolean(edge.data?.condition)
    const hasOnError = Boolean(edge.data?.onError)
    const answer = branchAnswer(edge.data?.condition, edge.source)
    const down = hasOnError || answer === 'no'
    return {
      ...edge,
      type: 'workflowEdge',
      animated: hasCondition,
      selected: selectedEdgeId === edge.id,
      ...(down ? DOWN_HANDLES : {}),
      data: { ...edge.data, hasCondition, hasOnError, answer },
    }
  })
}

/** Run-status lookup keyed by node id, sourced from `runNodes`. */
export type NodeStatusMap = ReadonlyMap<string, RunNode['status']>
/** Validation issue shape — only the `nodeId` field matters here. */
export type ValidationIssue = { nodeId?: string }

/**
 * Project the raw workflow nodes into the React-Flow shape. Status,
 * validation flag, and selection state are folded into `data` so
 * `WorkflowStepNode` can read them. The label is not pre-resolved:
 * `WorkflowStepNode` falls back to `getNodeLabel(type)` at render time,
 * so a locale change re-renders only the nodes.
 */
export function projectVisibleNodes(
  nodes: WorkflowGraphNode[],
  statusMap: NodeStatusMap,
  validationIssues: readonly ValidationIssue[],
  selectedNodeId: string | null,
): WorkflowGraphNode[] {
  return nodes.map((node) => {
    const status = statusMap.get(node.id) ?? 'pending'
    const hasValidationError = validationIssues.some((issue) => issue.nodeId === node.id)
    const isSelected = selectedNodeId === node.id
    return {
      ...node,
      type: 'workflowStep',
      data: { ...node.data, status, hasValidationError },
      selected: isSelected,
    }
  })
}
