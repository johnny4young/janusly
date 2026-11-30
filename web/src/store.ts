/**
 * Zustand store — single global state for Janusly Studio.
 *
 * Holds the workflow being edited (nodes, edges), the active run (runId,
 * runNodes, events, paginated cursor + hasMore), tabs, toasts, and
 * Supabase session. Panel refreshes use resource-tag invalidation.
 *
 * Used by every component under `web/src/`. Lives in one file
 * intentionally; the project's small enough that splitting the store into
 * slices adds noise without value.
 *
 * Invariants:
 * - `bumpPlatformVersion()` is the cross-panel reactivity hook. Every
 *   server-mutating action (save, run start, terminal run, member
 *   invite/remove, DLQ replay) must call it so independent panels see the
 *   change. Calls within `BUMP_COALESCE_MS` (100ms) collapse to ONE
 *   subscriber notification via trailing-edge debounce — a chained
 *   mutation that fires N internal bumps still triggers one refresh
 *   wave across the matching subscribers.
 * - `mergeEvents(events)` deduplicates by id and re-sorts by `(createdAt,
 *   id)`. It's the path polling uses; `setEvents` is the hard-replace path
 *   that resets the cursor. Don't conflate the two.
 * - Pagination cursor + hasMore live alongside the events array so a
 *   "Load older events" button can fetch backwards without losing the
 *   already-loaded tail.
 */

import { create } from 'zustand'
import type { StreamStatus } from './lib/stream-status'
import type { Connection, OnEdgesChange, OnNodesChange } from '@xyflow/react'
import type { Session, User } from '@supabase/auth-js'
import type { ActiveTab, AiHealth, JsonObject, RunEvent, RunNode, RunSummary, WorkflowDefinition, WorkflowGraphEdge, WorkflowGraphNode } from './types'
import type { OnboardingState } from '@/lib/onboarding'
import type { SessionContext } from './identity-context'
import type { WorkflowSaveRequest } from './lib/api-types.generated'
import { getNodePreset } from './constants'
import { t } from './i18n/runtime'
import { isTerminalNodeStatus } from '@/lib/status'
import { workflowToGraph } from './canvas-projections'
import { PERSISTED_WORKSPACE_TABS } from './workspace-locations'
import { readRoute, writeRoute, type WorkspaceRoute } from '@/lib/route'
import { PLATFORM_TAG, invalidateTags, type ResourceTag } from '@/lib/query-cache'

/**
 * Build the config for an explicit step-kind change.
 *
 * The transition starts from the localized target preset, keeps only valid
 * runtime-wide retry/timeout controls, and drops source-kind fields. MCP calls
 * cap timeout at 120 seconds, so a larger source value cannot cross the seam.
 */
function getNodeTypeChangeConfig(type: string, previous: JsonObject): JsonObject {
  const next = getNodePreset(type)
  const retry = sanitizeRetryPolicy(previous.retry)
  if (retry) next.retry = retry

  const timeoutMs = previous.timeoutMs
  if (
    typeof timeoutMs === 'number'
    && Number.isFinite(timeoutMs)
    && Number.isInteger(timeoutMs)
    && timeoutMs > 0
    && (type !== 'mcp_tool' || timeoutMs <= 120_000)
  ) next.timeoutMs = timeoutMs

  return next
}

/** Copy only the closed, runtime-supported subset of a serialized retry policy. */
function sanitizeRetryPolicy(value: unknown): JsonObject | null {
  if (value === null || typeof value !== 'object' || Array.isArray(value)) return null
  const source = value as Record<string, unknown>
  const supported = new Set(['maxAttempts', 'delayMs', 'maxDelayMs', 'backoff', 'jitter', 'retryOn', 'ignoreOn'])
  if (Object.keys(source).some(key => !supported.has(key))) return null
  if (
    typeof source.maxAttempts !== 'number'
    || !Number.isInteger(source.maxAttempts)
    || source.maxAttempts < 1
    || source.maxAttempts > 10
  ) return null
  const retry: JsonObject = { maxAttempts: source.maxAttempts }

  for (const [key, maximum] of [['delayMs', 600_000], ['maxDelayMs', 3_600_000]] as const) {
    const candidate = source[key]
    if (candidate === undefined) continue
    if (typeof candidate !== 'number' || !Number.isFinite(candidate) || !Number.isInteger(candidate) || candidate < 1 || candidate > maximum) return null
    retry[key] = candidate
  }
  if (source.backoff !== undefined) {
    if (source.backoff !== 'fixed' && source.backoff !== 'exponential') return null
    retry.backoff = source.backoff
  }
  if (source.jitter !== undefined) {
    if (typeof source.jitter !== 'boolean') return null
    retry.jitter = source.jitter
  }
  for (const key of ['retryOn', 'ignoreOn'] as const) {
    const candidate = source[key]
    if (candidate === undefined) continue
    if (
      !Array.isArray(candidate)
      || candidate.length > 20
      || !candidate.every(entry => typeof entry === 'string' && entry.length > 0 && entry.trim() === entry && [...entry].length <= 64)
      || new Set(candidate).size !== candidate.length
    ) return null
    retry[key] = [...candidate]
  }

  return retry
}

/**
 * React Flow's change-appliers, registered lazily by `CanvasWorkspace` when
 * the editor canvas chunk first loads. They live in the deferred
 * `@xyflow/react` chunk, so importing them statically here would drag the
 * (heavy) React Flow renderer back onto the boot path. The canvas must be
 * mounted before any node-drag / edge-connect can fire a reducer, so
 * `flowOps` is always populated by the time the three change reducers run;
 * the `return state` guard is a defensive no-op for the impossible
 * "change before canvas mount" case.
 */
