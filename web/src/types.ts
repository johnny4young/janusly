/**
 * Web-side type definitions consumed by the Zustand store, the React Flow
 * components, and the API call sites in `App.tsx`.
 *
 * Some types here mirror server-side schemas declared in `src/lib`
 * (the workflow contract) and the backend tool registry (the
 * `ToolSchema` shape). They are restated here as TypeScript types — not
 * Zod — so the browser bundle stays free of Zod runtime weight on every
 * page load. If the server-side shape changes, update both sides.
 *
 * Used by every React component in `web/src/**` and the store.
 */

import type { Edge, Node } from '@xyflow/react'
import type { ApiResponses, RecoveryActorKind, RecoveryArtifact, RecoveryCaseState, RecoveryCase as WireRecoveryCase, RunEvent as ApiRunEvent } from './lib/api-types.generated'
import type { WorkflowRecovery } from './lib/recovery-contract'
import type { AuthoringProblem } from './components/authoring-problems'
import type { RunMapNodeOverlay } from './run-map'

export type JsonObject = Record<string, unknown>
export type RunNode = {
  nodeId: string
  status: string
  stateJson?: JsonObject | null
  errorJson?: JsonObject | null
  /** Retry attempt count (defaults to 0 in the DB). Present on `/run` + `/status` rows and SSE. */
  attempts?: number | null
  /** ISO timestamps from the run_nodes row — used to render node duration. */
  startedAt?: string | null
  finishedAt?: string | null
}
/** Who wrote a run event; absent on events built before the server named them. */
export type RunEventActor = ApiRunEvent['actor']
export type RunEvent = { id: string; nodeId?: string | null; type: string; payload?: JsonObject | null; createdAt?: string | null; actor?: RunEventActor }
type WorkflowNodeData = {
  label: string
  type: string
  config: JsonObject
  status?: string
  hasValidationError?: boolean
  /** Every path into this step runs only when an earlier step fails. */
  onErrorOnly?: boolean
  /** One-line error of a failed step while observing a run. */
  errorSummary?: string | null
  onRecover?: () => void
  /** The step's worst authoring problem; projected for display, never persisted. */
  problem?: AuthoringProblem
  /** Time, cost, stuck and needs-you from the run map while a run is shown. */
  runMap?: RunMapNodeOverlay
  /** How an AI proposal drawn on the canvas would change this step. */
  proposalMark?: ProposalMark
}
type WorkflowEdgeData = {
  condition?: string
  onError?: boolean
  /** Optional persisted DAG edge id. React Flow may need a distinct local id
   *  when historical documents contain duplicate ids, so keep contract
   *  identity separate from the canvas identity. */
  contractId?: string
  proposalMark?: ProposalMark
}
export type ProposalMark = 'added' | 'changed' | 'removed'
export type ValidationIssue = { code: string; message: string; nodeId?: string; edgeId?: string }
export type ReadinessIssue = ValidationIssue & {
  severity: 'warn' | 'fail'
  suggestion?: string
}
export type ReadinessResult = {
  status: 'pass' | 'warn' | 'fail'
  issues: ReadinessIssue[]
}
export type AiReviewIssue = ValidationIssue & {
  severity: 'info' | 'warn' | 'fail'
  rationale: string
  suggestion: string
}
export type ReviewFindings = {
  status: 'pass' | 'warn' | 'fail'
  issues: AiReviewIssue[]
}
export type ToolInputFieldSchema = {
  name: string
  kind: ApiResponses['GET /tools'][number]['inputFields'][number]['kind']
  required: boolean
  options?: string[]
}

export type ToolSchema = {
  name: string
  description: string
  /** Stable slug (`slack.post` → `slack-post`) the client uses to look up `tools.<descriptionCode>.description` in the i18n catalog. Falls back to the literal `description` when no key exists. */
  descriptionCode?: string
  required?: string[]
  optional?: string[]
  inputExample?: Record<string, unknown>
  inputFields: ToolInputFieldSchema[]
  /** True when some valid invocations can mutate external state. */
  writeSide: boolean
}
export type Template = {
  id: string
  name: string
  description: string
  category: string
  /** Stable code (`<id>.name`) the client uses to look up `templates.<nameCode>` in the i18n catalog. Falls back to the literal `name` when no key exists. */
  nameCode?: string
  /** Stable code (`<id>.description`). Falls back to the literal `description`. */
  descriptionCode?: string
  /** Slugified category (`Human-in-the-loop` → `human-in-the-loop`). Falls back to the literal `category`. */
  categoryCode?: string
  workflow: WorkflowDefinition
}
export type Credential = {
  id: string
  name: string
  kind: string
  storage?: 'managed' | 'environment'
  metadata?: JsonObject
  expiresAt?: string | null
  createdBy?: string | null
  createdAt?: string | null
}

