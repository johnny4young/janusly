import { act, renderHook, waitFor } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import { api, contractApi } from '../api'
import { isGetWorkflowsVersionsVersionIdResponse } from '../lib/api-guards/operations/GetWorkflowsVersionsVersionId'
import { MalformedResponseError } from '../lib/malformed-response'
import type { ApiResponse } from '../lib/api-types.generated'
import { useWorkflowStore } from '../store'
import type {
  AuthoringCapabilityCatalog,
  WorkflowDefinition,
  WorkflowProposalResponse,
} from '../types'
import type { AppCommandsOptions } from './app-command-types'
import { useWorkflowCommands } from './useWorkflowCommands'

const mocks = vi.hoisted(() => ({
  confirm: vi.fn(async () => true),
}))

vi.mock('../api', () => ({ api: vi.fn(), contractApi: vi.fn() }))
vi.mock('../components/ConfirmDialog', () => ({
  useConfirm: () => mocks.confirm,
}))

const initialState = useWorkflowStore.getState()

const sourceWorkflow = {
  dslVersion: '1.0',
  id: 'workflow-1',
  name: 'Incident workflow',
  nodes: [{ id: 'done', type: 'noop', config: {} }],
  edges: [],
} satisfies WorkflowDefinition

const authoringCatalog: AuthoringCapabilityCatalog = {
  schemaVersion: '1',
  version: 'catalog-v1',
  builtinTools: [],
  mcpTools: [],
  triggers: [],
  credentials: [],
  subworkflows: [],
  primitives: [],
  warnings: [],
}

function validProposal(): WorkflowProposalResponse {
  return {
    mode: 'fallback',
    brief: {
      version: '1',
      objective: 'Apply the qualified workflow',
      trigger: 'manual',
      inputs: [],
      expectedOutcome: 'The workflow completes',
      externalEffects: [],
      approvals: [],
      failurePolicy: 'stop',
      examples: [],
      language: 'en',
    },
    clarifyingQuestions: [],
    bindings: {
      catalogVersion: authoringCatalog.version,
      resolved: [],
      missing: [],
      complete: true,
    },
    proposal: {
      workflow: {
        ...sourceWorkflow,
        id: 'proposal-workflow',
        name: 'Qualified proposal',
        outputs: {},
      },
      intentContract: {},
      recoveryContract: null,
      qualification: { intent: false, recovery: false, semantic: false },
      assumptions: [],
      risks: [],
      readiness: { status: 'pass', issues: [] },
      diff: {
        nodesAdded: ['done'],
        nodesRemoved: [],
        nodesChanged: [],
        edgesBefore: 0,
        edgesAfter: 0,
      },
      authorityChange: { rows: [] },
      changes: { entries: [], truncated: false },
      applicable: true,
    },
  }
}

function options(): AppCommandsOptions {
  const state = useWorkflowStore.getState()
  return {
    store: {
      addToast: state.addToast,
      bumpPlatformVersion: state.bumpPlatformVersion,
      getWorkflowJson: state.getWorkflowJson,
      hydrateWorkflow: state.hydrateWorkflow,
      markWorkflowSaved: state.markWorkflowSaved,
      newWorkflow: state.newWorkflow,
      setActiveTab: state.setActiveTab,
      updateEdgeCondition: state.updateEdgeCondition,
      updateEdgeOnError: state.updateEdgeOnError,
    } as unknown as AppCommandsOptions['store'],
    permissions: ['workflows.read', 'workflows.write', 'ai.write'],
    projectedRuns: [],
    refreshPlatform: vi.fn(async () => undefined),
    setCredentials: vi.fn(),
    projectRunSummary: vi.fn(),
    loadStatus: vi.fn(async () => undefined),
    runTransitionGuard: {} as AppCommandsOptions['runTransitionGuard'],
    runPlatformMutation: vi.fn() as AppCommandsOptions['runPlatformMutation'],
    setValidationIssues: vi.fn(),
    setAiReviewIssues: vi.fn(),
    setRunInputOpen: vi.fn(),
    setRunInputServerErrors: vi.fn(),
    setRunInputSubmitting: vi.fn(),
    setActivityRecoveryId: vi.fn(),
    setPaletteOpen: vi.fn(),
    setShortcutsOpen: vi.fn(),
    t: ((key: string) => key) as AppCommandsOptions['t'],
  }
}