type FlowOps = {
  applyNodeChanges: (
    changes: Parameters<OnNodesChange<WorkflowGraphNode>>[0],
    nodes: WorkflowGraphNode[],
  ) => WorkflowGraphNode[]
  applyEdgeChanges: (
    changes: Parameters<OnEdgesChange<WorkflowGraphEdge>>[0],
    edges: WorkflowGraphEdge[],
  ) => WorkflowGraphEdge[]
  addEdge: (edge: Connection | WorkflowGraphEdge, edges: WorkflowGraphEdge[]) => WorkflowGraphEdge[]
}
let flowOps: FlowOps | null = null
export function registerFlowOps(ops: FlowOps): void {
  flowOps = ops
}

type NodePlacementResolver = () => { x: number; y: number } | null
let nodePlacementResolver: NodePlacementResolver | null = null

/** Register a lazy-canvas placement resolver without importing React Flow here. */
export function registerNodePlacementResolver(resolver: NodePlacementResolver): () => void {
  nodePlacementResolver = resolver
  return () => {
    if (nodePlacementResolver === resolver) nodePlacementResolver = null
  }
}

type NewestSavedVersion = { workflowId: string; version: number }

function newerSaved(known: NewestSavedVersion | null, workflowId: string, version: number | undefined): NewestSavedVersion | null {
  if (version === undefined) return known
  return known?.workflowId === workflowId && known.version >= version ? known : { workflowId, version }
}
/**
 * How the active run's timeline is being kept fresh:
 * - `'idle'`   — no active run, or not yet started.
 * - `'sse'`    — the live SSE stream is connected (the "Live" pill is green).
 * - `'polling'`— SSE is unavailable/blocked; the 1.5s `/status` poll is the
 *                fallback updater (the pill shows amber "Polling").
 */
type StreamTransport = 'idle' | 'sse' | 'polling'
type ToastTone = 'success' | 'error' | 'info'
type ToastAction = { label: string; onClick: () => void }
type Toast = { id: string; message: string; tone: ToastTone; action?: ToastAction }
type BudgetBlockedEnvelope = {
  monthlyUsdSpent?: number
  monthlyUsdLimit?: number | null
  resolvedScope?: 'org' | 'workflow' | null
  exceededAt?: 'org' | 'workflow' | null
  policy?: 'warn' | 'block'
}

export type WorkflowVersionIdentity = {
  id: string
  version: number
}

/** The write paths a canvas save may name; the server sets MCP and rollback itself. */
export type VersionSaveSource = NonNullable<WorkflowSaveRequest['source']>