/** One required credential a solution pack declares (name + kind + purpose; never a secret value). */
export type PackRequiredCredential = { name: string; kind: string; purpose: string }
/** One required org-config key a solution pack declares. */
type PackRequiredOrgConfig = { key: string; purpose: string }
export type SolutionPackFailureMode =
  | 'credential_unavailable'
  | 'credential_expired'
  | 'ai_output_invalid'
  | 'rate_limited'
  | 'contract_drift'
  | 'upstream_unavailable'
  | 'worker_stalled'
export type SolutionPackRecoveryPath = 'direct_failure' | 'runtime_failure' | 'stalled_node_reaper'
type PackFailureFixture = {
  id: string
  label: string
  description: string
  failureMode: SolutionPackFailureMode
  recoveryPath: SolutionPackRecoveryPath
}
/** Catalog-safe projection of a solution pack returned by `GET /solution-packs`. */
export type SolutionPackPublic = {
  id: string
  name: string
  description: string
  category: string
  version: string
  assurance: {
    intentContract: boolean
    recoveryContractVersion: '' | '1' | '2'
    qualificationFixtureCount: number
  }
  requiredCredentials: PackRequiredCredential[]
  requiredOrgConfigs: PackRequiredOrgConfig[]
  nodeCount: number
  sampleCount: number
  failureCount: number
  samplePayloadIds: string[]
  failureFixtureIds: string[]
  failureFixtures: PackFailureFixture[]
}
/**
 * `status` / `pausedReason` are the workflow's OPERATIONAL state (`active`,
 * `paused_manual`, `paused_upstream_degraded`, `paused_circuit_breaker`) — distinct from
 * `lastRunStatus`, which is the outcome of its most recent run. A paused
 * workflow refuses new runs, so the list must say so.
 */
export type SavedWorkflow = { id: string; orgId: string; name: string; createdBy?: string | null; createdAt?: string | null; updatedAt?: string | null; lastRunStatus?: string | null; lastRunAt?: string | null; runCount?: number; bufferedTriggerCount?: number; openFailureCount?: number; currentVersion?: number; status?: string; pausedReason?: string | null; tags?: string[]; folder?: string | null; deletedAt?: string | null }
export type ValidationEvidenceLevel =
  | 'static'
  | 'writes_skipped'
  | 'provider_simulated'
  | 'live_canary'

export type RunSummary = {
  id: string
  orgId?: string
  /** Resolved owning workflow id from the bounded `/runs` projection. */
  workflowId?: string
  /** Captured workflow display name without the full run input snapshot. */
  workflowName?: string | null
  workflowVersionId?: string
  status: string
  /** True when the bounded run projection found at least one waiting node. */
  hasWaitingNodes?: boolean
  /** Business-outcome posture, independent from technical run status. */
  outcomeStatus?:
    | 'semantic_violation'
    | 'semantic_quarantined'
    | 'semantic_recovering'
    | 'semantic_recovered'
    | 'semantic_accepted_loss'
    | null
  semanticViolationCount?: number
  createdBy?: string | null
  createdAt?: string | null
  /** Full-precision keyset `before` value from the bounded `/runs` list. */
  cursor?: string | null
  /** Full run-start envelope. Present on `/run` and `/status`; omitted from the bounded `/runs` list. */
  inputJson?: JsonObject | null
  /** Correlation id shared by a subworkflow chain. Null on historical root runs that predate trace assignment. */
  traceId?: string | null
  /** Projected workflow output. Populated only when the run reached `succeeded` AND the workflow declared `outputs`. */
  outputJson?: JsonObject | null
  /**
   * Replay-mode tag. `null` (or absent) for production runs; `"validation"`
   * for sandbox runs created by the recovery dialog or the Replay Lab.
   * Drives whether the "Open in Lab" button surfaces (no nested labs).
   */
  replayMode?: string | null
  parentRunId?: string | null
  /** Strength of evidence produced by a validation run. */
  validationEvidenceLevel?: ValidationEvidenceLevel | null
}

