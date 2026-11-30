import { ownAuthoringExperience } from '../lib/experience-authority'
import type { AuthoringExperienceEdits } from '../lib/api-types.generated'
import { currentCanvasAuthority, canvasAuthorityMatches } from '../lib/canvas-authority'
import { useCallback } from 'react'
import { api, contractApi } from '../api'
import { useConfirm } from '../components/ConfirmDialog'
import type { WorkflowCreationMode } from '../components/WorkflowsDashboard'
import { getResolvedLocale } from '../i18n'
import { useWorkflowStore, type WorkflowVersionIdentity } from '../store'
import {
  parseAiCandidateBackoff,
  type ActiveTab,
  type AiMode,
  type AiReviewIssue,
  type AuthoringCapabilityCatalog,
  type ValidationIssue,
  type WorkflowBriefCompilation,
  type WorkflowIntentBrief,
  type WorkflowDefinition,
  type WorkflowImprovementResult,
  type WorkflowImprovementSuggestion,
  type WorkflowProposalApplyOutcome,
  type WorkflowProposalResponse,
} from '../types'
import type { AppCommandsOptions } from './app-command-types'
import { clearDraft, readDraft } from './useDraftPersistence'
import { isGetAuthoringCapabilitiesResponse } from '../lib/api-guards/operations/GetAuthoringCapabilities'
import { isGetWorkflowsLatestResponse } from '../lib/api-guards/operations/GetWorkflowsLatest'
import { isGetWorkflowsVersionsVersionIdResponse } from '../lib/api-guards/operations/GetWorkflowsVersionsVersionId'
import { isPostAiWorkflowBriefsCompileResponse } from '../lib/api-guards/operations/PostAiWorkflowBriefsCompile'
import { isPostAiWorkflowProposalsResponse } from '../lib/api-guards/operations/PostAiWorkflowProposals'
import { isPostWorkflowsSaveResponse } from '../lib/api-guards/operations/PostWorkflowsSave'
import { MalformedResponseError } from '../lib/malformed-response'

const loadAuthoringContract = () => import('../lib/authoring-contract')

// A payload that fails its generated guard keeps the command's own message;
// transport and HTTP errors pass through unchanged.
function malformedAs(message: string) {
  return (error: unknown): never => {
    throw error instanceof MalformedResponseError ? new Error(message) : error
  }
}

type ValidationResponse = {
  valid: boolean
  issues?: ValidationIssue[]
}

type ExplainWorkflowResponse = {
  mode?: AiMode
  explanation?: string
  model?: string
  error?: string
  aiError?: string
}

type ReviewWorkflowResponse = {
  mode?: AiMode
  model?: string
  review?: {
    status: 'pass' | 'warn' | 'fail'
    issues: AiReviewIssue[]
  }
  error?: string
  aiError?: string
}