beforeEach(() => {
  vi.mocked(api).mockReset()
  vi.mocked(contractApi).mockReset()
  mocks.confirm.mockReset().mockResolvedValue(true)
  useWorkflowStore.setState({
    ...initialState,
    orgId: 'org-1',
    userId: 'user-1',
    toasts: [],
  }, true)
  useWorkflowStore.getState().hydrateWorkflow({
    id: 'current-workflow',
    name: 'Current workflow',
    nodes: [],
    edges: [],
  })
})

describe('useWorkflowCommands exact workflow versions', () => {
  it('hydrates only the exact bound immutable version and updates visible provenance', async () => {
    vi.mocked(contractApi).mockResolvedValue({
      id: 'version-7',
      workflowId: 'workflow-1',
      version: 7,
      dagJson: sourceWorkflow,
    })
    const { result } = renderHook(() => useWorkflowCommands(options()))

    let opened = false
    await act(async () => {
      opened = await result.current.openWorkflowVersion(
        'workflow-1',
        'version-7',
        'ai-studio',
      )
    })

    expect(opened).toBe(true)
    expect(contractApi).toHaveBeenCalledWith(
      'GET /workflows/versions/{versionId}',
      '/workflows/versions/version-7?workflowId=workflow-1',
      undefined,
      { guard: isGetWorkflowsVersionsVersionIdResponse },
    )
    expect(useWorkflowStore.getState()).toMatchObject({
      currentWorkflowId: 'workflow-1',
      currentWorkflowName: 'Incident workflow',
      currentWorkflowSaved: true,
      currentWorkflowVersion: { id: 'version-7', version: 7 },
      workflowDirty: false,
      activeTab: 'ai-studio',
    })
  })

  it('leaves a newly edited canvas untouched when the exact read returns late', async () => {
    type ExactVersionResponse = ApiResponse<'GET /workflows/versions/{versionId}'>
    let resolveRead!: (value: ExactVersionResponse) => void
    const pendingRead = new Promise<ExactVersionResponse>(resolve => {
      resolveRead = resolve
    })
    vi.mocked(contractApi).mockImplementation((() => pendingRead) as typeof contractApi)
    const { result } = renderHook(() => useWorkflowCommands(options()))

    let openedPromise!: Promise<boolean>
    act(() => {
      openedPromise = result.current.openWorkflowVersion('workflow-1', 'version-7')
    })
    await waitFor(() => expect(contractApi).toHaveBeenCalledOnce())
    act(() => {
      useWorkflowStore.getState().setWorkflowName('Operator edit while loading')
    })
    resolveRead({
      id: 'version-7',
      workflowId: 'workflow-1',
      version: 7,
      dagJson: sourceWorkflow,
    })

    let opened = true
    await act(async () => {
      opened = await openedPromise
    })
    expect(opened).toBe(false)
    expect(useWorkflowStore.getState().currentWorkflowId).toBe('current-workflow')
    expect(useWorkflowStore.getState().currentWorkflowName).toBe('Operator edit while loading')
    expect(useWorkflowStore.getState().currentWorkflowVersion).toBeNull()
  })
})

