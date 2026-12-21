/**
 * React Flow canvas wrapper — the workflow editor's main surface. The
 * `workflowNodeTypes` map (from `./WorkflowStepNode`) plugs the custom
 * step renderer in. The browser-mode tests in `WorkflowCanvas.browser.test.tsx`
 * lock its render contract; before changing the DOM structure
 * inspect those tests for selector breakage.
 *
 * Used by `App.tsx` (the workspace's main pane).
 */

import React, { useCallback, useEffect, useMemo, useRef, type ReactNode } from 'react'
import { Background, BackgroundVariant, Controls, MiniMap, ReactFlow, useReactFlow } from '@xyflow/react'
import type { AriaLabelConfig, EdgeMouseHandler, NodeMouseHandler, OnBeforeDelete, OnConnect, OnEdgesChange, OnMove, OnMoveEnd, OnNodesChange, Viewport } from '@xyflow/react'
import type { AiReviewIssue, ReadinessResult, ValidationIssue, WorkflowGraphEdge, WorkflowGraphNode } from '../types'
import { workflowNodeTypes } from './WorkflowStepNode'
import { workflowEdgeTypes } from './WorkflowEdge'
import { ErrorBoundary } from './ErrorBoundary'
import { useConfirm } from './ConfirmDialog'
import { formatStatusLabel, getNodeLabel, nodeTypes } from '../constants'
import { readCanvasViewport, writeCanvasViewport } from '../canvas-viewport'
import { useT } from '../i18n'
import { registerNodePlacementResolver, useWorkflowStore } from '../store'
import { Redo2, Undo2 } from 'lucide-react'
import { hasNodePaletteDrag, readNodePaletteDrag } from '../canvas-node-drag'
import { buildAuthoringProblems, type AuthoringProblem } from './authoring-problems'
import { CanvasProblemsBand, CanvasProblemsChip } from './CanvasProblems'
import { CanvasStepPicker } from './CanvasStepPicker'
import { targetsOnlyReachedBy } from '../canvas-projections'
import '@xyflow/react/dist/style.css'
import { Button } from '@/components/ui/Button'
import { usePrefersReducedMotion } from '../hooks/usePrefersReducedMotion'
import { COMPACT_WORKSPACE_QUERY, MOBILE_WORKSPACE_QUERY, useMediaQuery } from '../hooks/useMediaQuery'
import './WorkflowCanvas.css'

type WorkflowCanvasProps = {
  nodes: WorkflowGraphNode[]
  edges: WorkflowGraphEdge[]
  onNodesChange: OnNodesChange<WorkflowGraphNode>
  onEdgesChange: OnEdgesChange<WorkflowGraphEdge>
  onConnect: OnConnect
  onNodeClick: NodeMouseHandler<WorkflowGraphNode>
  onEdgeClick: EdgeMouseHandler<WorkflowGraphEdge>
  onAddNode?: (type: string, position?: { x: number; y: number }) => void
  onOpenAiStudio?: () => void
  /** When present, the canvas restores this workflow's last saved viewport
   *  (zoom + pan) on mount instead of fitting-to-view, and persists user
   *  pan/zoom under it. Omitted (e.g. unsaved drafts, the locked browser
   *  tests) → always fit-to-view, no persistence. */
  viewportWorkflowId?: string
  /** `observe` renders an immutable run snapshot: operators can pan/zoom and
   *  focus nodes, but cannot drag, connect, reconnect, or delete anything. */
  mode?: 'author' | 'observe'
  readOnly?: boolean
  /** Keep the mounted editor inert while its tab is hidden. This preserves
   *  viewport/selection without letting its document-level keyboard handlers
   *  react to an interaction in a different workspace. */
  active?: boolean
  validationIssues?: ValidationIssue[]
  readiness?: ReadinessResult | null
  aiReviewIssues?: AiReviewIssue[]
  /** Run totals for the toolbar while observing a run. */
  summary?: ReactNode
  /** A banner over the canvas, such as an AI proposal drawn on it. */
  notice?: ReactNode
  /** A drawn proposal is under review: no step and path counts or minimap over it. */
  reviewing?: boolean
  /** Pinned along the bottom of the canvas, above the flow. */
  footer?: ReactNode
  /** Fits the view again whenever this changes to a defined value. */
  refitKey?: string
}