type WorkflowStore = {
  session: Session | null
  user: User | null
  userId: string | null
  orgId: string | null
  authReady: boolean
  identityContext: SessionContext | null
  identityReady: boolean
  aiHealth: AiHealth | null
  setAiHealth: (aiHealth: AiHealth | null) => void

  currentWorkflowId: string
  currentWorkflowName: string
  /**
   * Whether the current workflow exists server-side. False for the initial
   * blank draft and after `newWorkflow()`; true once loaded from the server
   * or successfully saved. Health/metadata lookups skip unsaved drafts so a
   * never-saved workflow doesn't 404 the health/metadata endpoints on load.
   */
  currentWorkflowSaved: boolean
  /** Exact immutable source currently loaded/saved in the canvas. It remains
   * visible while editing, but run start binds it only while workflowDirty is
   * false. Null means a template/proposal/ad-hoc document with no exact source. */
  currentWorkflowVersion: WorkflowVersionIdentity | null
  /** The newest saved version known for a workflow, so Save can name the one it makes. */
  newestSavedVersion: NewestSavedVersion | null
  /** How the unsaved canvas was made, recorded on its next saved version. */
  currentWorkflowSaveSource: VersionSaveSource
  /** The hydration that set the save source, so a late save receipt clears only its own. */
  currentWorkflowSaveSourceRevision: number
  /**
   * Whether the canvas holds semantic edits not yet persisted as a workflow
   * version. False for the untouched blank draft and after hydrate/new/save;
   * true after any persisted node/edge/config/name/layout mutation. Drives the unsaved-work guards
   * (confirm-before-replace, beforeunload) and the local draft autosave.
   */
  workflowDirty: boolean
  /** A read-only view covers the author canvas, so its keyboard edits must stay off. */
  canvasCovered: boolean
  setCanvasCovered: (covered: boolean) => void
  /** Monotonic semantic-workflow revision. Canvas position/selection changes
   * never increment it; authoring checks use it to invalidate stale findings. */
  workflowRevision: number
  /** Undo/redo snapshots of the canvas graph (semantic mutations only —
   *  position drags fold into the next semantic snapshot). */
  historyPast: Array<{ nodes: WorkflowGraphNode[]; edges: WorkflowGraphEdge[] }>
  historyFuture: Array<{ nodes: WorkflowGraphNode[]; edges: WorkflowGraphEdge[] }>
  undoCanvas: () => void
  redoCanvas: () => void
  /** Declared input shape — surfaced in the Inspector + validated at run start. */
  currentWorkflowInputs: WorkflowDefinition['inputs']
  /** Declared output projection map — engine renders templates at terminal status. */
  currentWorkflowOutputs: WorkflowDefinition['outputs']
  /** Opt-in strict handling for unresolved node-config templates. */
  currentWorkflowTemplatePolicy: WorkflowDefinition['templatePolicy']
  /** Workflow metadata and recovery policy must survive hydrate → edit → save. */
  currentWorkflowMetadata: WorkflowDefinition['metadata']
  currentWorkflowRecovery: WorkflowDefinition['recovery']
  nodes: WorkflowGraphNode[]
  edges: WorkflowGraphEdge[]
  selectedNodeId: string | null
  selectedEdgeId: string | null

  runId: string | null
  /** Monotonic ownership generation for async run requests. Any identity,
   *  workflow, or active-run transition increments it atomically with the
   *  associated reset so late responses can fail closed. */
  runTransitionGeneration: number
  /** Full detail for the selected run. Unlike `/runs`, this preserves the
   *  immutable input snapshot used by the observation canvas. */
  runDetail: RunSummary | null
  runNodes: RunNode[]
  events: RunEvent[]
  eventsCursor: string | null
  eventsHasMore: boolean
  activeTab: ActiveTab
  /** Contextual Recovery Case selection. Cleared on identity changes and not persisted across reloads. */
  activeRecoveryCaseId: string | null
  streamStatus: StreamStatus
  streamTransport: StreamTransport
  toasts: Toast[]
  /** Most recent HTTP 402 budget-block envelope from any /ai/* route. The
   *  AI Studio top-of-canvas BudgetBlockedBanner reads this slot; the
   *  api() wrapper sets it on every 402; clearBudgetBlocked() unsets. */
  budgetBlocked: BudgetBlockedEnvelope | null
  /** Latest "first recovered run" onboarding snapshot. The contextual
   *  OnboardingBanner self-fetches `/onboarding` on mount + resource invalidation
   *  and stores the result here; renders only while `status === 'active'`. */
  onboarding: OnboardingState | null
  /** Session-only Recovery Center walkthrough dismissal. Fresh workspaces do
   *  not persist this preference until they have real terminal history. */
  recoveryIntroDismissedThisSession: boolean

  setAuth: (payload: { session: Session | null; user: User | null; userId: string | null; orgId: string | null }) => void
  clearAuth: () => void
  setAuthReady: (ready: boolean) => void
  setIdentityContext: (context: SessionContext | null) => void
  setIdentityPending: () => void
  dismissRecoveryIntroThisSession: () => void

  addNode: (type: string, position?: { x: number; y: number }) => void
  duplicateNode: (nodeId: string) => void
  hydrateWorkflow: (
    workflow: WorkflowDefinition,
    options?: { saved?: boolean; dirty?: boolean; version?: WorkflowVersionIdentity | null; saveSource?: VersionSaveSource },
  ) => void
  /** Set the localized starter name once React mounts after i18n bootstrap. */
  initializeWorkflowName: (name: string) => void
  getWorkflowJson: () => WorkflowDefinition
  newWorkflow: () => void
  /** Mark the current workflow as persisted server-side (after a successful save). */
  markWorkflowSaved: (version?: WorkflowVersionIdentity) => void
  /** Record a saved version read from the server; only a newer one replaces what is known. */
  noteSavedVersion: (workflowId: string, version: number) => void
  setWorkflowName: (name: string) => void
  setNodes: (nodes: WorkflowGraphNode[]) => void
  setEdges: (edges: WorkflowGraphEdge[]) => void
  onNodesChange: OnNodesChange<WorkflowGraphNode>
  onEdgesChange: OnEdgesChange<WorkflowGraphEdge>
  connect: (connection: Connection) => void
  selectNode: (id: string | null) => void
  selectEdge: (id: string | null) => void
  updateSelectedNodeConfig: (config: JsonObject) => void
  updateSelectedNodeType: (type: string) => void
  updateNodeLabel: (nodeId: string, label: string) => void
  updateWorkflowInputs: (inputs: WorkflowDefinition['inputs']) => void
  updateWorkflowOutputs: (outputs: WorkflowDefinition['outputs']) => void
  updateWorkflowTemplatePolicy: (policy: WorkflowDefinition['templatePolicy']) => void
  updateEdgeCondition: (id: string, condition: string | null) => void
  updateEdgeOnError: (id: string, onError: boolean) => void

  setRunId: (id: string | null) => void
  setRunDetail: (run: RunSummary | null) => void
  patchRunDetail: (runId: string, patch: Partial<RunSummary>) => void
  setRunNodes: (nodes: RunNode[], basis?: readonly RunNode[]) => void
  mergeRunNode: (node: RunNode) => void
  addEvents: (events: RunEvent[]) => void
  setEvents: (events: RunEvent[]) => void
  setEventsPagination: (cursor: string | null, hasMore: boolean) => void
  setActiveTab: (tab: ActiveTab) => void
  openRecoveryCase: (caseId: string) => void
  /** Adopt a route the browser navigated to, without writing it back. */
  applyRoute: (route: WorkspaceRoute) => void
  setStreamStatus: (status: StreamStatus) => void
  setStreamTransport: (transport: StreamTransport) => void
  resetRun: () => void
  addToast: (message: string, tone?: ToastTone, action?: ToastAction) => void
  removeToast: (id: string) => void
  setBudgetBlocked: (envelope: BudgetBlockedEnvelope | null) => void
  clearBudgetBlocked: () => void
  setOnboarding: (state: OnboardingState | null) => void
  /** Tell panels their data changed. With `tags`, only panels subscribed to
   *  one of them refetch; without, every panel does. */
  bumpPlatformVersion: (tags?: readonly ResourceTag[]) => void
}