describe('useWorkflowCommands proposal apply authority', () => {
  it('applies the synchronous snapshot even if the caller mutates its object during lazy validation', async () => {
    const proposal = validProposal()
    vi.mocked(contractApi).mockResolvedValue(authoringCatalog)
    useWorkflowStore.setState({ currentWorkflowVersion: { id: 'old-version', version: 6 } })
    const { result } = renderHook(() => useWorkflowCommands(options()))

    let applyPromise!: Promise<Awaited<ReturnType<typeof result.current.applyWorkflowProposal>>>
    act(() => {
      applyPromise = result.current.applyWorkflowProposal(proposal)
      proposal.proposal.workflow.id = 'mutated-after-apply-started'
      proposal.proposal.workflow.name = 'Mutated after Apply started'
    })

    let outcome: Awaited<typeof applyPromise> | undefined
    await act(async () => {
      outcome = await applyPromise
    })

    expect(outcome).toEqual({ status: 'applied' })
    expect(useWorkflowStore.getState()).toMatchObject({
      currentWorkflowId: 'proposal-workflow',
      currentWorkflowName: 'Qualified proposal',
      currentWorkflowVersion: null,
      workflowDirty: true,
    })
  })

  it('applies a proposal it returned without Best-of-N metadata', async () => {
    vi.mocked(contractApi).mockImplementation(async (operation) => (
      operation === 'POST /ai/workflow-proposals' ? validProposal() : authoringCatalog
    ) as never)
    const { result } = renderHook(() => useWorkflowCommands(options()))
    const proposal = await result.current.proposeWorkflow(validProposal().brief, authoringCatalog.version, 'prompt')
    expect(Object.hasOwn(proposal, 'bonBackoff')).toBe(false)
    let outcome: Awaited<ReturnType<typeof result.current.applyWorkflowProposal>> | undefined
    await act(async () => { outcome = await result.current.applyWorkflowProposal(proposal) })
    expect(outcome).toEqual({ status: 'applied' })
  })

  it('rejects Apply when the canvas changes during lazy proposal validation', async () => {
    const proposal = validProposal()
    vi.mocked(contractApi).mockResolvedValue(authoringCatalog)
    const { result } = renderHook(() => useWorkflowCommands(options()))

    let applyPromise!: ReturnType<typeof result.current.applyWorkflowProposal>
    act(() => {
      applyPromise = result.current.applyWorkflowProposal(proposal)
      useWorkflowStore.getState().setWorkflowName('Operator edit during lazy validation')
    })

    let outcome: Awaited<typeof applyPromise> | undefined
    await act(async () => {
      outcome = await applyPromise
    })

    expect(outcome).toEqual({ status: 'canvas_changed' })
    expect(useWorkflowStore.getState()).toMatchObject({
      currentWorkflowId: 'current-workflow',
      currentWorkflowName: 'Operator edit during lazy validation',
    })
    expect(contractApi).not.toHaveBeenCalled()
    expect(mocks.confirm).not.toHaveBeenCalled()
  })
})

describe('useWorkflowCommands canvas replacement authority', () => {
  it('does not create a new workflow over a canvas selected while confirmation is open', async () => {
    let resolveConfirm!: (confirmed: boolean) => void
    mocks.confirm.mockImplementationOnce(() => new Promise<boolean>((resolve) => {
      resolveConfirm = resolve
    }))
    useWorkflowStore.getState().setWorkflowName('Unsaved current workflow')
    const { result } = renderHook(() => useWorkflowCommands(options()))

    let createPromise!: ReturnType<typeof result.current.createNewWorkflow>
    act(() => {
      createPromise = result.current.createNewWorkflow()
    })
    await waitFor(() => expect(mocks.confirm).toHaveBeenCalledOnce())

    act(() => {
      useWorkflowStore.getState().hydrateWorkflow({
        id: 'workflow-selected-during-confirmation',
        name: 'Selected during confirmation',
        nodes: [],
        edges: [],
      })
      resolveConfirm(true)
    })
    await act(async () => {
      await createPromise
    })

    expect(useWorkflowStore.getState()).toMatchObject({
      currentWorkflowId: 'workflow-selected-during-confirmation',
      currentWorkflowName: 'Selected during confirmation',
    })
    expect(useWorkflowStore.getState().toasts.at(-1)).toMatchObject({
      message: 'toasts.workflowOpenFailed',
      tone: 'info',
    })
  })
})

