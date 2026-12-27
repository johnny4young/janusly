/**
 * `App` — top-level Janusly Studio shell.
 *
 * Coordinates tenant data, run observation, workflow state, and the render
 * model consumed by `AppWorkspace`. Focused hooks own identity, commands,
 * polling, streaming, and draft persistence.
 *
 * Used by `web/src/main.tsx` — single entry point, single instance.
 *
 * Invariants:
 * - Polling at 1500ms calls `loadStatus(runId)` and merges events via the
 *   Zustand store (`mergeEvents`) — DON'T replace events wholesale or you
 *   re-introduce the timeline-clobber bug.
 * - Terminal-state branch fires `bumpPlatformVersion()` so independent
 *   panels re-fetch (cross-panel reactivity invariant).
 * - Web deps lockdown: only the AGENTS-approved imports plus
 *   `@/lib/status` for zero-dep lifecycle guards. Don't add
 *   radix/cva/clsx/tailwind-merge here.
 */

import React, { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { AppWorkspace } from './AppWorkspace'
import { BrandMark } from './components/BrandMark'
import { Login } from './components/Login'
import { WorkspaceGate } from './components/WorkspaceGate'
import { consumeDeadLetterDeepLink } from './components/recovery-queue-focus-bus'
import { isSupabaseConfigured } from './auth'
import { api } from './api'
import type { RunInputPreset } from './components/RunInputDialog'
import { useWorkflowStore } from './store'
import { useAppStore } from './hooks/useAppStore'
import { usePendingInvite } from './hooks/usePendingInvite'
import { useRouteSync } from './hooks/useRouteSync'
import { focusActivityFeed, useRunPageRoute } from './hooks/useRunPageRoute'
import { writeRoute } from './lib/route'
import { useAppCommands } from './hooks/useAppCommands'
import { useIdentityBootstrap } from './hooks/useIdentityBootstrap'
import { useRunEventStream } from './hooks/useRunEventStream'
import { patchRunSummaryList, useBootstrapData } from './hooks/useBootstrapData'
import { useRunPolling } from './hooks/useRunPolling'
import { usePlatformMutation } from './hooks/usePlatformMutation'
import { useDraftAutosave, readLatestDraft } from './hooks/useDraftPersistence'
import { projectVisibleEdges, projectVisibleNodes } from './canvas-projections'
import type { AiAuthoringAction, AiAuthoringActionRequest, AiReviewIssue, ReadinessResult, RunSummary, ValidationIssue, WorkflowGraphEdge, WorkflowGraphNode } from './types'
import { isCanvasTab } from './types'
import { isOpenRunStatus } from '@/lib/status'
import { useT } from './i18n'
import { DOCS_URL } from './docs-link'
import { createRunTransitionGuard } from './run-transition'
import { currentSessionOrganization } from './identity-context'
import { canOpenTab, firstOpenTab } from './tab-permissions'

const EMPTY_PERMISSIONS: readonly string[] = Object.freeze([])
const WORKSPACE_ENV: 'sandbox' | 'production' =
  (import.meta as { env?: { PROD?: boolean } }).env?.PROD ? 'production' : 'sandbox'

export default function App() {
  const appStore = useAppStore()
  useRouteSync()
  const {
    nodes,
    edges,
    onNodesChange,
    onEdgesChange,
    connect,
    addNode,
    activeTab,
    activeRecoveryCaseId,
    userId,
    orgId,
    authReady,
    identityContext,
    identityReady,
    runId,
    runDetail,
    runNodes,
    events,
    selectedNodeId,
    selectedEdgeId,
    currentWorkflowId,
    currentWorkflowName,
    currentWorkflowSaved,
    currentWorkflowVersion,
    currentWorkflowInputs,
    currentWorkflowOutputs,
    workflowRevision,
    streamStatus,
    setAuth,
    clearAuth,
    setAuthReady,
    setIdentityContext,
    setIdentityPending,
    setActiveTab,
    openRecoveryCase,
    setWorkflowName,
    initializeWorkflowName,
    selectNode,
    selectEdge,
    updateSelectedNodeConfig,
    updateSelectedNodeType,
    patchRunDetail,
    eventsHasMore,
    addToast,
    bumpPlatformVersion,
    // Scoped selector (was a selector-less `useWorkflowStore()` that
    // re-rendered the root on EVERY store mutation). With useShallow the App
    // root only re-renders when one of the fields it actually reads changes —
    // unrelated ticks (e.g. platformVersion bumps) no longer re-render it.
  } = appStore

  const { t } = useT()

  useLayoutEffect(() => {
    initializeWorkflowName(t('workflow.defaultName'))
  }, [initializeWorkflowName, t])

  const [validationIssues, setValidationIssues] = useState<ValidationIssue[]>([])
  const [readinessResult, setReadinessResult] = useState<ReadinessResult | null>(null)
  const [aiReviewIssues, setAiReviewIssues] = useState<AiReviewIssue[]>([])
  const handleReadinessResult = useCallback((result: ReadinessResult | null) => {
    setReadinessResult(result)
  }, [])

  // Findings describe one exact serialized graph. Any semantic mutation makes
  // validation/AI review stale immediately; readiness publishes a fresh,
  // debounced result through the header badge. Canvas drags do not increment
  // this revision and therefore preserve the diagnostics.
  useEffect(() => {
    setValidationIssues([])
    setAiReviewIssues([])
    setReadinessResult(null)
  }, [workflowRevision])
  // Server-data bootstrap (tools / templates / packs / credentials / runs /
  // saved workflows / dead letters / usage / ai-health) + the `refreshPlatform`
  // fan-out, fired once `authReady` flips.
  const tenantReady = authReady && identityReady && Boolean(identityContext?.currentOrganizationId)
  const currentOrganization = useMemo(
    () => currentSessionOrganization(identityContext),
    [identityContext],
  )
  const tenantPermissions = currentOrganization?.permissions ?? EMPTY_PERMISSIONS
  const canWriteWorkflows = tenantPermissions.includes('workflows.write')
  const canInstallPacks = tenantPermissions.includes('packs.install')
  const {
    tools,
    templates,
    solutionPacks,
    credentials,
    runs,
    savedWorkflows,
    deadLetters,
    usage,
    aiHealth,
    credentialsKnown,
    setCredentials,
    refreshPlatform,
    patchRunSummary,
    beginRunSummaryUpdate,
  } = useBootstrapData(
    tenantReady ? identityContext?.currentOrganizationId ?? null : null,
    tenantPermissions,
  )

  const projectRunSummary = useCallback((id: string, patch: Partial<RunSummary>) => {
    patchRunSummary(id, patch)
    patchRunDetail(id, patch)
  }, [patchRunDetail, patchRunSummary])

  const beginRunProjectionUpdate = useCallback((id: string) => {
    const commitSummary = beginRunSummaryUpdate(id)
    return (patch: Partial<RunSummary>) => {
      if (!commitSummary(patch)) return false
      patchRunDetail(id, patch)
      return true
    }
  }, [beginRunSummaryUpdate, patchRunDetail])

  // The selected detail is the freshest complete snapshot for its run. Fold it
  // into list consumers so a slower collection refresh cannot make the active
  // card and history row disagree with the observation canvas.
  const projectedRuns = useMemo(
    () => runId && runDetail?.id === runId
      ? patchRunSummaryList(runs, runId, runDetail)
      : runs,
    [runDetail, runId, runs],
  )

  useEffect(() => {
    if (!tenantReady || canOpenTab(activeTab, tenantPermissions)) return
    const fallback = firstOpenTab(tenantPermissions)
    if (fallback) setActiveTab(fallback)
  }, [activeTab, setActiveTab, tenantPermissions, tenantReady])
  // Run-input dialog state. Open when the active workflow declares typed
  // `inputs` and the user presses Run; closed otherwise. Server errors
  // (JSONPath strings) are stored separately so the dialog can surface
  // them next to the right field without losing them in a toast.
  const [runInputOpen, setRunInputOpen] = useState(false)
  const [runInputServerErrors, setRunInputServerErrors] = useState<string[]>([])
  const [runInputSubmitting, setRunInputSubmitting] = useState(false)
  // Named presets load when the dialog opens for a SAVED workflow; unsaved
  // drafts have no server identity to hang presets on, so the seam stays
  // unset and the dialog renders without the preset strip.
  const [runInputPresets, setRunInputPresets] = useState<RunInputPreset[] | undefined>(undefined)
  useEffect(() => {
    if (!runInputOpen || !currentWorkflowSaved || !currentWorkflowId) {
      setRunInputPresets(undefined)
      return
    }
    let cancelled = false
    api(`/workflows/${encodeURIComponent(currentWorkflowId)}/input-presets`)
      .then((response) => {
        if (cancelled) return
        const presets = (response as { presets?: Array<{ name: string; input: unknown }> })?.presets
        setRunInputPresets(Array.isArray(presets)
          ? presets.map((preset) => ({ name: preset.name, input: preset.input }))
          : [])
      })
      .catch(() => {
        if (!cancelled) setRunInputPresets(undefined)
      })
    return () => { cancelled = true }
  }, [runInputOpen, currentWorkflowId, currentWorkflowSaved])
  const saveRunInputPreset = useCallback(async (name: string, input: unknown) => {
    try {
      await api(`/workflows/${encodeURIComponent(currentWorkflowId)}/input-presets`, {
        method: 'PUT', body: JSON.stringify({ name, input }),
      })
      const refreshed = await api(`/workflows/${encodeURIComponent(currentWorkflowId)}/input-presets`) as {
        presets?: Array<{ name: string; input: unknown }>
      }
      setRunInputPresets((refreshed.presets ?? []).map((preset) => ({ name: preset.name, input: preset.input })))
      addToast(t('runInput.presets.saved'), 'success')
    } catch (error) {
      addToast(error instanceof Error ? error.message : t('runInput.presets.saveFailed'), 'error')
      throw error
    }
  }, [addToast, currentWorkflowId, t])
  const deleteRunInputPreset = useCallback(async (name: string) => {
    try {
      await api(`/workflows/${encodeURIComponent(currentWorkflowId)}/input-presets/${encodeURIComponent(name)}`, {
        method: 'DELETE',
      })
      setRunInputPresets((current) => current?.filter((preset) => preset.name !== name))
      addToast(t('runInput.presets.deleted'), 'success')
    } catch (error) {
      addToast(error instanceof Error ? error.message : t('runInput.presets.deleteFailed'), 'error')
      throw error
    }
  }, [addToast, currentWorkflowId, t])
  const [paletteOpen, setPaletteOpen] = useState(false)
  const [activityRecoveryId, setActivityRecoveryId] = useState<string | null>(null)
  const [initialRecoveryDeepLink] = useState(() => consumeDeadLetterDeepLink())
  const recoveryDeepLinkOpened = useRef(false)
  const [shortcutsOpen, setShortcutsOpen] = useState(false)
  const [snippetMenuOpen, setSnippetMenuOpen] = useState(false)
  const [aiActionRequest, setAiActionRequest] = useState<AiAuthoringActionRequest | null>(null)
  // React Flow cannot establish a valid viewport when its first mount happens
  // under display:none (for example, after reloading on Runs). Defer that first
  // mount until a canvas tab is visible, then retain the instance across other
  // non-home tabs so operator pan/zoom still survives ordinary navigation.
  const [canvasActivated, setCanvasActivated] = useState(() => isCanvasTab(activeTab))

  useEffect(() => {
    setActivityRecoveryId(null)
  }, [orgId])
  useEffect(() => {
    if (activeTab === 'home') {
      setCanvasActivated(false)
    } else if (isCanvasTab(activeTab)) {
      setCanvasActivated(true)
    }
  }, [activeTab])
  // Stable references for the overlay close callbacks. Inline arrows here
  // would create a fresh function ref on every App render — polling at 1.5s
  // plus every Zustand mutation would re-bind the Escape keydown listener
  // inside each modal's `useEffect`. useCallback pins the ref.
  const closePalette = useCallback(() => setPaletteOpen(false), [])
  const closeShortcuts = useCallback(() => setShortcutsOpen(false), [])
  const openShortcuts = useCallback(() => setShortcutsOpen(true), [])
  const closeSnippetMenu = useCallback(() => setSnippetMenuOpen(false), [])

  // Stable canvas handlers + palette list so React.memo(WorkflowCanvas) holds
  // and the (expensive) canvas subtree stops re-rendering on unrelated store
  // ticks. selectNode/selectEdge/setActiveTab are stable Zustand actions.
  const handleNodeClick = useCallback((_: React.MouseEvent, node: WorkflowGraphNode) => {
    selectNode(node.id)
    setActiveTab('inspector')
  }, [selectNode, setActiveTab])
  const handleEdgeClick = useCallback((_: React.MouseEvent, edge: WorkflowGraphEdge) => {
    selectEdge(edge.id)
    setActiveTab('inspector')
  }, [selectEdge, setActiveTab])
  const addWorkflowNode = useCallback((type: string, position?: { x: number; y: number }) => {
    addNode(type, position)
    setActiveTab('inspector')
  }, [addNode, setActiveTab])

  const openAiAuthoringAction = useCallback((action: AiAuthoringAction, prompt?: string): void => {
    setAiActionRequest((current) => ({
      id: (current?.id ?? 0) + 1,
      action,
      ...(prompt ? { prompt } : {}),
    }))
    setActiveTab('ai-studio')
  }, [setActiveTab])

  // Warn on tab close / reload while the canvas holds unsaved edits. The
  // browser shows its own generic dialog; we only flag the condition.
  useEffect(() => {
    const handler = (event: BeforeUnloadEvent) => {
      if (!useWorkflowStore.getState().workflowDirty) return
      event.preventDefault()
    }
    window.addEventListener('beforeunload', handler)
    return () => window.removeEventListener('beforeunload', handler)
  }, [])

  // Debounced localStorage autosave of unsaved canvas edits (drafts).
  useDraftAutosave()

  useIdentityBootstrap({
    authReady,
    userId,
    orgId,
    setAuth,
    clearAuth,
    setAuthReady,
    setIdentityContext,
    setIdentityPending,
    addToast,
    t,
  })

  // Live-run SSE stream (primary). Owns `streamTransport`; on first byte it
  // sets `streamStatus='connected'` and the poll loop below skips its tick. On
  // any stream fault it sets `'polling'` and the very next tick resumes.
  useRunEventStream(runId, projectRunSummary)

  // Terminal-run callback for the poll loop: bump platform version so
  // independent panels re-fetch (cross-panel reactivity), then refetch the
  // shell's platform data. Stable so the poll effect doesn't re-bind per render.
  const onRunTerminal = useCallback(() => {
    bumpPlatformVersion()
    return refreshPlatform()
  }, [bumpPlatformVersion, refreshPlatform])

  // Polling fallback (1.5s `/status`). Loads the initial timeline + stays as the
  // safety net behind SSE. `loadStatus` is reused by the run-action handlers.
  const { loadStatus } = useRunPolling(runId, onRunTerminal, beginRunProjectionUpdate)
  const runPlatformMutation = usePlatformMutation()

  const selectedNode = useMemo(() => nodes.find(node => node.id === selectedNodeId) ?? null, [nodes, selectedNodeId])
  const selectedEdge = useMemo(() => edges.find(edge => edge.id === selectedEdgeId) ?? null, [edges, selectedEdgeId])

  const nodeStatusMap = useMemo(() => {
    return new Map(runNodes.map(node => [node.nodeId, node.status]))
  }, [runNodes])

  // `/runs` intentionally omits the heavy input snapshot. `runDetail` is
  // render-tracked in the store, while this guard rejects every stale open or
  // start response after the operator selects a different run/auth context.
  // An auth-owner transition also clears the complete active-run projection so
  // no prior tenant's nodes or timeline survive while bootstrap data refreshes.
  const runTransitionGuard = useMemo(() => createRunTransitionGuard(
    () => useWorkflowStore.getState().runTransitionGeneration,
  ), [])

  // Pure projections delegated to `./canvas-projections`. The memos
  // depend ONLY on structural inputs — locale-dependent rendering
  // (node label / helper, conditional-edge label) lives inside the
  // leaf components `WorkflowStepNode` and `WorkflowEdge`, both
  // subscribed to language changes via `useT()`. Result: a locale
  // toggle re-renders the leaf components without re-projecting the
  // full graph; a `platformVersion` bump that doesn't actually change
  // the edge list lets React Flow skip downstream work via identity
  // comparison.
  const visibleNodes = useMemo<WorkflowGraphNode[]>(
    () => projectVisibleNodes(nodes, nodeStatusMap, validationIssues, selectedNodeId),
    [nodes, nodeStatusMap, selectedNodeId, validationIssues],
  )
  const visibleEdges = useMemo<WorkflowGraphEdge[]>(
    () => projectVisibleEdges(edges, selectedEdgeId),
    [edges, selectedEdgeId],
  )

  const {
    applyWorkflowImprovement,
    applyWorkflowProposal,
    approveNode,
    beginWorkflowCreation,
    cancelActiveRun,
    clearActiveRun,
    createCredential,
    revokeCredential,
    createNewWorkflow,
    compileWorkflowBrief,
    explainWorkflow,
    fireSignOut,
    injectPackFailure,
    installPack,
    installPlugin,
    loadOlderEvents,
    loadAuthoringCapabilities,
    maybeRestoreDraft,
    openHomeTab,
    openRecoveryQueue,
    openRun,
    openWorkflow,
    openWorkflowVersion,
    proposeWorkflow,
    redriveNode,
    replayDeadLetter,
    replayNode,
    resolveDeadLetter,
    reviewWorkflow,
    sampleRunPack,
    saveWorkflow,
    startWorkflow,
    submitHumanForm,
    submitRunInput,
    suggestWorkflowImprovement,
    updateEdgeCondition,
    updateEdgeOnError,
    useTemplate: applyTemplate,
    validateWorkflow,
  } = useAppCommands({
    store: appStore,
    permissions: tenantPermissions,
    projectedRuns,
    refreshPlatform,
    setCredentials,
    projectRunSummary,
    loadStatus,
    runTransitionGuard,
    runPlatformMutation,
    setValidationIssues,
    setAiReviewIssues,
    setRunInputOpen,
    setRunInputServerErrors,
    setRunInputSubmitting,
    setActivityRecoveryId,
    setPaletteOpen,
    setShortcutsOpen,
    t,
  })

  // Hold the normalized alert target across auth and tenant bootstrap. App's
  // org transition intentionally clears selected operational state, so
  // consuming and opening the URL inside an earlier command-hook effect can
  // lose the incident on cold load. Open exactly once only after the final
  // tenant and its permissions are known.
  useEffect(() => {
    const deadLetterId = initialRecoveryDeepLink?.deadLetterId
    if (
      recoveryDeepLinkOpened.current
      || !tenantReady
      || !deadLetterId
      || !tenantPermissions.includes('runs.read')
      || !tenantPermissions.includes('dlq.read')
    ) return
    recoveryDeepLinkOpened.current = true
    openRecoveryQueue(deadLetterId)
  }, [initialRecoveryDeepLink, openRecoveryQueue, tenantPermissions, tenantReady])

  useRunPageRoute({ ready: tenantReady, activeTab, runId, openRun, clearActiveRun })

  const draftRecoveryOffered = useRef(false)
  useEffect(() => {
    if (!tenantReady || draftRecoveryOffered.current) return
    draftRecoveryOffered.current = true
    const latest = readLatestDraft()
    if (latest) void maybeRestoreDraft(latest.workflowId)
  }, [tenantReady, maybeRestoreDraft])

  // Shell derivations are memoized on their inputs: the shell renders on
  // every store tick, and these walks over runs, nodes and dead letters used
  // to run on each of them.
  const recoverRunNode = useCallback((failedRunId: string, nodeId: string) => {
    openRecoveryQueue(deadLetters.find((item) => (
      item.runId === failedRunId && item.nodeId === nodeId && item.status === 'open'
    ))?.id)
  }, [deadLetters, openRecoveryQueue])
  const closeRunPage = useCallback(() => {
    writeRoute({ tab: 'runs' })
    clearActiveRun()
    focusActivityFeed()
  }, [clearActiveRun])
  const openDlqCount = useMemo(() => deadLetters.filter(dlq => dlq.status === 'open').length, [deadLetters])
  const activeRunCount = useMemo(() => projectedRuns.filter(run => isOpenRunStatus(run.status)).length, [projectedRuns])
  const observedRun = useMemo(
    () => runId ? (runDetail?.id === runId ? runDetail : projectedRuns.find(run => run.id === runId)) : undefined,
    [runId, runDetail, projectedRuns],
  )
  const paletteWorkflows = useMemo(() => savedWorkflows.map(workflow => ({ id: workflow.id, name: workflow.name })), [savedWorkflows])
  const paletteRecipes = useMemo(() => templates.map(template => ({ id: template.id, name: template.name })), [templates])
  const paletteRecoveryTargets = useMemo(
    () => deadLetters.filter(item => item.status === 'open' && item.runId).map(item => ({ id: item.id, runId: item.runId })),
    [deadLetters],
  )

  const openSnippetMenu = useCallback(() => setSnippetMenuOpen(true), [])
  const openAiStudio = useCallback(() => openAiAuthoringAction('generate'), [openAiAuthoringAction])
  const openPalette = useCallback(() => setPaletteOpen(true), [])
  const cancelRunInput = useCallback(() => setRunInputOpen(false), [])
  const startRecoveryDrill = useMemo(
    () => (canInstallPacks ? () => injectPackFailure('failed-payment-recovery', 'billing_secret_unbound') : undefined),
    [canInstallPacks, injectPackFailure],
  )
  const paletteOnNew = useCallback(() => { void createNewWorkflow() }, [createNewWorkflow])
  const paletteOnOpenRun = useCallback((id: string) => { void openRun(id) }, [openRun])
  const paletteOnOpenWorkflow = useCallback((id: string) => { void openWorkflow(id) }, [openWorkflow])
  const paletteOnOpenRecipe = useCallback((id: string) => {
    const template = templates.find(candidate => candidate.id === id)
    if (template) applyTemplate(template.workflow)
  }, [applyTemplate, templates])

  const currentOrganizationLabel = currentOrganization?.name ?? orgId ?? 'default'
  const currentRoleBase = currentOrganization?.roleBase ?? null
  const currentWorkflowVersionNumber = currentWorkflowVersion?.version ?? null
  const canReadRuns = tenantPermissions.includes('runs.read')
  const canReadMembers = tenantPermissions.includes('members.read')

  const headerProps = useMemo(() => ({
    environment: WORKSPACE_ENV,
    organizationLabel: currentOrganizationLabel,
    workflowName: currentWorkflowName,
    workflowSaved: currentWorkflowSaved,
    workflowId: currentWorkflowId,
    workflowVersion: currentWorkflowVersionNumber,
    aiHealth,
    streamStatus,
    openRecoveryCount: openDlqCount,
    activeRunCount,
  }), [
    activeRunCount,
    aiHealth,
    currentOrganizationLabel,
    currentWorkflowId,
    currentWorkflowName,
    currentWorkflowSaved,
    currentWorkflowVersionNumber,
    openDlqCount,
    streamStatus,
  ])

  const authoringProps = useMemo(() => ({
    aiHealth,
    runNodes,
    selectedNode,
    selectedEdge,
    workflowNodes: nodes,
    workflowEdges: edges,
    validationIssues,
    readinessResult,
    aiReviewIssues,
    tools,
    workflows: savedWorkflows,
    currentWorkflowId,
    currentWorkflowName,
    currentWorkflowInputs,
    currentWorkflowOutputs,
    onUpdateNodeConfig: updateSelectedNodeConfig,
    onUpdateNodeType: updateSelectedNodeType,
    onUpdateEdgeCondition: updateEdgeCondition,
    onUpdateEdgeOnError: updateEdgeOnError,
    onValidateWorkflow: validateWorkflow,
    onInsertSnippet: openSnippetMenu,
    onLoadAuthoringCapabilities: loadAuthoringCapabilities,
    onCompileWorkflowBrief: compileWorkflowBrief,
    onProposeWorkflow: proposeWorkflow,
    onApplyWorkflowProposal: applyWorkflowProposal,
    onExplainWorkflow: explainWorkflow,
    onReviewWorkflow: reviewWorkflow,
    aiActionRequest,
    onSuggestWorkflowImprovement: suggestWorkflowImprovement,
    onApplyWorkflowImprovement: applyWorkflowImprovement,
  }), [
    aiActionRequest,
    aiHealth,
    aiReviewIssues,
    applyWorkflowImprovement,
    applyWorkflowProposal,
    compileWorkflowBrief,
    currentWorkflowId,
    currentWorkflowInputs,
    currentWorkflowName,
    currentWorkflowOutputs,
    edges,
    explainWorkflow,
    loadAuthoringCapabilities,
    nodes,
    openSnippetMenu,
    proposeWorkflow,
    readinessResult,
    reviewWorkflow,
    runNodes,
    savedWorkflows,
    selectedEdge,
    selectedNode,
    suggestWorkflowImprovement,
    tools,
    updateEdgeCondition,
    updateEdgeOnError,
    updateSelectedNodeConfig,
    updateSelectedNodeType,
    validateWorkflow,
    validationIssues,
  ])

  const catalogProps = useMemo(() => ({
    tools,
    templates,
    solutionPacks,
    credentials,
    credentialsKnown,
    workflows: savedWorkflows,
    onOpenWorkflow: openWorkflow,
    onOpenWorkflowVersion: openWorkflowVersion,
    onCreateWorkflow: beginWorkflowCreation,
    onUseTemplate: applyTemplate,
    onInstallPlugin: installPlugin,
    onInstallPack: installPack,
    onSampleRunPack: sampleRunPack,
    onInjectPackFailure: injectPackFailure,
    onCreateCredential: createCredential,
    onRevokeCredential: revokeCredential,
  }), [
    beginWorkflowCreation,
    createCredential,
    credentials,
    credentialsKnown,
    injectPackFailure,
    installPack,
    installPlugin,
    openWorkflow,
    openWorkflowVersion,
    revokeCredential,
    sampleRunPack,
    savedWorkflows,
    solutionPacks,
    templates,
    tools,
    applyTemplate,
  ])

  const executionProps = useMemo(() => ({
    events,
    eventsHasMore,
    onLoadOlderEvents: loadOlderEvents,
    runNodes,
    runs: projectedRuns,
    deadLetters,
    workflows: savedWorkflows,
    activeRunId: runId,
    activeRecoveryId: activityRecoveryId,
    usage,
    onOpenRun: openRun,
    onRefreshPlatform: refreshPlatform,
    onApproveNode: approveNode,
    onSubmitHumanForm: submitHumanForm,
    onReplayNode: replayNode,
    onRedriveNode: redriveNode,
    onCancelActiveRun: cancelActiveRun,
    onSelectRecovery: setActivityRecoveryId,
    onClearActiveRun: clearActiveRun,
    onReplayDeadLetter: replayDeadLetter,
    onResolveDeadLetter: resolveDeadLetter,
  }), [
    activityRecoveryId,
    approveNode,
    cancelActiveRun,
    clearActiveRun,
    deadLetters,
    events,
    eventsHasMore,
    loadOlderEvents,
    openRun,
    projectedRuns,
    redriveNode,
    refreshPlatform,
    replayDeadLetter,
    replayNode,
    resolveDeadLetter,
    runId,
    runNodes,
    savedWorkflows,
    submitHumanForm,
    usage,
  ])

  const navigationProps = useMemo(() => ({
    onOpenTab: setActiveTab,
    onOpenAiAction: openAiAuthoringAction,
    activeRecoveryCaseId,
  }), [activeRecoveryCaseId, openAiAuthoringAction, setActiveTab])

  const rightPanelProps = useMemo(() => ({
    roleBase: currentRoleBase,
    authoring: authoringProps,
    catalog: catalogProps,
    execution: executionProps,
    navigation: navigationProps,
  }), [authoringProps, catalogProps, currentRoleBase, executionProps, navigationProps])

  const canvasProps = useMemo(() => ({
    activated: canvasActivated,
    nodes: visibleNodes,
    edges: visibleEdges,
    onNodesChange,
    onEdgesChange,
    onConnect: connect,
    onNodeClick: handleNodeClick,
    onEdgeClick: handleEdgeClick,
    onAddNode: addWorkflowNode,
    onOpenAiStudio: openAiStudio,
    readOnly: !canWriteWorkflows,
    workflowId: currentWorkflowId ?? 'workflow-canvas',
    viewportWorkflowId: currentWorkflowSaved ? (currentWorkflowId ?? undefined) : undefined,
  }), [
    addWorkflowNode,
    canWriteWorkflows,
    canvasActivated,
    connect,
    currentWorkflowId,
    currentWorkflowSaved,
    handleEdgeClick,
    handleNodeClick,
    onEdgesChange,
    onNodesChange,
    openAiStudio,
    visibleEdges,
    visibleNodes,
  ])

  const homeDraftReview = useMemo(() => ({
    canReadMembers,
    onOpenWorkflow: openWorkflow,
    onOpenWorkflowVersion: openWorkflowVersion,
  }), [canReadMembers, openWorkflow, openWorkflowVersion])

  const homeProps = useMemo(() => ({
    runs: projectedRuns,
    runNodes,
    canReadRuns,
    deadLetters,
    onOpenTab: openHomeTab,
    onOpenRecoveryCase: openRecoveryCase,
    onOpenRun: openRun,
    onOpenRecoveryQueue: openRecoveryQueue,
    onStartRecoveryDrill: startRecoveryDrill,
    draftReview: homeDraftReview,
  }), [
    canReadRuns,
    deadLetters,
    homeDraftReview,
    openHomeTab,
    openRecoveryCase,
    openRecoveryQueue,
    openRun,
    projectedRuns,
    runNodes,
    startRecoveryDrill,
  ])

  const runInputProps = useMemo(() => (runInputOpen && currentWorkflowInputs ? {
    inputs: currentWorkflowInputs,
    workflowName: currentWorkflowName,
    serverErrors: runInputServerErrors,
    submitting: runInputSubmitting,
    onSubmit: submitRunInput,
    onCancel: cancelRunInput,
    ...(runInputPresets !== undefined ? {
      presets: runInputPresets,
      onSavePreset: saveRunInputPreset,
      onDeletePreset: deleteRunInputPreset,
    } : {}),
  } : null), [
    cancelRunInput,
    currentWorkflowInputs,
    currentWorkflowName,
    deleteRunInputPreset,
    runInputOpen,
    runInputPresets,
    runInputServerErrors,
    runInputSubmitting,
    saveRunInputPreset,
    submitRunInput,
  ])

  const paletteProps = useMemo(() => ({
    visible: paletteOpen,
    open: paletteOpen,
    onClose: closePalette,
    openTab: setActiveTab,
    onValidate: validateWorkflow,
    onSave: saveWorkflow,
    onStart: startWorkflow,
    onNew: paletteOnNew,
    onSignOut: fireSignOut,
    docsUrl: DOCS_URL,
    onInsertSnippet: openSnippetMenu,
    permissions: tenantPermissions,
    roleBase: currentRoleBase,
    workflows: paletteWorkflows,
    recipes: paletteRecipes,
    onOpenRun: paletteOnOpenRun,
    recoveryTargets: paletteRecoveryTargets,
    onOpenRecovery: openRecoveryQueue,
    onOpenWorkflow: paletteOnOpenWorkflow,
    onOpenRecipe: paletteOnOpenRecipe,
  }), [
    closePalette,
    currentRoleBase,
    fireSignOut,
    openRecoveryQueue,
    openSnippetMenu,
    paletteOnNew,
    paletteOnOpenRecipe,
    paletteOnOpenRun,
    paletteOnOpenWorkflow,
    paletteOpen,
    paletteRecipes,
    paletteRecoveryTargets,
    paletteWorkflows,
    saveWorkflow,
    setActiveTab,
    startWorkflow,
    tenantPermissions,
    validateWorkflow,
  ])

  const invite = usePendingInvite(identityContext, identityReady, () => addToast(t('auth.workspace.inviteNotForAccount'), 'info'))
  if (!authReady || (userId !== null && !identityReady)) return (
    <div className="boot-screen" role="status" aria-live="polite">
      <div className="boot-screen__inner">
        <BrandMark size={64} />
        <span className="boot-screen__label">{t('app.loading')}</span>
      </div>
    </div>
  )
  if (!userId && isSupabaseConfigured) return <Login onAuthenticated={() => undefined} />
  if (identityContext && (!identityContext.currentOrganizationId || invite.matches)) {
    return (
      <WorkspaceGate
        context={identityContext}
        focusedInviteId={invite.inviteId}
        onCancelInvite={invite.cancel}
      />
    )
  }

  return (
    <AppWorkspace
      activeTab={activeTab}
      permissions={tenantPermissions}
      header={headerProps}
      rightPanel={rightPanelProps}
      canvas={canvasProps}
      home={homeProps}
      observedRun={observedRun}
      runNodes={runNodes}
      runInput={runInputProps}
      palette={paletteProps}
      shortcutsOpen={shortcutsOpen}
      snippetMenuOpen={snippetMenuOpen}
      onWorkflowNameChange={setWorkflowName}
      onValidate={validateWorkflow}
      onSave={saveWorkflow}
      onStart={startWorkflow}
      onOpenTab={setActiveTab}
      onOpenHelp={openShortcuts}
      onRecoverRunNode={recoverRunNode}
      onCloseRun={closeRunPage}
      onReadinessResult={handleReadinessResult}
      onOpenPalette={openPalette}
      onCloseShortcuts={closeShortcuts}
      onCloseSnippetMenu={closeSnippetMenu}
    />
  )
}