export type RecoveryCase = {
  id: string
  orgId: string
  runId: string
  workflowId: string | null
  workflowVersionId: string
  source: 'semantic_violation'
  detectorId: string
  sourceNodeId: string
  detectorKind: 'expression' | 'schema'
  action: WireRecoveryCase['action']
  message: string
  detailsJson: unknown
  revision: number
  state: RecoveryCaseState
  createdBy: string | null
  createdAt: string
  updatedAt: string
  resolvedAt: string | null
}
export type RecoveryCaseArtifact = {
  id: string
  caseId: string
  kind: RecoveryArtifact['kind']
  payload: unknown
  sha256: string
  actorKind: RecoveryActorKind
  actorId: string | null
  createdAt: string
}
export type RecoveryCaseTransition = {
  id: string
  orgId: string
  caseId: string
  fromState: RecoveryCaseState
  toState: RecoveryCaseState
  actorKind: RecoveryActorKind
  actorId: string | null
  evidenceJson: unknown
  reason: string | null
  occurredAt: string
}
export type SemanticCaseResolution = {
  runId: string
  sourceNodeId: string
  decision: 'replace' | 'accept_loss'
  resumed: boolean
  resolvedCaseIds: string[]
}
export type OrgRole = 'viewer' | 'editor' | 'admin'
export type OrgMember = { id: string; orgId: string; userId: string; email?: string; role: string; isOwner: boolean; invitedBy?: string; createdAt?: string }
export type OrgInvitation = {
  id: string
  orgId: string
  email: string
  role: string
  status: string
  invitedBy?: string | null
  acceptedAt?: string | null
  createdAt?: string | null
}

export type McpTransport = 'stdio' | 'sse' | 'http'
export type McpConnectionStatus = 'pending' | 'active' | 'failed' | 'disabled'
type McpEnvRef = { kind: 'env'; name: string }
export type McpConnection = {
  id: string
  orgId: string
  alias: string
  transport: McpTransport
  command: string | null
  args: string[] | null
  url: string | null
  envRefs: Record<string, McpEnvRef>
  enabled: boolean
  status: McpConnectionStatus
  statusReason: string | null
  lastDiscoveryAt?: string | null
  toolCount?: number
  enabledToolCount?: number
  reviewRequiredCount?: number
  createdBy?: string | null
  createdAt?: string | null
  updatedAt?: string | null
}
export type McpToolDescriptor = {
  id: string
  connectionId: string
  name: string
  description: string | null
  inputSchema: Record<string, unknown> | null
  writeSide: boolean
  enabled: boolean
  /**
   * Admin opt-in flag controlling whether this descriptor's description
   * is surfaced to `/ai/generate-workflow`'s system prompt. Default
   * `false`; both this AND the parent connection's `exposeToAi` flag
   * must be `true` for the tool to appear in the LLM prompt.
   */
  exposeToAi: boolean
  /** Hash of the definition the server gave; null for a tool stored without one. */
  definitionSha256?: string | null
  /** The definition changed after an admin approved it, so the tool is off. */
  reviewRequired?: boolean
}

export type AiMode = 'ai' | 'fallback' | 'error'
export type AiAuthoringAction = 'generate' | 'explain' | 'review' | 'fix'
export type AiAuthoringActionRequest = {
  id: number
  action: AiAuthoringAction
  /** Optional bounded operator-visible intent prefill; never auto-submitted. */
  prompt?: string
}

/** Budget-driven reduction of Best-of-N candidates for one AI generation. */
export type AiCandidateBackoff = { from: number; to: number }

export type WorkflowIntentBrief = {
  version: '1' | string
  objective: string
  trigger: string
  inputs: string[]
  expectedOutcome: string
  externalEffects: string[]
  approvals: string[]
  failurePolicy: string
  examples: string[]
  language: 'en' | 'es'
}