describe('useWorkflowCommands save authority', () => {
  it('does not submit a canvas changed while its validation request is in flight', async () => {
    let resolveValidation!: (value: { valid: boolean; issues: [] }) => void
    const pendingValidation = new Promise<{ valid: boolean; issues: [] }>((resolve) => {
      resolveValidation = resolve
    })
    vi.mocked(api).mockImplementation(async (path) => {
      if (path === '/validate') return await pendingValidation
      throw new Error(`unexpected API path: ${path}`)
    })
    const { result } = renderHook(() => useWorkflowCommands(options()))

    let savePromise!: ReturnType<typeof result.current.saveWorkflow>
    act(() => {
      savePromise = result.current.saveWorkflow()
    })
    await waitFor(() => expect(api).toHaveBeenCalledWith('/validate', expect.anything()))
    act(() => {
      useWorkflowStore.getState().setWorkflowName('Edited while validation was running')
      resolveValidation({ valid: true, issues: [] })
    })
    await act(async () => {
      await savePromise
    })

    expect(api).toHaveBeenCalledTimes(1)
    expect(useWorkflowStore.getState()).toMatchObject({
      currentWorkflowName: 'Edited while validation was running',
      workflowDirty: true,
    })
  })

  it('keeps each command\'s own copy when a payload fails its generated guard', async () => {
    vi.mocked(contractApi).mockRejectedValue(new MalformedResponseError())
    const { result } = renderHook(() => useWorkflowCommands(options()))
    await expect(result.current.compileWorkflowBrief('Handle incidents')).rejects.toThrow('toasts.aiResponseInvalid')
    await act(async () => { await result.current.openWorkflow('workflow-1') })
    expect(useWorkflowStore.getState().toasts.at(-1)).toMatchObject({ message: 'apiErrors.workflows_version_malformed', tone: 'error' })
    const transport = new Error('offline')
    vi.mocked(contractApi).mockRejectedValue(transport)
    await expect(result.current.compileWorkflowBrief('Handle incidents')).rejects.toBe(transport)
  })

  it('names an applied AI proposal on its next save, then the editor', async () => {
    vi.mocked(api).mockImplementation(async (path) => {
      if (path === '/validate') return { valid: true, issues: [] }
      throw new Error(`unexpected API path: ${path}`)
    })
    let version = 0
    vi.mocked(contractApi).mockImplementation(async (operation) => {
      if (operation === 'POST /workflows/save') return { workflowId: 'proposal-workflow', versionId: `version-${++version}`, version } as never
      return authoringCatalog as never
    })
    const { result } = renderHook(() => useWorkflowCommands(options()))
    const savedSources = () => vi.mocked(contractApi).mock.calls
      .filter(([operation]) => operation === 'POST /workflows/save')
      .map(([, , body]) => (body as { source?: string }).source)

    await act(async () => { await result.current.applyWorkflowProposal(validProposal()) })
    expect(useWorkflowStore.getState().currentWorkflowSaveSource).toBe('ai_apply')
    await act(async () => { await result.current.saveWorkflow() })
    await act(async () => { await result.current.saveWorkflow() })

    expect(savedSources()).toEqual(['ai_apply', 'editor'])
  })

  it('does not mark later edits saved when an earlier save request returns', async () => {
    let resolveSave!: (value: { workflowId: string; versionId: string; version: number }) => void
    const pendingSave = new Promise<{ workflowId: string; versionId: string; version: number }>((resolve) => {
      resolveSave = resolve
    })
    vi.mocked(api).mockImplementation(async (path) => {
      if (path === '/validate') return { valid: true, issues: [] }
      throw new Error(`unexpected API path: ${path}`)
    })
    vi.mocked(contractApi).mockImplementation(async (operation) => {
      if (operation === 'POST /workflows/save') return await pendingSave as never
      throw new Error(`unexpected operation: ${operation}`)
    })
    useWorkflowStore.setState({ currentWorkflowSaveSource: 'ai_apply' })
    const { result } = renderHook(() => useWorkflowCommands(options()))

    let savePromise!: ReturnType<typeof result.current.saveWorkflow>
    act(() => {
      savePromise = result.current.saveWorkflow()
    })
    await waitFor(() => expect(contractApi).toHaveBeenCalledWith('POST /workflows/save', '/workflows/save', expect.anything(), expect.anything()))
    act(() => {
      useWorkflowStore.getState().setWorkflowName('Edited after save submission')
      resolveSave({ workflowId: 'current-workflow', versionId: 'version-8', version: 8 })
    })
    await act(async () => {
      await savePromise
    })

    expect(useWorkflowStore.getState()).toMatchObject({
      currentWorkflowName: 'Edited after save submission',
      workflowDirty: true,
    })
    expect(useWorkflowStore.getState().currentWorkflowVersion).toBeNull()
    // Save still names the next version after the one this request made.
    expect(useWorkflowStore.getState().newestSavedVersion).toEqual({ workflowId: 'current-workflow', version: 8 })
    expect(vi.mocked(contractApi).mock.calls.at(-1)?.[2]).toMatchObject({ source: 'ai_apply' })
    expect(useWorkflowStore.getState().currentWorkflowSaveSource).toBe('editor')
    expect(useWorkflowStore.getState().toasts.at(-1)).toMatchObject({
      message: 'toasts.savedVersion',
      tone: 'success',
    })
  })
})