const NO_ISSUES: never[] = []
const FIT_VIEW_OPTIONS = { padding: '9%' } as const
const DEFAULT_WORKFLOW_NODE_SCREEN_SIZE = { width: 238, height: 96 }
export const MINIMAP_NODE_THRESHOLD = 6

function acceptsCanvasDrop(target: EventTarget | null): boolean {
  return target instanceof Element
    && target.closest('.react-flow__controls, .react-flow__minimap') === null
}

/** Render the workflow editor canvas with React Flow + custom step nodes.
 *  Memoized so it only re-renders when its (stable) graph + handler props
 *  actually change, not on every unrelated store tick from the App root. */
// The footer's bottom inset plus React Flow's own panel margin.
const FOOTER_GAP = 31
const MIN_ZOOM = 0.45
const NARROW_MIN_ZOOM = 0.15
// The board's margin around a fitted graph, and the gap kept from floating chrome.
const REFIT_SIDE = 36
const REFIT_GAP = 16

export const WorkflowCanvas = React.memo(function WorkflowCanvas({ nodes, edges, onNodesChange, onEdgesChange, onConnect, onNodeClick, onEdgeClick, onAddNode, onOpenAiStudio, viewportWorkflowId, mode = 'author', readOnly = false, active = true, validationIssues = NO_ISSUES, readiness = null, aiReviewIssues = NO_ISSUES, summary, notice, reviewing = false, footer, refitKey }: WorkflowCanvasProps) {
  const { t } = useT()
  const confirmDialog = useConfirm()
  const observing = mode === 'observe'
  const covered = useWorkflowStore((s) => s.canvasCovered)
  const editing = active && !covered && !observing && !readOnly
  const canUndo = useWorkflowStore((s) => s.historyPast.length > 0)
  const canRedo = useWorkflowStore((s) => s.historyFuture.length > 0)
  const undoCanvas = useWorkflowStore((s) => s.undoCanvas)
  const redoCanvas = useWorkflowStore((s) => s.redoCanvas)

  // Cmd/Ctrl+Z undoes, Shift restores — but never while the operator is
  // typing in a field (the browser's own text undo wins there).
  useEffect(() => {
    if (!editing) return
    const onKeyDown = (event: KeyboardEvent) => {
      if (!(event.metaKey || event.ctrlKey) || event.key.toLowerCase() !== 'z') return
      const target = event.target as HTMLElement | null
      if (target && (target.tagName === 'INPUT' || target.tagName === 'TEXTAREA' || target.isContentEditable)) return
      event.preventDefault()
      if (event.shiftKey) redoCanvas()
      else undoCanvas()
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [editing, undoCanvas, redoCanvas])
  const frameRef = useRef<HTMLDivElement | null>(null)
  const footerRef = useRef<HTMLDivElement | null>(null)
  const hasFooter = footer != null
  // React Flow's bottom panels clear the footer however tall it wraps.
  useEffect(() => {
    const node = footerRef.current
    const frame = frameRef.current
    if (!node || !frame || typeof ResizeObserver === 'undefined') return
    let last = 0
    const observer = new ResizeObserver(() => {
      if (node.offsetHeight === last) return
      last = node.offsetHeight
      if (last > 0) frame.style.setProperty('--canvas-footer-clearance', `${last + FOOTER_GAP}px`)
      else frame.style.removeProperty('--canvas-footer-clearance')
    })
    observer.observe(node)
    return () => {
      observer.disconnect()
      frame.style.removeProperty('--canvas-footer-clearance')
    }
  }, [hasFooter])
  const { fitView, getZoom, screenToFlowPosition } = useReactFlow<WorkflowGraphNode, WorkflowGraphEdge>()
  const reduceMotion = usePrefersReducedMotion()
  // A phone fits the whole graph, so it may zoom out further than a wide screen.
  const minZoom = useMediaQuery(MOBILE_WORKSPACE_QUERY) ? NARROW_MIN_ZOOM : MIN_ZOOM
  const compact = useMediaQuery(COMPACT_WORKSPACE_QUERY)
  useEffect(() => {
    if (refitKey === undefined) return
    // Fit the graph at up to full size inside the floating banner, version ribbon and,
    // on a phone, the zoom controls. A later breakpoint change keeps the viewer's view.
    const frame = frameRef.current
    if (!frame) return
    const bounds = frame.getBoundingClientRect()
    const chrome = frame.querySelector('.canvas-chrome')?.getBoundingClientRect()
    const controls = frame.querySelector('.react-flow__controls')?.getBoundingClientRect()
    const narrow = window.matchMedia?.(MOBILE_WORKSPACE_QUERY).matches ?? false
    const top = (chrome ? Math.max(0, chrome.bottom - bounds.top) : 0) + REFIT_GAP
    const bottom = (footerRef.current?.offsetHeight ?? 0) + REFIT_GAP * 2
    const left = narrow && controls ? controls.right - bounds.left + REFIT_GAP : REFIT_SIDE
    void fitView({
      padding: { top: `${top}px`, right: `${narrow ? REFIT_GAP : REFIT_SIDE}px`, bottom: `${bottom}px`, left: `${left}px` },
      maxZoom: 1,
      duration: reduceMotion ? 0 : 240,
    })
  }, [fitView, reduceMotion, refitKey])
  const resolveNodeTopLeft = useCallback((screenPoint: { x: number; y: number }) => {
    const frame = frameRef.current
    if (!frame) return null
    const bounds = frame.getBoundingClientRect()
    if (bounds.width <= 0 || bounds.height <= 0) return null
    const sampleBounds = frame.querySelector<HTMLElement>('.react-flow__node')?.getBoundingClientRect()
    const zoom = getZoom()
    const nodeWidth = sampleBounds?.width ?? DEFAULT_WORKFLOW_NODE_SCREEN_SIZE.width * zoom
    const nodeHeight = sampleBounds?.height ?? DEFAULT_WORKFLOW_NODE_SCREEN_SIZE.height * zoom
    return screenToFlowPosition({
      x: screenPoint.x - nodeWidth / 2,
      y: screenPoint.y - nodeHeight / 2,
    })
  }, [getZoom, screenToFlowPosition])
  useEffect(() => {
    if (!editing) return
    return registerNodePlacementResolver(() => {
      const frame = frameRef.current
      if (!frame) return null
      const bounds = frame.getBoundingClientRect()
      // React Flow's durable position contract uses its backwards-compatible
      // top-left origin. Resolve the node itself around the viewport centre.
      return resolveNodeTopLeft({ x: bounds.left + bounds.width / 2, y: bounds.top + bounds.height / 2 })
    })
  }, [editing, resolveNodeTopLeft])
  const handleDragOver = useCallback((event: React.DragEvent<HTMLDivElement>) => {
    if (!editing || !acceptsCanvasDrop(event.target) || !hasNodePaletteDrag(event.dataTransfer)) return
    event.preventDefault()
    event.dataTransfer.dropEffect = 'copy'
  }, [editing])
  const handleDrop = useCallback((event: React.DragEvent<HTMLDivElement>) => {
    if (!editing || !onAddNode || !acceptsCanvasDrop(event.target)) return
    const type = readNodePaletteDrag(event.dataTransfer)
    if (!type || !nodeTypes.includes(type)) return
    event.preventDefault()
    const position = resolveNodeTopLeft({ x: event.clientX, y: event.clientY })
    onAddNode(type, position ?? undefined)
  }, [editing, onAddNode, resolveNodeTopLeft])
  const problems = useMemo(
    () => observing ? [] : buildAuthoringProblems({ validationIssues, readiness, aiReviewIssues, workflowEdges: edges }),
    [aiReviewIssues, edges, observing, readiness, validationIssues],
  )
  // Problems are sorted worst first, so the first one per step sets its dot.
  const nodeProblems = useMemo(() => {
    const byNode = new Map<string, AuthoringProblem>()
    for (const problem of problems) {
      if (problem.nodeId && !byNode.has(problem.nodeId)) byNode.set(problem.nodeId, problem)
    }
    return byNode
  }, [problems])
  // Give every node a meaningful screen-reader name. React Flow's default node
  // aria-label is just "Node <id>"; announce the step's localized label instead
  // ("Step: Call an API"). Derived here, not in the store, so it stays localized
  // and never pollutes the persisted / serialized graph. React Flow reads
  // `node.ariaLabel` (NodeBase) for the focusable node wrapper.
  // Keyed on the ids, so selecting a path keeps every node's identity.
  const errorOnlyKey = useMemo(
    () => [...targetsOnlyReachedBy(edges.map(edge => ({ to: edge.target, onError: edge.data?.onError === true })), link => link.onError)].sort().join('\u0000'),
    [edges],
  )
  const errorOnly = useMemo(() => new Set(errorOnlyKey ? errorOnlyKey.split('\u0000') : []), [errorOnlyKey])
  const a11yNodes = useMemo(
    () =>
      nodes.map((node) => {
        const label = t(observing ? 'canvas.runNodeAria' : 'canvas.nodeAria', {
          label: node.data.label?.trim() || getNodeLabel(node.data.type),
          status: formatStatusLabel(node.data.status ?? 'pending'),
        })
        const flags = [
          node.data.proposalMark && t(`canvas.proposal.markAria.${node.data.proposalMark}`),
          node.data.runMap?.stuck && t('canvas.runMap.stuck'),
          node.data.runMap?.needsYou && t('canvas.runMap.needsYou'),
        ].filter(Boolean)
        return {
          ...node,
          data: { ...node.data, problem: nodeProblems.get(node.id), onErrorOnly: errorOnly.has(node.id) },
          ariaLabel: flags.length > 0 ? `${label}. ${flags.join('. ')}` : label,
        }
      }),
    [errorOnly, nodeProblems, nodes, observing, t],
  )
  const a11yEdges = useMemo(() => {
    const nodeLabels = new Map(nodes.map(node => [
      node.id,
      node.data.label?.trim() || getNodeLabel(node.data.type),
    ]))
    return edges.map(edge => ({
      ...edge,
      ariaLabel: t('canvas.edgeAria', {
        source: nodeLabels.get(edge.source) ?? edge.source,
        target: nodeLabels.get(edge.target) ?? edge.target,
      }),
    }))
  }, [edges, nodes, t])
  const ariaLabelConfig = useMemo<Partial<AriaLabelConfig>>(() => {
    // The zoom/fit controls are localized in BOTH modes — otherwise the
    // authoring canvas keeps React Flow's built-in English strings in the
    // Spanish UI. Only the read-only node/edge descriptions are
    // observe-specific.
    const config: Partial<AriaLabelConfig> = {
      'controls.ariaLabel': t('canvas.runMap'),
      'controls.zoomIn.ariaLabel': t('canvas.a11y.zoomIn'),
      'controls.zoomOut.ariaLabel': t('canvas.a11y.zoomOut'),
      'controls.fitView.ariaLabel': t('canvas.a11y.fitView'),
    }
    if (observing) {
      const readOnlyInstructions = t('canvas.readOnly')
      config['node.a11yDescription.default'] = readOnlyInstructions
      config['node.a11yDescription.keyboardDisabled'] = readOnlyInstructions
      config['edge.a11yDescription.default'] = readOnlyInstructions
    }
    return config
  }, [observing, t])
  // Confirm before a node is removed (Delete/Backspace or the toolbar) — a
  // mis-keyed delete can otherwise drop a configured step silently. Edge-only
  // deletions skip the prompt: re-drawing a connection is cheap and reversible.
  const onBeforeDelete = useCallback<OnBeforeDelete<WorkflowGraphNode, WorkflowGraphEdge>>(
    async ({ nodes: nodesToDelete }) => {
      if (!editing) return false
      if (nodesToDelete.length === 0) return true
      return confirmDialog({
        body: t('canvas.deleteConfirm', { count: nodesToDelete.length }),
        tone: 'danger',
      })
    },
    [confirmDialog, editing, t],
  )
  // Restore the saved viewport on mount (read once per workflow key); when none
  // exists we fall back to `fitView`. React Flow ignores `defaultViewport` while
  // `fitView` is set, so the two are mutually exclusive below.
  const restoredViewport = useMemo(
    () => (viewportWorkflowId ? readCanvasViewport(viewportWorkflowId) : null),
    [viewportWorkflowId],
  )
  const latestViewportRef = useRef<Viewport | null>(restoredViewport)
  useEffect(() => {
    latestViewportRef.current = restoredViewport
  }, [restoredViewport, viewportWorkflowId])
  const handleMove = useCallback<OnMove>((_, viewport) => {
    latestViewportRef.current = viewport
  }, [])
  // Persist only deliberate operator pan/zoom — the automatic fitView / restore
  // fires `onMoveEnd` with a null event, which we skip so the stored viewport
  // always reflects a user gesture.
  const handleMoveEnd = useCallback<OnMoveEnd>(
    (event, viewport) => {
      latestViewportRef.current = viewport
      if (viewportWorkflowId && event !== null) writeCanvasViewport(viewportWorkflowId, viewport)
    },
    [viewportWorkflowId],
  )
  // React Flow's built-in Controls trigger viewport changes with a null source
  // event too, so the onMoveEnd guard above intentionally skips them along with
  // automatic fit/restore. Persist those explicit toolbar clicks via their
  // callbacks after React Flow has applied the new viewport.
  const persistCurrentViewport = useCallback(() => {
    if (!viewportWorkflowId || typeof window === 'undefined') return
    window.requestAnimationFrame(() => {
      const viewport = latestViewportRef.current
      if (viewport) writeCanvasViewport(viewportWorkflowId, viewport)
    })
  }, [viewportWorkflowId])
  const canvasErrorFallback = (
    <div className="canvas-error" role="alert">
      <strong>{t('canvas.error.title')}</strong>
      <p>{t('canvas.error.body')}</p>
      <Button variant="secondary" type="button"  onClick={() => window.location.reload()}>
        {t('canvas.error.reload')}
      </Button>
    </div>
  )

  return (
    <div
      ref={frameRef}
      className="canvas-frame"
      data-mode={mode}
      data-testid={observing ? 'run-observation-canvas' : 'workflow-canvas'}
      tabIndex={observing ? undefined : -1}
      aria-label={observing ? undefined : t('canvas.flowMapSummary')}
    >
      <div className="canvas-chrome">
        {notice}
        {!reviewing && <div className="canvas-toolbar" aria-label={t(observing ? 'canvas.runMap' : 'canvas.flowMapSummary')}>
          <div>
            <div className="section-kicker">{t(observing ? 'canvas.runMap' : 'canvas.flowMap')}</div>
            <strong>{t('canvas.steps', { count: nodes.length })}</strong>
          </div>
          <div className="canvas-toolbar__meta">
            {editing && (
              <div className="canvas-toolbar__history" role="group" aria-label={t('canvas.history.aria')}>
                <Button
                  size="sm"
               
               
                  disabled={!canUndo}
                  onClick={undoCanvas}
                  title={t('canvas.history.undo')}
                  aria-label={t('canvas.history.undo')}
                >
                  <Undo2 size={13} />
                </Button>
                <Button
                  size="sm"
               
               
                  disabled={!canRedo}
                  onClick={redoCanvas}
                  title={t('canvas.history.redo')}
                  aria-label={t('canvas.history.redo')}
                >
                  <Redo2 size={13} />
                </Button>
              </div>
            )}
            {summary}
            <span>{t('canvas.paths', { count: edges.length })}</span>
            <CanvasProblemsChip problems={problems} />
            {observing && <span className="we-pill" data-tone="info">{t('canvas.readOnly')}</span>}
          </div>
        </div>}
        {editing && onAddNode && <CanvasStepPicker onAddNode={onAddNode} />}
        {nodes.length > 0 && <CanvasProblemsBand problems={problems} />}
      </div>
      <div className="canvas-flow-surface" onDragOver={handleDragOver} onDrop={handleDrop}>
        <ErrorBoundary fallback={canvasErrorFallback} resetKey={viewportWorkflowId} logTag="canvas">
          <ReactFlow
            nodes={a11yNodes}
            edges={a11yEdges}
            nodeTypes={workflowNodeTypes}
            edgeTypes={workflowEdgeTypes}
            onNodesChange={onNodesChange}
            onEdgesChange={onEdgesChange}
            onConnect={onConnect}
            onNodeClick={onNodeClick}
            onEdgeClick={onEdgeClick}
            onBeforeDelete={onBeforeDelete}
            fitView={!restoredViewport}
            fitViewOptions={FIT_VIEW_OPTIONS}
            defaultViewport={restoredViewport ?? undefined}
            onMove={handleMove}
            onMoveEnd={handleMoveEnd}
            minZoom={minZoom}
            maxZoom={1.35}
            nodesDraggable={editing}
            nodesConnectable={editing}
            edgesReconnectable={editing}
            deleteKeyCode={editing ? ['Backspace', 'Delete'] : null}
            disableKeyboardA11y={!editing}
            ariaLabelConfig={ariaLabelConfig}
          >
            <Background color="var(--we-grid-strong)" gap={20} size={1.4} variant={BackgroundVariant.Dots} />
            <Controls
              showInteractive={!observing}
              onZoomIn={persistCurrentViewport}
              onZoomOut={persistCurrentViewport}
              onFitView={persistCurrentViewport}
            />
            {!observing && !reviewing && !compact && nodes.length >= MINIMAP_NODE_THRESHOLD && (
              <MiniMap
                className="workflow-minimap"
                ariaLabel={t('canvas.minimap')}
                pannable
                zoomable
                nodeColor="var(--we-primary)"
                nodeStrokeColor="var(--we-surface)"
                bgColor="var(--we-surface-overlay)"
                maskColor="var(--we-primary-ring)"
                maskStrokeColor="var(--we-primary)"
              />
            )}
          </ReactFlow>
        </ErrorBoundary>
      </div>
      {hasFooter && <div ref={footerRef} className="canvas-footer">{footer}</div>}
      {nodes.length === 0 && (
        // Teaching overlay for a blank canvas — pointer-events stay off the
        // backdrop so the palette/canvas underneath remain interactive.
        <div className="canvas-empty" data-testid="canvas-empty">
          <div className="canvas-empty__card">
            <strong>{t(observing ? 'canvas.runEmpty.title' : 'canvas.empty.title')}</strong>
            <p>{t(observing ? 'canvas.runEmpty.body' : 'canvas.empty.body')}</p>
            {editing && onOpenAiStudio && (
              <Button
                className="canvas-empty__action"
                variant="primary"
                onClick={onOpenAiStudio}
              >
                {t('canvas.empty.aiAction')}
              </Button>
            )}
          </div>
        </div>
      )}
    </div>
  )
})