/**
 * Trailing-edge debounce window for `bumpPlatformVersion()`. Bumps
 * arriving within this window reset the timer, collapsing chained mutations
 * into a single resource invalidation wave without updating the store.
 */
const BUMP_COALESCE_MS = 100
let pendingBumpTimer: ReturnType<typeof setTimeout> | null = null
const pendingBumpTags = new Set<ResourceTag>()

// Toast auto-dismiss windows. Errors stay ~2x longer because they typically
// carry an action the reader must take before the toast disappears.
const TOAST_TTL_DEFAULT_MS = 3500
const TOAST_TTL_ERROR_MS = 6000

// Persist the operator's last internal location so a refresh restores both its
// global destination and contextual section. Values from the former top-level
// navigation remain valid and are projected into the new four-destination shell.
const ACTIVE_TAB_KEY = 'janusly:activeTab'
function readStoredActiveTab(): ActiveTab {
  try {
    const raw = window.localStorage.getItem(ACTIVE_TAB_KEY)
    return raw && (PERSISTED_WORKSPACE_TABS as readonly string[]).includes(raw)
      ? (raw as ActiveTab)
      : 'home'
  } catch {
    return 'home'
  }
}
function persistActiveTab(tab: ActiveTab): void {
  try {
    window.localStorage.setItem(ACTIVE_TAB_KEY, tab)
  } catch {
    // localStorage may be unavailable (Safari private mode); ignore.
  }
}

const initialWorkflowId = `workflow_${crypto.randomUUID().slice(0, 8)}`

function clearedRunProjection(runTransitionGeneration: number) {
  return {
    runId: null,
    runTransitionGeneration: runTransitionGeneration + 1,
    runDetail: null,
    runNodes: [],
    events: [],
    eventsCursor: null,
    eventsHasMore: false,
    streamStatus: 'idle' as const,
    streamTransport: 'idle' as const,
  }
}

/** One canonical blank editor projection for new, signed-out, and switched workspaces. */
function clearedWorkflowProjection(workflowRevision: number) {
  return {
    currentWorkflowId: `workflow_${crypto.randomUUID().slice(0, 8)}`,
    currentWorkflowName: t('workflow.defaultName'),
    currentWorkflowSaved: false,
    currentWorkflowVersion: null,
    newestSavedVersion: null,
    currentWorkflowSaveSource: 'editor' as const,
    currentWorkflowSaveSourceRevision: workflowRevision + 1,
    workflowDirty: false,
    workflowRevision: workflowRevision + 1,
    historyPast: [],
    historyFuture: [],
    currentWorkflowInputs: undefined,
    currentWorkflowOutputs: undefined,
    currentWorkflowTemplatePolicy: undefined,
    currentWorkflowMetadata: undefined,
    currentWorkflowRecovery: undefined,
    nodes: [],
    edges: [],
    selectedNodeId: null,
    selectedEdgeId: null,
  }
}

function graphToWorkflow(
  id: string,
  name: string,
  nodes: WorkflowGraphNode[],
  edges: WorkflowGraphEdge[],
  inputs: WorkflowDefinition['inputs'],
  outputs: WorkflowDefinition['outputs'],
  templatePolicy: WorkflowDefinition['templatePolicy'],
  metadata: WorkflowDefinition['metadata'],
  recovery: WorkflowDefinition['recovery'],
): WorkflowDefinition {
  return {
    id,
    name,
    nodes: nodes.map((node) => ({
      id: node.id,
      type: node.data.type,
      ...(node.data.label.trim() ? { label: node.data.label.trim() } : {}),
      config: node.data.config ?? {},
    })),
    edges: edges.map((edge) => ({
      ...(edge.data?.contractId ? { id: edge.data.contractId } : {}),
      from: edge.source,
      to: edge.target,
      condition: edge.data?.condition || undefined,
      ...(edge.data?.onError ? { onError: true } : {}),
    })),
    ...(inputs ? { inputs } : {}),
    ...(outputs ? { outputs } : {}),
    ...(templatePolicy ? { templatePolicy } : {}),
    ...(metadata ? { metadata } : {}),
    ...(recovery ? { recovery } : {}),
    ui: {
      positions: Object.fromEntries(nodes
        .filter(node => Number.isFinite(node.position.x) && Number.isFinite(node.position.y))
        .map(node => [node.id, { x: node.position.x, y: node.position.y }])),
    },
  }
}

// Structural equality for the two poll-refreshed collections. Cheap fields
// first; the JSON payloads are compared serialized only when everything else
// matched, which is the common "nothing changed" tick.
function sameJson(a: unknown, b: unknown): boolean {
  if (a === b) return true
  if (a == null || b == null) return false
  try {
    return JSON.stringify(a) === JSON.stringify(b)
  } catch {
    return false
  }
}

function sameRunNode(a: RunNode, b: RunNode): boolean {
  return a === b || (
    a.nodeId === b.nodeId
    && a.status === b.status
    && (a.attempts ?? null) === (b.attempts ?? null)
    && (a.startedAt ?? null) === (b.startedAt ?? null)
    && (a.finishedAt ?? null) === (b.finishedAt ?? null)
    && sameJson(a.stateJson ?? null, b.stateJson ?? null)
    && sameJson(a.errorJson ?? null, b.errorJson ?? null)
  )
}

function sameRunNodes(previous: RunNode[], next: RunNode[]): boolean {
  return previous.length === next.length && previous.every((node, index) => sameRunNode(node, next[index]))
}