export type WorkflowBriefCompilation = {
  brief: WorkflowIntentBrief
  clarifyingQuestions: string[]
  complete: boolean
  mode: 'deterministic'
}

export type WorkflowCapabilityBinding = {
  kind: string
  nodeId: string
  field: string
  requested?: string
  resolvedId?: string
  alternatives: string[]
  reason?: string
}

export type WorkflowBindingReport = {
  catalogVersion: string
  resolved: WorkflowCapabilityBinding[]
  missing: WorkflowCapabilityBinding[]
  complete: boolean
}

export type WorkflowProposalReadiness = {
  status: 'pass' | 'warn' | 'fail'
  issues: Array<{
    code: string
    severity: 'info' | 'warn' | 'fail'
    message: string
    nodeId?: string
    edgeId?: string
    suggestion?: string
  }>
}

export type WorkflowProposalResponse = {
  experienceDecision?: import('./lib/api-types.generated').WorkflowProposalResponse['experienceDecision']
  mode: AiMode
  aiError?: string
  providerGuarded?: boolean
  bonBackoff?: AiCandidateBackoff
  brief: WorkflowIntentBrief
  clarifyingQuestions: string[]
  bindings: WorkflowBindingReport
  proposal: {
    workflow: WorkflowDefinition
    intentContract: Record<string, string>
    recoveryContract: unknown
    qualification: { intent: boolean; recovery: boolean; semantic: boolean }
    assumptions: string[]
    risks: string[]
    readiness: WorkflowProposalReadiness
    diff: {
      nodesAdded: string[]
      nodesRemoved: string[]
      nodesChanged: string[]
      edgesBefore: number
      edgesAfter: number
    }
    authorityChange: import('./lib/api-types.generated').WorkflowAuthorityChange
    changes: import('./lib/api-types.generated').WorkflowProposalChanges
    applicable: boolean
  }
}

export type AuthoringCapabilityCatalog = import('./lib/api-types.generated').ApiResponse<'GET /authoring/capabilities'>

/** Result of the final, capability-aware proposal copy boundary. */
export type WorkflowProposalApplyOutcome =
  | { status: 'applied' | 'blocked' | 'cancelled' | 'canvas_changed' }
  | { status: 'catalog_changed'; catalog: AuthoringCapabilityCatalog }

/** Validate optional Best-of-N metadata before user-facing interpolation. */
export function parseAiCandidateBackoff(value: unknown): AiCandidateBackoff | undefined {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return undefined
  const { from, to } = value as Record<string, unknown>
  if (
    typeof from !== 'number'
    || typeof to !== 'number'
    || !Number.isSafeInteger(from)
    || !Number.isSafeInteger(to)
    || from <= 0
    || to <= 0
    || to >= from
  ) return undefined
  return { from, to }
}
export type AiHealth = { enabled: boolean; provider?: string; model: string; timeoutMs: number; maxRetries: number }
export type ActiveTab = 'home' | 'recover' | 'workflows' | 'members' | 'ai-studio' | 'experiments' | 'marketplace' | 'templates' | 'packs' | 'credentials' | 'inspector' | 'runs' | 'reasoning' | 'multiAgent' | 'reports' | 'operations' | 'recoveryCase' | 'publishRequests'

/**
 * Tabs that NEED the React Flow canvas mounted as their main slot. Today
 * this is only the AI Studio (drag-and-drop authoring) and the Inspector
 * (node-click selection mirrored from the canvas). Every other tab is
 * configuration / admin / read-only and benefits from full main-slot
 * width without the DAG sitting behind it.
 *
 * The `home` tab is its own dedicated branch (`RecoveryCenterPanel`) and
 * is NOT considered a canvas tab — it owns the full slot independently.
 *
 * Adding a new tab that needs the canvas means appending to this tuple;
 * every other tab gains the contextual full-width layout for free.
 */
export const CANVAS_TABS = ['ai-studio', 'inspector'] as const

export type CanvasTab = (typeof CANVAS_TABS)[number]

/** Closed type-guard. The `as readonly string[]` cast keeps the runtime
 *  check honest while the type predicate keeps callers strict. */
export const isCanvasTab = (tab: ActiveTab): tab is CanvasTab =>
  (CANVAS_TABS as readonly string[]).includes(tab)