describe('useWorkflowCommands experience Apply revalidation', () => {
  function reviewedExperience(): WorkflowProposalResponse {
    return {
      ...validProposal(),
      experienceDecision: {
        provider: 'rules', mode: 'REUSE', reason: 'exact_match',
        policyVersion: 'authoring-experience-v1', contextRevision: 'context-v1',
        catalogVersion: authoringCatalog.version, truncated: false, outcomeEvidence: 'unknown',
        draftId: 'proposal-workflow',
        source: { candidateId: 'experience', workflowId: 'saved-source', versionId: 'version-1', version: 1 },
      },
    }
  }

  it('revalidates the exact receipt before copying the reviewed draft', async () => {
    const proposal = reviewedExperience()
    vi.mocked(contractApi).mockImplementation(async (operation) => (
      operation === 'POST /ai/workflow-proposals' ? structuredClone(proposal) : authoringCatalog
    ) as never)
    const { result } = renderHook(() => useWorkflowCommands(options()))
    await act(async () => {
      expect(await result.current.applyWorkflowProposal(proposal)).toEqual({ status: 'applied' })
    })
    expect(contractApi).toHaveBeenCalledWith(
      'POST /ai/workflow-proposals', '/ai/workflow-proposals',
      expect.objectContaining({ brief: proposal.brief, experienceReceipt: proposal.experienceDecision, experienceEdits: [] }),
      expect.anything(),
    )
    expect(useWorkflowStore.getState().currentWorkflowId).toBe('proposal-workflow')
  })

  it.each(['changed source', 'changed graph', 'no longer applicable', 'failed revalidation'])('does not apply after %s', async (change) => {
    const proposal = reviewedExperience()
    vi.mocked(contractApi).mockImplementation(async (operation) => {
      if (operation !== 'POST /ai/workflow-proposals') return authoringCatalog as never
      if (change === 'failed revalidation') throw new Error('revoked')
      const fresh = structuredClone(proposal)
      if (change === 'changed source' && fresh.experienceDecision?.mode === 'REUSE') fresh.experienceDecision.source.versionId = 'different-version'
      if (change === 'changed graph') fresh.proposal.workflow.name = 'Unexpected replacement'
      if (change === 'no longer applicable') fresh.proposal.applicable = false
      return fresh as never
    })
    const { result } = renderHook(() => useWorkflowCommands(options()))
    await act(async () => {
      expect(await result.current.applyWorkflowProposal(proposal)).toEqual({ status: 'blocked' })
    })
    expect(useWorkflowStore.getState().currentWorkflowId).toBe('current-workflow')
  })

  it('does not replace a canvas edited while source revalidation is pending', async () => {
    let resolve!: (value: never) => void
    const pending = new Promise<never>((done) => { resolve = done })
    vi.mocked(contractApi).mockImplementation(async (operation) => (
      operation === 'POST /ai/workflow-proposals' ? pending : authoringCatalog as never
    ))
    const { result } = renderHook(() => useWorkflowCommands(options()))
    const proposal = reviewedExperience()
    let apply!: ReturnType<typeof result.current.applyWorkflowProposal>
    act(() => { apply = result.current.applyWorkflowProposal(proposal) })
    await waitFor(() => expect(contractApi).toHaveBeenCalledWith(
      'POST /ai/workflow-proposals', expect.anything(), expect.anything(), expect.anything(),
    ))
    act(() => {
      useWorkflowStore.getState().setWorkflowName('Edited during source revalidation')
      resolve(structuredClone(proposal) as never)
    })
    await act(async () => { expect(await apply).toEqual({ status: 'canvas_changed' }) })
    expect(useWorkflowStore.getState().currentWorkflowName).toBe('Edited during source revalidation')
  })
})