function sameRunEvent(a: RunEvent, b: RunEvent): boolean {
  return a === b || (
    a.id === b.id
    && a.type === b.type
    && (a.nodeId ?? null) === (b.nodeId ?? null)
    && (a.createdAt ?? null) === (b.createdAt ?? null)
    && sameJson(a.payload ?? null, b.payload ?? null)
  )
}

export const useWorkflowStore = create<WorkflowStore>((set, get) => ({
  session: null,
  user: null,
  userId: null,
  orgId: null,
  authReady: false,
  identityContext: null,
  identityReady: false,
  aiHealth: null,

  currentWorkflowId: initialWorkflowId,
  // `main.tsx` starts downloading App in parallel with the locale catalog, so
  // module evaluation can precede catalog initialization. App fills this
  // sentinel before paint; never translate during store module evaluation.
  currentWorkflowName: '',
  currentWorkflowSaved: false,
  currentWorkflowVersion: null,
  newestSavedVersion: null,
  currentWorkflowSaveSource: 'editor',
  currentWorkflowSaveSourceRevision: 0,
  workflowDirty: false,
  canvasCovered: false,
  setCanvasCovered: (covered) => set({ canvasCovered: covered }),
  workflowRevision: 0,
  historyPast: [],
  historyFuture: [],
  currentWorkflowInputs: undefined,
  currentWorkflowOutputs: undefined,
  currentWorkflowTemplatePolicy: undefined,
  currentWorkflowMetadata: undefined,
  currentWorkflowRecovery: undefined,
  nodes: [],
  edges: [],
  selectedNodeId: null,
  selectedEdgeId: null,
  runId: null,
  runTransitionGeneration: 0,
  runDetail: null,
  runNodes: [],
  events: [],
  eventsCursor: null,
  eventsHasMore: false,
  // The Recovery Center is the authenticated landing page (the operator's most
  // frequent job is triaging failed runs / pending approvals / cluster
  // recovery). When the operator has navigated elsewhere, the last tab is
  // restored from localStorage so a refresh doesn't drop them back to Home.
  activeTab: readRoute()?.tab ?? readStoredActiveTab(),
  activeRecoveryCaseId: readRoute()?.recoveryCaseId ?? null,
  streamStatus: 'idle',
  streamTransport: 'idle',
  toasts: [],
  budgetBlocked: null,
  onboarding: null,
  recoveryIntroDismissedThisSession: false,

  setAuth: ({ session, user, userId, orgId }) => set((state) => ({
    session,
    user,
    userId,
    orgId,
    authReady: true,
    ...(state.userId !== userId || state.orgId !== orgId
      ? {
          identityContext: null,
          identityReady: false,
          aiHealth: null,
          toasts: [],
          activeRecoveryCaseId: null,
          activeTab: state.activeTab === 'recoveryCase' ? 'home' : state.activeTab,
          // Canvas state is tenant data. Carrying it across an identity or
          // workspace switch can both display stale content and let the draft
          // autosave persist org A's prompts/URLs under org B's storage key.
          ...clearedWorkflowProjection(state.workflowRevision),
          ...clearedRunProjection(state.runTransitionGeneration),
          recoveryIntroDismissedThisSession: false,
        }
      : {}),
  })),
  clearAuth: () => set((state) => ({
    session: null,
    user: null,
    userId: null,
    orgId: null,
    authReady: true,
    identityContext: null,
    identityReady: true,
    aiHealth: null,
    // Notifications belong to the departing identity/workspace. Keeping them
    // after logout can disclose stale operational details to the next user.
    toasts: [],
    activeRecoveryCaseId: null,
    activeTab: state.activeTab === 'recoveryCase' ? 'home' : state.activeTab,
    recoveryIntroDismissedThisSession: false,
    ...clearedWorkflowProjection(state.workflowRevision),
    ...clearedRunProjection(state.runTransitionGeneration),
  })),
  setAuthReady: (authReady) => set({ authReady }),
  setAiHealth: (aiHealth) => set({ aiHealth }),
  setIdentityContext: (identityContext) => set({ identityContext, identityReady: true }),
  setIdentityPending: () => set({ identityReady: false }),
  dismissRecoveryIntroThisSession: () => set({ recoveryIntroDismissedThisSession: true }),

  addNode: (type, position) => {
    const id = crypto.randomUUID().slice(0, 8)
    set((state) => ({
      workflowDirty: true,
      workflowRevision: state.workflowRevision + 1,
      selectedNodeId: id,
      selectedEdgeId: null,
      nodes: state.nodes.concat({
        id,
        position: position ?? nodePlacementResolver?.() ?? { x: 120 + state.nodes.length * 80, y: 120 + state.nodes.length * 40 },
        // Leave `data.label` empty so the canvas component resolves the
        // human label via `getNodeLabel(type)` at render time.
        data: { label: '', type, config: getNodePreset(type) },
      })
    }))
  },

  duplicateNode: (nodeId) => {
    const id = crypto.randomUUID().slice(0, 8)
    set((state) => {
      const source = state.nodes.find((node) => node.id === nodeId)
      if (!source) return state
      return {
        workflowDirty: true,
        workflowRevision: state.workflowRevision + 1,
        selectedNodeId: id,
        selectedEdgeId: null,
        nodes: state.nodes.concat({
          id,
          type: source.type,
          position: { x: source.position.x + 32, y: source.position.y + 32 },
          data: {
            ...source.data,
            config: structuredClone(source.data.config),
          },
        }),
      }
    })
  },

  hydrateWorkflow: (workflow, options) => {
    const saved = options?.saved ?? true
    const dirty = options?.dirty ?? false
    const graph = workflowToGraph(workflow)
    set((state) => ({
      currentWorkflowId: workflow.id ?? 'ui-test',
      currentWorkflowName: workflow.name ?? workflow.id ?? (t('workflow.defaultName')),
      currentWorkflowSaved: saved,
      currentWorkflowVersion: options?.version ?? null,
      newestSavedVersion: newerSaved(state.newestSavedVersion, workflow.id ?? 'ui-test', options?.version?.version),
      currentWorkflowSaveSource: options?.saveSource ?? 'editor',
      currentWorkflowSaveSourceRevision: state.workflowRevision + 1,
      workflowDirty: dirty,
      currentWorkflowInputs: workflow.inputs,
      currentWorkflowOutputs: workflow.outputs,
      currentWorkflowTemplatePolicy: workflow.templatePolicy,
      currentWorkflowMetadata: workflow.metadata ? structuredClone(workflow.metadata) : undefined,
      currentWorkflowRecovery: workflow.recovery ? structuredClone(workflow.recovery) : undefined,
      nodes: graph.nodes,
      edges: graph.edges,
      selectedNodeId: null,
      selectedEdgeId: null,
      historyPast: [],
      historyFuture: [],
      ...clearedRunProjection(state.runTransitionGeneration),
      workflowRevision: state.workflowRevision + 1,
    }))
  },

  initializeWorkflowName: (name) => set((state) => (
    state.currentWorkflowName.length === 0 ? { currentWorkflowName: name } : state
  )),

  markWorkflowSaved: (version) => set((state) => ({
    currentWorkflowSaved: true,
    workflowDirty: false,
    currentWorkflowVersion: version ?? state.currentWorkflowVersion,
    newestSavedVersion: newerSaved(state.newestSavedVersion, state.currentWorkflowId, version?.version),
    currentWorkflowSaveSource: 'editor',
  })),

  noteSavedVersion: (workflowId, version) => set((state) => {
    const next = newerSaved(state.newestSavedVersion, workflowId, version)
    return next === state.newestSavedVersion ? state : { newestSavedVersion: next }
  }),

  getWorkflowJson: () => {
    const state = get()
    return graphToWorkflow(
      state.currentWorkflowId,
      state.currentWorkflowName,
      state.nodes,
      state.edges,
      state.currentWorkflowInputs,
      state.currentWorkflowOutputs,
      state.currentWorkflowTemplatePolicy,
      state.currentWorkflowMetadata,
      state.currentWorkflowRecovery,
    )
  },

  newWorkflow: () => {
    set((state) => ({
      ...clearedWorkflowProjection(state.workflowRevision),
      ...clearedRunProjection(state.runTransitionGeneration),
      activeTab: 'inspector',
    }))
  },

  setWorkflowName: (currentWorkflowName) => set((state) => ({ currentWorkflowName, workflowDirty: true, workflowRevision: state.workflowRevision + 1 })),
  setNodes: (nodes) => set((state) => ({ nodes, workflowDirty: true, workflowRevision: state.workflowRevision + 1 })),
  setEdges: (edges) => set((state) => ({ edges, workflowDirty: true, workflowRevision: state.workflowRevision + 1 })),
  // A completed position change is persisted and marks the draft dirty, but it
  // does not invalidate semantic readiness/AI findings. Removal does both.
  onNodesChange: (changes) => set((state) => (flowOps
    ? {
        nodes: flowOps.applyNodeChanges(changes, state.nodes),
        ...(changes.some((c) => c.type === 'remove')
          ? { workflowDirty: true, workflowRevision: state.workflowRevision + 1 }
          : changes.some((c) => c.type === 'position' && c.dragging !== true)
            ? { workflowDirty: true }
          : {}),
      }
    : state)),
  onEdgesChange: (changes) => set((state) => (flowOps
    ? {
        edges: flowOps.applyEdgeChanges(changes, state.edges),
        ...(changes.some((c) => c.type === 'remove')
          ? { workflowDirty: true, workflowRevision: state.workflowRevision + 1 }
          : {}),
      }
    : state)),
  connect: (connection) => set((state) => (flowOps
    ? {
        edges: flowOps.addEdge({ ...connection, data: {} }, state.edges),
        workflowDirty: true,
        workflowRevision: state.workflowRevision + 1,
      }
    : state)),

  selectNode: (id) => set({ selectedNodeId: id, selectedEdgeId: null }),
  selectEdge: (id) => set({ selectedEdgeId: id, selectedNodeId: null }),

  updateSelectedNodeConfig: (config) => {
    const selectedNodeId = get().selectedNodeId
    if (!selectedNodeId) return
    set((state) => ({
      workflowDirty: true,
      workflowRevision: state.workflowRevision + 1,
      nodes: state.nodes.map((node) => node.id === selectedNodeId ? { ...node, data: { ...node.data, config } } : node)
    }))
  },

  updateSelectedNodeType: (type) => {
    const selectedNodeId = get().selectedNodeId
    if (!selectedNodeId) return
    set((state) => {
      const selectedNode = state.nodes.find((node) => node.id === selectedNodeId)
      if (!selectedNode || selectedNode.data.type === type) return state
      return {
        workflowDirty: true,
        workflowRevision: state.workflowRevision + 1,
        nodes: state.nodes.map((node) => node.id === selectedNodeId
          ? { ...node, data: { ...node.data, type, config: getNodeTypeChangeConfig(type, node.data.config) } }
          : node),
      }
    })
  },

  updateNodeLabel: (nodeId, label) => {
    set((state) => {
      const targetNode = state.nodes.find(node => node.id === nodeId)
      if (!targetNode || targetNode.data.label === label) return state
      return {
        workflowDirty: true,
        workflowRevision: state.workflowRevision + 1,
        nodes: state.nodes.map(node => node.id === nodeId
          ? { ...node, data: { ...node.data, label } }
          : node),
      }
    })
  },

  updateWorkflowInputs: (currentWorkflowInputs) => set((state) => ({
    currentWorkflowInputs,
    workflowDirty: true,
    workflowRevision: state.workflowRevision + 1,
  })),

  updateWorkflowOutputs: (currentWorkflowOutputs) => set((state) => ({
    currentWorkflowOutputs,
    workflowDirty: true,
    workflowRevision: state.workflowRevision + 1,
  })),

  updateWorkflowTemplatePolicy: (currentWorkflowTemplatePolicy) => set((state) => ({
    currentWorkflowTemplatePolicy,
    workflowDirty: true,
    workflowRevision: state.workflowRevision + 1,
  })),

  updateEdgeCondition: (id, condition) => set((state) => ({
    workflowDirty: true,
    workflowRevision: state.workflowRevision + 1,
    edges: state.edges.map((edge) => edge.id === id
      ? {
          ...edge,
          label: condition ? 'condition' : undefined,
          animated: Boolean(condition),
          data: { ...edge.data, condition: condition ?? undefined },
        }
      : edge),
  })),

  // Undo/redo restore whole-graph snapshots. Restores touch the history
  // arrays inside the same set() that bumps workflowRevision — that is the
  // signal the capture subscriber uses to NOT re-capture the restore.
  undoCanvas: () => set((state) => {
    const previous = state.historyPast[state.historyPast.length - 1]
    if (!previous) return state
    return {
      historyPast: state.historyPast.slice(0, -1),
      historyFuture: [...state.historyFuture, { nodes: state.nodes, edges: state.edges }],
      nodes: previous.nodes,
      edges: previous.edges,
      selectedNodeId: null,
      selectedEdgeId: null,
      workflowDirty: true,
      workflowRevision: state.workflowRevision + 1,
    }
  }),

  redoCanvas: () => set((state) => {
    const next = state.historyFuture[state.historyFuture.length - 1]
    if (!next) return state
    return {
      historyFuture: state.historyFuture.slice(0, -1),
      historyPast: [...state.historyPast, { nodes: state.nodes, edges: state.edges }],
      nodes: next.nodes,
      edges: next.edges,
      selectedNodeId: null,
      selectedEdgeId: null,
      workflowDirty: true,
      workflowRevision: state.workflowRevision + 1,
    }
  }),

  // Flipping an edge to on-error clears its condition: the failure IS the
  // gate, and the server validator rejects the combination anyway.
  updateEdgeOnError: (id, onError) => set((state) => ({
    workflowDirty: true,
    workflowRevision: state.workflowRevision + 1,
    edges: state.edges.map((edge) => edge.id === id
      ? {
          ...edge,
          label: onError ? undefined : edge.label,
          animated: onError ? false : edge.animated,
          data: {
            ...edge.data,
            onError: onError || undefined,
            condition: onError ? undefined : edge.data?.condition,
          },
        }
      : edge),
  })),

  setRunId: (id) => set((state) => state.runId === id
    ? { runId: id }
    : { ...clearedRunProjection(state.runTransitionGeneration), runId: id }),
  setRunDetail: (runDetail) => set({ runDetail }),
  patchRunDetail: (runId, patch) => set((state) => (
    state.runId === runId && state.runDetail?.id === runId
      ? { runDetail: { ...state.runDetail, ...patch, id: runId } }
      : state
  )),
  setRunNodes: (nodes, basis) => set((state) => {
    // A snapshot describes the run when the server built it, which can predate
    // an SSE event applied while the request was in flight; with SSE connected
    // polling stops, so a rewound node would stick. A node that changed since
    // `basis` (the nodes the request was sent against) keeps its live status,
    // state and error but takes the snapshot's timing and attempts. Terminal
    // states never regress.
    if (nodes.length === 0) return { runNodes: nodes }
    const previous = new Map(state.runNodes.map((node) => [node.nodeId, node]))
    const requested = basis ? new Map(basis.map((node) => [node.nodeId, node])) : null
    const runNodes = nodes.map((node) => {
      const existing = previous.get(node.nodeId)
      if (!existing) return node
      if (requested && requested.get(node.nodeId) !== existing) {
        return { ...node, status: existing.status, stateJson: existing.stateJson, errorJson: existing.errorJson }
      }
      if (isTerminalNodeStatus(existing.status) && !isTerminalNodeStatus(node.status)) return existing
      return node
    })
    // Identical content keeps the previous array: the poll loop calls this
    // every 1.5s, and a fresh reference here re-renders the whole shell.
    if (sameRunNodes(state.runNodes, runNodes)) return {}
    return { runNodes }
  }),
  mergeRunNode: (incoming) => set((state) => {
    const index = state.runNodes.findIndex((node) => node.nodeId === incoming.nodeId)
    if (index === -1) return { runNodes: [...state.runNodes, incoming] }
    const runNodes = state.runNodes.map((node) => {
      if (node.nodeId !== incoming.nodeId) return node
      const next: RunNode = { ...node, status: incoming.status }
      if ('stateJson' in incoming) next.stateJson = incoming.stateJson ?? null
      if ('errorJson' in incoming) next.errorJson = incoming.errorJson ?? null
      return next
    })
    return { runNodes }
  }),
  setEvents: (events) => set({ events }),
  setEventsPagination: (eventsCursor, eventsHasMore) => set({ eventsCursor, eventsHasMore }),

  addEvents: (incoming) => set((state) => {
    const keyOf = (event: RunEvent) => event.id ?? `${event.type}:${event.nodeId}:${event.createdAt}`
    const merged = new Map(state.events.map((event) => [keyOf(event), event]))
    // Same rule as setRunNodes: a poll that brings nothing new must not
    // produce a new array, or every subscriber re-renders on the tick.
    let changed = false
    for (const event of incoming) {
      const key = keyOf(event)
      const existing = merged.get(key)
      if (existing && sameRunEvent(existing, event)) continue
      changed = true
      merged.set(key, event)
    }
    if (!changed) return {}
    const events = [...merged.values()].sort((a, b) => {
      const at = (a.createdAt ?? '').localeCompare(b.createdAt ?? '')
      if (at !== 0) return at
      return (a.id ?? '').localeCompare(b.id ?? '')
    })
    return { events }
  }),

  setActiveTab: (tab) => {
    persistActiveTab(tab)
    set({ activeTab: tab })
    // A richer route for the same tab (a focused failure, a day filter, an
    // Operations section) was written by the caller first; keep it.
    if (readRoute()?.tab !== tab) writeRoute({ tab })
  },
  openRecoveryCase: (caseId) => {
    set({ activeRecoveryCaseId: caseId, activeTab: 'recoveryCase' })
    writeRoute({ tab: 'recoveryCase', recoveryCaseId: caseId })
  },
  applyRoute: (route) => {
    if ((PERSISTED_WORKSPACE_TABS as readonly string[]).includes(route.tab)) persistActiveTab(route.tab)
    set(route.tab === 'recoveryCase' && route.recoveryCaseId
      ? { activeTab: route.tab, activeRecoveryCaseId: route.recoveryCaseId }
      : { activeTab: route.tab })
  },
  setStreamStatus: (streamStatus) => set({ streamStatus }),
  setStreamTransport: (streamTransport) => set({ streamTransport }),
  resetRun: () => set((state) => clearedRunProjection(state.runTransitionGeneration)),
  addToast: (message, tone = 'info', action) => {
    // Polling callers can emit the same failure every tick during an
    // outage; a visible duplicate adds noise without information, so an
    // identical (message, tone) refreshes nothing and is dropped.
    if (!action && get().toasts.some((toast) => toast.message === message && toast.tone === tone)) return
    const id = crypto.randomUUID()
    set((state) => ({ toasts: [...state.toasts, { id, message, tone, action }] }))
    // Errors need longer on screen than success/info: an error often asks the
    // reader to act (switch panel, fix a field) before it auto-dismisses. So
    // does a toast offering an action.
    setTimeout(() => get().removeToast(id), tone === 'error' || action ? TOAST_TTL_ERROR_MS : TOAST_TTL_DEFAULT_MS)
  },
  removeToast: (id) => set((state) => ({ toasts: state.toasts.filter((toast) => toast.id !== id) })),
  bumpPlatformVersion: (tags = [PLATFORM_TAG]) => {
    for (const tag of tags) pendingBumpTags.add(tag)
    if (pendingBumpTimer !== null) clearTimeout(pendingBumpTimer)
    pendingBumpTimer = setTimeout(() => {
      pendingBumpTimer = null
      const tagged = [...pendingBumpTags]
      pendingBumpTags.clear()
      invalidateTags(tagged)
    }, BUMP_COALESCE_MS)
  },
  setBudgetBlocked: (envelope) => set({ budgetBlocked: envelope }),
  clearBudgetBlocked: () => set({ budgetBlocked: null }),
  setOnboarding: (onboarding) => set({ onboarding }),
}))