export function useWorkflowCommands(options: AppCommandsOptions) {
  const {
    store,
    permissions,
    refreshPlatform,
    setValidationIssues,
    setAiReviewIssues,
    t,
  } = options
  const {
    addToast,
    bumpPlatformVersion,
    getWorkflowJson,
    hydrateWorkflow,
    markWorkflowSaved,
    newWorkflow,
    setActiveTab,
    updateEdgeCondition: storeUpdateEdgeCondition,
    updateEdgeOnError: storeUpdateEdgeOnError,
  } = store
  const canWriteWorkflows = permissions.includes('workflows.write')
  const confirm = useConfirm()

  const confirmReplaceCanvas = useCallback(async (): Promise<boolean> => {
    if (!useWorkflowStore.getState().workflowDirty) return true
    return confirm({
      title: t('unsavedGuard.title'),
      body: t('unsavedGuard.body'),
      confirmLabel: t('unsavedGuard.discard'),
      tone: 'danger',
    })
  }, [confirm, t])

  const prepareCanvasReplacement = useCallback(async (): Promise<string | null> => {
    const expected = currentCanvasAuthority()
    if (!await confirmReplaceCanvas()) return null
    if (!canvasAuthorityMatches(expected)) {
      addToast(t('toasts.workflowOpenFailed'), 'info')
      return null
    }
    return expected
  }, [addToast, confirmReplaceCanvas, t])

  const createNewWorkflow = useCallback(async (targetTab?: ActiveTab): Promise<void> => {
    if (!await prepareCanvasReplacement()) return
    newWorkflow()
    setValidationIssues([])
    if (targetTab) setActiveTab(targetTab)
  }, [
    newWorkflow,
    prepareCanvasReplacement,
    setActiveTab,
    setValidationIssues,
  ])

  const beginWorkflowCreation = useCallback((mode: WorkflowCreationMode): void => {
    if (mode === 'template') {
      setActiveTab('templates')
      return
    }
    void createNewWorkflow(mode === 'describe' ? 'ai-studio' : 'inspector')
  }, [createNewWorkflow, setActiveTab])

  const maybeRestoreDraft = useCallback(async (
    workflowId: string,
    savedBase = false,
    version: WorkflowVersionIdentity | null = null,
  ): Promise<void> => {
    const draft = readDraft(workflowId)
    if (!draft) return
    const restore = await confirm({
      title: t('draftRestore.title'),
      body: t('draftRestore.body', {
        time: new Date(draft.savedAt).toLocaleString(getResolvedLocale()),
      }),
      confirmLabel: t('draftRestore.restore'),
      cancelLabel: t('draftRestore.discard'),
    })
    if (restore) {
      hydrateWorkflow(draft.workflow, { saved: savedBase, dirty: true, version })
    } else {
      clearDraft(workflowId)
    }
  }, [confirm, hydrateWorkflow, t])

  const validateWorkflow = useCallback(async () => {
    if (!canWriteWorkflows) return false
    try {
      const authorityAtRequest = currentCanvasAuthority()
      const workflow = getWorkflowJson()
      const result = await api('/validate', {
        method: 'POST',
        body: JSON.stringify(workflow),
      }) as ValidationResponse
      if (!canvasAuthorityMatches(authorityAtRequest)) return false
      setValidationIssues(result.issues ?? [])
      addToast(
        result.valid ? t('toasts.validationOk') : t('toasts.validationNeedsFix'),
        result.valid ? 'success' : 'error',
      )
      return result.valid
    } catch (error) {
      addToast(error instanceof Error ? error.message : t('toasts.validationFailed'), 'error')
      return false
    }
  }, [addToast, canWriteWorkflows, getWorkflowJson, setValidationIssues, t])

  const saveWorkflow = useCallback(async () => {
    const authorityBeforeValidation = currentCanvasAuthority()
    if (!canWriteWorkflows || !await validateWorkflow()) return
    if (!canvasAuthorityMatches(authorityBeforeValidation)) return
    try {
      const workflow = getWorkflowJson()
      const { currentWorkflowSaveSource: source, currentWorkflowSaveSourceRevision: sourceRevision } = useWorkflowStore.getState()
      const authorityAtSave = currentCanvasAuthority()
      const [result, { workflowVersionIdentity }] = await Promise.all([
        contractApi('POST /workflows/save', '/workflows/save', { ...workflow, source }, { guard: isPostWorkflowsSaveResponse })
          .catch(malformedAs(t('apiErrors.workflows_version_malformed'))),
        import('../lib/authoring-contract'),
      ])
      const committedVersion = workflowVersionIdentity(result, workflow.id ?? '')
      if (!committedVersion) throw new Error(t('apiErrors.workflows_version_malformed'))
      if (canvasAuthorityMatches(authorityAtSave)) {
        markWorkflowSaved(committedVersion)
      } else {
        // Edits made during the save keep it unsaved, but its source is now recorded.
        useWorkflowStore.setState((state) => state.currentWorkflowSaveSourceRevision === sourceRevision
          ? { currentWorkflowSaveSource: 'editor' } : state)
      }
      addToast(t('toasts.savedVersion', { version: committedVersion.version }), 'success')
      bumpPlatformVersion()
      await refreshPlatform()
    } catch (error) {
      addToast(error instanceof Error ? error.message : t('toasts.saveFailed'), 'error')
    }
  }, [
    addToast,
    bumpPlatformVersion,
    canWriteWorkflows,
    getWorkflowJson,
    markWorkflowSaved,
    refreshPlatform,
    t,
    validateWorkflow,
  ])

  const openWorkflow = useCallback(async (id: string): Promise<boolean> => {
    const authority = await prepareCanvasReplacement()
    if (!authority) return false
    try {
      const [data, { isWorkflowDefinition, workflowVersionIdentity }] = await Promise.all([
        contractApi('GET /workflows/latest', `/workflows/latest?workflowId=${encodeURIComponent(id)}`, undefined, { guard: isGetWorkflowsLatestResponse })
          .catch(malformedAs(t('apiErrors.workflows_version_malformed'))),
        loadAuthoringContract(),
      ])
      if (!canvasAuthorityMatches(authority)) {
        addToast(t('toasts.workflowOpenFailed'), 'info')
        return false
      }
      if (!data || !isWorkflowDefinition(data.dagJson) || data.dagJson.id !== id
        || !workflowVersionIdentity(data, id)) {
        throw new Error(t('apiErrors.workflows_version_malformed'))
      }
      const version = workflowVersionIdentity(data, id)!
      hydrateWorkflow(structuredClone(data.dagJson), { version })
      setValidationIssues([])
      setAiReviewIssues([])
      setActiveTab('inspector')
      await maybeRestoreDraft(id, true, version)
      return true
    } catch (error) {
      addToast(error instanceof Error ? error.message : t('toasts.workflowOpenFailed'), 'error')
      return false
    }
  }, [
    addToast,
    hydrateWorkflow,
    maybeRestoreDraft,
    prepareCanvasReplacement,
    setActiveTab,
    setAiReviewIssues,
    setValidationIssues,
    t,
  ])

  const openWorkflowVersion = useCallback(async (
    workflowId: string,
    versionId: string,
    targetTab: ActiveTab = 'inspector',
  ): Promise<boolean> => {
    if (!workflowId || workflowId.length > 256 || !versionId || versionId.length > 256) {
      addToast(t('apiErrors.workflows_version_malformed'), 'error')
      return false
    }
    const authority = await prepareCanvasReplacement()
    if (!authority) return false
    try {
      const path = `/workflows/versions/${encodeURIComponent(versionId)}?workflowId=${encodeURIComponent(workflowId)}`
      const [response, { parseWorkflowVersionSnapshot }] = await Promise.all([
        contractApi(
          'GET /workflows/versions/{versionId}',
          path,
          undefined,
          { guard: isGetWorkflowsVersionsVersionIdResponse },
        ).catch(malformedAs(t('apiErrors.workflows_version_malformed'))),
        loadAuthoringContract(),
      ])
      if (!canvasAuthorityMatches(authority)) {
        addToast(t('toasts.workflowOpenFailed'), 'info')
        return false
      }
      const snapshot = parseWorkflowVersionSnapshot(response, workflowId, versionId)
      if (!snapshot) throw new Error(t('apiErrors.workflows_version_malformed'))
      hydrateWorkflow(structuredClone(snapshot.dagJson), {
        version: { id: snapshot.id, version: snapshot.version },
      })
      setValidationIssues([])
      setAiReviewIssues([])
      setActiveTab(targetTab)
      addToast(t('versionHistory.loaded', { version: snapshot.version }), 'info')
      return true
    } catch (error) {
      addToast(error instanceof Error ? error.message : t('toasts.workflowOpenFailed'), 'error')
      return false
    }
  }, [
    addToast,
    hydrateWorkflow,
    prepareCanvasReplacement,
    setActiveTab,
    setAiReviewIssues,
    setValidationIssues,
    t,
  ])

  const loadAuthoringCapabilities = useCallback(async (signal?: AbortSignal): Promise<AuthoringCapabilityCatalog> => {
    return await contractApi(
      'GET /authoring/capabilities',
      '/authoring/capabilities',
      undefined,
      { guard: isGetAuthoringCapabilitiesResponse, ...(signal ? { signal } : {}) },
    )
  }, [])

  const compileWorkflowBrief = useCallback(async (prompt: string): Promise<WorkflowBriefCompilation> => {
    return await contractApi(
      'POST /ai/workflow-briefs/compile',
      '/ai/workflow-briefs/compile',
      { prompt },
      { guard: isPostAiWorkflowBriefsCompileResponse },
    ).catch(malformedAs(t('toasts.aiResponseInvalid')))
  }, [t])

  const proposeWorkflow = useCallback(async (
    brief: WorkflowIntentBrief,
    catalogVersion: string,
    sourcePrompt: string,
    experienceEdits?: AuthoringExperienceEdits,
  ): Promise<WorkflowProposalResponse> => {
    const [result, { isWorkflowProposalResponse }] = await Promise.all([
      contractApi(
        'POST /ai/workflow-proposals',
        '/ai/workflow-proposals',
        {
          prompt: sourcePrompt,
          brief,
          catalogVersion,
          currentWorkflow: getWorkflowJson(),
          ...(experienceEdits?.length ? { experienceEdits } : {}),
        },
        { guard: isPostAiWorkflowProposalsResponse },
      ).catch(malformedAs(t('toasts.aiResponseInvalid'))),
      loadAuthoringContract(),
    ])
    if (!isWorkflowProposalResponse(result)) {
      throw new Error(t('toasts.aiResponseInvalid'))
    }
    // Apply re-runs the closed proposal guard, which rejects an optional key set to undefined.
    const { bonBackoff: rawBackoff, ...rest } = result
    const bonBackoff = parseAiCandidateBackoff(rawBackoff)
    return bonBackoff ? { ...rest, bonBackoff } : rest
  }, [getWorkflowJson, t])

  const applyWorkflowProposal = useCallback(async (
    response: WorkflowProposalResponse,
  ): Promise<WorkflowProposalApplyOutcome> => {
    const sourceAuthority = currentCanvasAuthority()
    // Detach Apply from the review component's live object before the first
    // asynchronous import, confirmation, or catalog boundary. The exact
    // snapshot validated below, not a later mutation of shared UI state, is
    // the only object that may eventually be copied to the canvas.
    let proposalSnapshot: WorkflowProposalResponse
    let comparisonSnapshot: WorkflowDefinition | undefined
    try {
      proposalSnapshot = structuredClone(response)
      const decision = proposalSnapshot.experienceDecision
      if (decision?.mode === 'REUSE' || decision?.mode === 'ADAPT') {
        comparisonSnapshot = structuredClone(getWorkflowJson())
      }
    } catch {
      addToast(t('toasts.aiResponseInvalid'), 'error')
      return { status: 'blocked' }
    }
    // A source review cannot regain authority after an intervening navigation
    // or permission change, even when the store returns to its old values.
    // This is local result ownership, not cancellation of a delivered request.
    const owner = comparisonSnapshot ? ownAuthoringExperience(() => {}) : null
    const stillOwns = () => !owner?.signal.aborted && canvasAuthorityMatches(sourceAuthority)
    try {
      if (!proposalSnapshot.proposal.applicable || !proposalSnapshot.bindings.complete) {
        return { status: 'blocked' }
      }
      const { isWorkflowProposalApplySafe, isWorkflowProposalResponse } = await loadAuthoringContract()
      const applySafe = await isWorkflowProposalApplySafe(proposalSnapshot)
      if (!stillOwns()) return { status: 'canvas_changed' }
      if (!applySafe) {
        addToast(t('toasts.aiResponseInvalid'), 'error')
        return { status: 'blocked' }
      }
      if (!stillOwns()) return { status: 'canvas_changed' }
      if (!await confirmReplaceCanvas()) return { status: 'cancelled' }
      // The confirmation is asynchronous. Never replace a different or newly
      // edited canvas if the operator navigated while the dialog was open.
      if (!stillOwns()) return { status: 'canvas_changed' }

      // Capability membership can change after Proposal or while the unsaved
      // canvas confirmation is open. Re-read it after confirmation and then
      // re-check the canvas again at the final synchronous copy boundary.
      const currentCatalog = await loadAuthoringCapabilities(owner?.signal)
      if (!stillOwns()) return { status: 'canvas_changed' }
      if (currentCatalog.version !== proposalSnapshot.bindings.catalogVersion) {
        return { status: 'catalog_changed', catalog: currentCatalog }
      }
      const decision = proposalSnapshot.experienceDecision
      if (decision?.mode === 'REUSE' || decision?.mode === 'ADAPT') {
        // Re-read consent and the exact immutable source at the explicit Apply
        // boundary. A stale receipt is never a request to generate a replacement.
        let revalidated: unknown
        try {
          revalidated = await contractApi(
            'POST /ai/workflow-proposals',
            '/ai/workflow-proposals',
            {
              brief: proposalSnapshot.brief,
              catalogVersion: proposalSnapshot.bindings.catalogVersion,
              currentWorkflow: comparisonSnapshot,
              experienceEdits: decision.mode === 'ADAPT' ? decision.edits : [],
              experienceReceipt: decision,
            },
            // A caller signal skips the API wrapper's short dedup window:
            // source Apply must make a fresh read, not replay an earlier receipt.
            { guard: isPostAiWorkflowProposalsResponse, signal: owner?.signal },
          )
        } catch {
          if (!stillOwns()) return { status: 'canvas_changed' }
          addToast(t('toasts.aiResponseInvalid'), 'error')
          return { status: 'blocked' }
        }
        if (!stillOwns()) return { status: 'canvas_changed' }
        // Source-specific review matching is needed only for opt-in source Apply.
        const { jsonEquivalent } = await import('../lib/json-envelope-equality')
        if (!stillOwns()) return { status: 'canvas_changed' }
        const revalidatedSafe = isWorkflowProposalResponse(revalidated)
          && revalidated.proposal.applicable
          && await isWorkflowProposalApplySafe(revalidated)
          && jsonEquivalent(decision, revalidated.experienceDecision)
          && jsonEquivalent(proposalSnapshot.proposal.workflow, revalidated.proposal.workflow)
        if (!stillOwns()) return { status: 'canvas_changed' }
        if (!revalidatedSafe) {
          addToast(t('toasts.aiResponseInvalid'), 'error')
          return { status: 'blocked' }
        }
        if (!stillOwns()) return { status: 'canvas_changed' }
      }
      hydrateWorkflow(proposalSnapshot.proposal.workflow, { saved: false, dirty: true, saveSource: 'ai_apply' })
      setValidationIssues([])
      setAiReviewIssues([])
      addToast(t('toasts.aiProposalApplied'), 'success')
      return { status: 'applied' }
    } catch (error) {
      if (owner?.signal.aborted) return { status: 'canvas_changed' }
      throw error
    } finally {
      owner?.abort()
    }
  }, [
    addToast,
    confirmReplaceCanvas,
    getWorkflowJson,
    hydrateWorkflow,
    loadAuthoringCapabilities,
    setAiReviewIssues,
    setValidationIssues,
    t,
  ])

  const explainWorkflow = useCallback(async () => {
    const workflow = getWorkflowJson()
    const result = await api('/ai/explain-workflow', {
      method: 'POST',
      body: JSON.stringify({ workflow }),
    }) as ExplainWorkflowResponse
    if (result.error) throw new Error(result.error)
    return {
      mode: result.mode ?? 'fallback',
      explanation: result.explanation ?? t('toasts.noWorkflowExplanation'),
      model: result.model,
      aiError: result.aiError,
    }
  }, [getWorkflowJson, t])

  const reviewWorkflow = useCallback(async () => {
    setAiReviewIssues([])
    const authorityAtRequest = currentCanvasAuthority()
    const workflow = getWorkflowJson()
    const result = await api('/ai/review-workflow', {
      method: 'POST',
      body: JSON.stringify({ workflow }),
    }) as ReviewWorkflowResponse
    if (result.error) throw new Error(result.error)
    const review = result.review ?? { status: 'fail' as const, issues: [] }
    if (canvasAuthorityMatches(authorityAtRequest)) {
      setAiReviewIssues(review.issues)
    }
    return {
      mode: result.mode ?? 'fallback',
      review,
      model: result.model,
      aiError: result.aiError,
    }
  }, [getWorkflowJson, setAiReviewIssues])

  const suggestWorkflowImprovement = useCallback(async (): Promise<WorkflowImprovementResult> => {
    const workflow = getWorkflowJson()
    const result = await api('/ai/suggest-improvement', {
      method: 'POST',
      body: JSON.stringify({ workflow }),
    }) as {
      mode?: AiMode
      suggestions?: WorkflowImprovementSuggestion[]
      model?: string
      aiError?: string
      error?: string
    }
    if (result.error) throw new Error(result.error)
    return {
      mode: result.mode ?? 'fallback',
      suggestions: Array.isArray(result.suggestions) ? result.suggestions : [],
      model: result.model,
      aiError: result.aiError,
    }
  }, [getWorkflowJson])

  const applyWorkflowImprovement = useCallback(async (
    suggestion: WorkflowImprovementSuggestion,
  ): Promise<boolean> => {
    if (!await prepareCanvasReplacement()) return false
    hydrateWorkflow(suggestion.workflow, { saved: false, dirty: true, saveSource: 'ai_apply' })
    setValidationIssues([])
    setAiReviewIssues([])
    setActiveTab('inspector')
    addToast(t('toasts.aiImprovementApplied'), 'success')
    return true
  }, [
    addToast,
    hydrateWorkflow,
    prepareCanvasReplacement,
    setActiveTab,
    setAiReviewIssues,
    setValidationIssues,
    t,
  ])

  const updateEdgeCondition = useCallback((edgeId: string, condition: string) => {
    storeUpdateEdgeCondition(edgeId, condition || null)
  }, [storeUpdateEdgeCondition])

  const updateEdgeOnError = useCallback((edgeId: string, onError: boolean) => {
    storeUpdateEdgeOnError(edgeId, onError)
  }, [storeUpdateEdgeOnError])

  const useTemplate = useCallback((workflow: WorkflowDefinition) => {
    void (async () => {
      if (!await prepareCanvasReplacement()) return
      hydrateWorkflow(workflow, { saved: false, dirty: true })
      setValidationIssues([])
      setActiveTab('inspector')
    })()
  }, [
    hydrateWorkflow,
    prepareCanvasReplacement,
    setActiveTab,
    setValidationIssues,
  ])

  return {
    applyWorkflowProposal,
    applyWorkflowImprovement,
    beginWorkflowCreation,
    compileWorkflowBrief,
    confirmReplaceCanvas,
    createNewWorkflow,
    explainWorkflow,
    loadAuthoringCapabilities,
    maybeRestoreDraft,
    openWorkflow,
    openWorkflowVersion,
    proposeWorkflow,
    reviewWorkflow,
    saveWorkflow,
    suggestWorkflowImprovement,
    updateEdgeCondition,
    updateEdgeOnError,
    useTemplate,
    validateWorkflow,
  }
}