/**
 * Decides how the App shell mounts the canvas + contextual slot for the
 * given tab. Three closed states:
 *
 * - `home`: canvas is NOT in the DOM (the home page owns the full main
 *   slot via `RecoveryCenterPanel`). Users who only ever visit the home
 *   page never pay the React Flow runtime cost.
 * - Canvas tab (`ai-studio` / `inspector`): canvas mounted AND visible;
 *   contextual slot is NOT rendered (the right rail handles the panel).
 * - Any other tab: the contextual main slot renders. The canvas stays
 *   unmounted until a canvas tab has activated it in the current non-home
 *   workspace session; after activation it remains mounted but HIDDEN via
 *   `display: none` so `<ReactFlowProvider>` retains viewport state.
 *
 * Returning a small struct (vs three boolean call sites) keeps the dispatcher
 * inside `App.tsx` legible and lets a unit test cover every tab cheaply.
 */
export type CanvasVisibility = {
  /** True when the canvas wrapper element exists in the DOM. */
  mounted: boolean
  /** True when the canvas is visible (one of `CANVAS_TABS`). */
  visible: boolean
  /** True when the contextual main slot should render alongside the canvas. */
  contextualSlot: boolean
}

export function getCanvasVisibility(activeTab: ActiveTab, canvasActivated = false): CanvasVisibility {
  if (activeTab === 'home') {
    return { mounted: false, visible: false, contextualSlot: false }
  }
  const canvas = isCanvasTab(activeTab)
  return { mounted: canvas || canvasActivated, visible: canvas, contextualSlot: !canvas }
}
/**
 * JSON-Schema-subset describing one input field on a workflow's declared
 * `inputs` shape. Mirrors `WorkflowInputSchemaShape` in `src/lib`.
 * Restated as a TS type to keep the browser bundle free of Zod runtime weight.
 */
export type WorkflowInputSchemaShape = {
  type: 'string' | 'number' | 'boolean' | 'object' | 'array'
  description?: string
  properties?: Record<string, WorkflowInputSchemaShape>
  required?: string[]
  items?: WorkflowInputSchemaShape
  enum?: unknown[]
  /** Value used when the run-start payload omits this field. See
   *  `docs/workflows.md` — it is what makes a workflow configurable in one
   *  place and what keeps a trigger-started run valid. */
  default?: unknown
}

/** Descriptive metadata versioned inside the DAG. Operational ownership,
 * runbooks, folders and AI guidance live in the separate workflow-metadata
 * resource and are intentionally not accepted here as arbitrary JSON. */
export type WorkflowJsonMetadata = {
  description?: string
  tags?: string[]
}

export type WorkflowDefinition = {
  dslVersion?: '1.0'
  id?: string
  name?: string
  metadata?: WorkflowJsonMetadata
  nodes: Array<{ id: string; type: string; label?: string; config: JsonObject }>
  edges: Array<{ id?: string; from: string; to: string; condition?: string; onError?: boolean }>
  /** Typed inputs surfaced in the Inspector + validated at run start. */
  inputs?: WorkflowInputSchemaShape
  /** Output projection map; engine renders each template at terminal `succeeded`. */
  outputs?: Record<string, string>
  /** Missing template paths stay empty by default; strict fails before node execution. */
  templatePolicy?: 'lenient' | 'strict'
  /** Versioned recovery policy and optional circuit-breaker settings. */
  recovery?: WorkflowRecovery
  /** Editor-only layout metadata; runtime consumers ignore it. */
  ui?: { positions?: Record<string, { x: number; y: number }> }
}
export type WorkflowImprovementSuggestion = {
  workflow: WorkflowDefinition
  rationale: string
  approachLabel: string
  /** Model confidence normalized by the API to the closed 0..1 range. */
  confidence: number
}
export type WorkflowImprovementResult = {
  mode: AiMode
  suggestions: WorkflowImprovementSuggestion[]
  model?: string
  aiError?: string
}
export type WorkflowGraphNode = Node<WorkflowNodeData>
export type WorkflowGraphEdge = Edge<WorkflowEdgeData & { hasCondition?: boolean; hasOnError?: boolean; answer?: 'yes' | 'no' | null }>