/** Undo history depth cap — old snapshots fall off the far end. */
const CANVAS_HISTORY_CAP = 50

// Canvas history capture: every semantic mutation (workflowRevision bump)
// records the PRE-mutation graph. A set() that also touched the history
// arrays (undo/redo restores, hydrate/new resets) opts itself out —
// restores must not re-capture and workflow switches must not leak
// snapshots across documents.
useWorkflowStore.subscribe((state, previous) => {
  if (state.workflowRevision === previous.workflowRevision) return
  if (state.historyPast !== previous.historyPast || state.historyFuture !== previous.historyFuture) return
  // workflowRevision also invalidates readiness for metadata such as the
  // workflow name and typed I/O. Canvas history is intentionally narrower:
  // never add an undo level when the graph references did not change.
  if (state.nodes === previous.nodes && state.edges === previous.edges) return
  useWorkflowStore.setState({
    historyPast: [...previous.historyPast, { nodes: previous.nodes, edges: previous.edges }]
      .slice(-CANVAS_HISTORY_CAP),
    historyFuture: [],
  })
})

/**
 * Test-only: cancel any pending coalesced bump and reset the module
 * timer state. Tests using `vi.useFakeTimers()` call this in
 * `afterEach` so a previous case's queued bump doesn't fire into the
 * next one.
 *
 * @internal — not part of the public surface; production code never
 * imports this.
 */
export function __resetBumpCoalesceForTests(): void {
  if (pendingBumpTimer !== null) {
    clearTimeout(pendingBumpTimer)
    pendingBumpTimer = null
  }
  pendingBumpTags.clear()
}
