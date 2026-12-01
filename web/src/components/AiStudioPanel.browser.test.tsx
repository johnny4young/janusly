/**
 * Real-Chromium coverage for AI Studio provider guidance and authoring status.
 */

import { fireEvent, render, screen } from '@testing-library/react'
import { page } from 'vitest/browser'
import { afterEach, describe, expect, it, vi } from 'vitest'
import type {
  AuthoringCapabilityCatalog,
  ReviewFindings,
  WorkflowBriefCompilation,
  WorkflowProposalResponse,
} from '../types'
import { initI18n } from '../i18n'
import { contrastRatio } from '../test/contrast'
import { AiStudioPanel } from './AiStudioPanel'

const catalog = {
  schemaVersion: '1',
  version: 'browser-catalog',
  builtinTools: [],
  mcpTools: [],
  triggers: [{ id: 'manual', requiredConfig: [] }],
  credentials: [],
  subworkflows: [],
  primitives: [],
  warnings: [],
} as AuthoringCapabilityCatalog

const compilation: WorkflowBriefCompilation = {
  mode: 'deterministic',
  complete: true,
  clarifyingQuestions: [],
  brief: {
    version: '1',
    objective: 'Check an order',
    trigger: 'manual',
    inputs: [],
    expectedOutcome: 'Order checked',
    externalEffects: [],
    approvals: [],
    failurePolicy: 'stop',
    examples: [],
    language: 'en',
  },
}

function proposal(): WorkflowProposalResponse {
  return {
    mode: 'ai',
    brief: compilation.brief,
    clarifyingQuestions: [],
    bindings: {
      catalogVersion: catalog.version,
      resolved: [],
      missing: [],
      complete: true,
    },
    proposal: {
      workflow: { id: 'sample', name: 'Budget-aware workflow', nodes: [], edges: [] },
      intentContract: {},
      recoveryContract: null,
      qualification: { intent: false, recovery: false, semantic: false },
      assumptions: [],
      risks: [],
      readiness: { status: 'pass', issues: [] },
      diff: { nodesAdded: [], nodesRemoved: [], nodesChanged: [], edgesBefore: 0, edgesAfter: 0 },
      authorityChange: { rows: [] }, changes: { entries: [], truncated: false },
      applicable: true,
    },
  }
}

function panelProps(overrides: Partial<Parameters<typeof AiStudioPanel>[0]> = {}): Parameters<typeof AiStudioPanel>[0] {
  return {
    health: null,
    workflowName: 'Sample workflow',
    onLoadAuthoringCapabilities: vi.fn(async () => catalog),
    onCompileWorkflowBrief: vi.fn(async () => compilation),
    onProposeWorkflow: vi.fn(async () => proposal()),
    onApplyWorkflowProposal: vi.fn(async () => ({ status: 'applied' as const })),
    onExplainWorkflow: vi.fn(async () => ({ mode: 'fallback' as const, explanation: '' })),
    onReviewWorkflow: vi.fn(async () => ({
      mode: 'fallback' as const,
      review: { status: 'pass', issues: [] } as ReviewFindings,
    })),
    actionRequest: null,
    onSuggestWorkflowImprovement: vi.fn(async () => ({ mode: 'fallback' as const, suggestions: [] })),
    onApplyWorkflowImprovement: vi.fn(async () => true),
    onViewCanvas: vi.fn(),
    onOpenRuns: vi.fn(),
    onOpenTemplates: vi.fn(),
    ...overrides,
  }
}

/** Builds a proposal inside a 440 px rail at desktop width and returns the review. */
async function openReviewInRail(overrides: Partial<Parameters<typeof AiStudioPanel>[0]> = {}) {
  await page.viewport(1440, 900)
  const view = render(
    <aside className="workspace-panel" style={{ width: 440, height: 520 }}>
      <div className="workspace-panel-stack"><AiStudioPanel {...panelProps(overrides)} /></div>
    </aside>,
  )
  await screen.findByTestId('capability-catalog-summary')
  fireEvent.click(screen.getByRole('button', { name: /Compile intent brief/i }))
  await screen.findByTestId('intent-brief')
  fireEvent.click(screen.getByRole('button', { name: /Build proposal/i }))
  const review = await screen.findByTestId('workflow-proposal')
  return { rail: view.container.querySelector<HTMLElement>('.workspace-panel')!, review }
}

describe('<AiStudioPanel /> provider guidance (browser)', () => {
  afterEach(async () => {
    initI18n('en')
    await page.viewport(414, 896)
  })

  it('renders visible Anthropic guidance in English local mode', async () => {
    render(<AiStudioPanel {...panelProps()} />)

    const detail = await screen.findByText(/Set ANTHROPIC_API_KEY for the Janusly process/i)
    expect(detail.getBoundingClientRect().height).toBeGreaterThan(0)
    expect(getComputedStyle(detail).display).not.toBe('none')
    expect(screen.getByText('Anthropic key configured')).toBeInTheDocument()
    expect(screen.queryByText(/OPENAI_API_KEY/i)).not.toBeInTheDocument()
  })

  it('renders visible Anthropic guidance in Spanish local mode', async () => {
    initI18n('es')
    render(<AiStudioPanel {...panelProps()} />)

    const detail = await screen.findByText(/Configura ANTHROPIC_API_KEY para el proceso Janusly/i)
    expect(detail.getBoundingClientRect().height).toBeGreaterThan(0)
    expect(getComputedStyle(detail).display).not.toBe('none')
    expect(screen.getByText('Clave de Anthropic configurada')).toBeInTheDocument()
    expect(screen.queryByText(/OPENAI_API_KEY/i)).not.toBeInTheDocument()
  })

  it.each(['en', 'es'] as const)('keeps a one-row stepper inside the side panel without the brand tile (%s)', async (locale) => {
    initI18n(locale)
    const { container } = render(
      <div style={{ width: 327 }}>
        <AiStudioPanel {...panelProps()} />
      </div>,
    )
    await screen.findByTestId('capability-catalog-summary')

    expect(container.querySelector('.ai-studio-hero svg')).toBeNull()
    const stepper = screen.getByTestId('ai-authoring-steps')
    const steps = [...stepper.children] as HTMLElement[]
    expect(steps).toHaveLength(4)
    const tops = new Set(steps.map((step) => Math.round(step.getBoundingClientRect().top)))
    expect(tops.size).toBe(1)
    expect(stepper.scrollWidth).toBeLessThanOrEqual(stepper.clientWidth)
    for (const label of stepper.querySelectorAll('strong')) {
      const range = document.createRange()
      range.selectNodeContents(label)
      expect(range.getBoundingClientRect().right).toBeLessThanOrEqual(stepper.getBoundingClientRect().right)
    }
  })

  it('marks the first incomplete stage as current as authoring advances', async () => {
    render(<AiStudioPanel {...panelProps()} />)
    await screen.findByTestId('capability-catalog-summary')
    const current = () => screen.getByTestId('ai-authoring-steps').querySelector('[aria-current="step"]')

    expect(current()).toHaveTextContent('Intent brief')
    const badge = current()!.querySelector('span')!
    const badgeStyles = getComputedStyle(badge)
    expect(contrastRatio(badgeStyles.color, badgeStyles.backgroundColor)).toBeGreaterThanOrEqual(4.5)

    fireEvent.click(screen.getByRole('button', { name: /Compile intent brief/i }))
    await screen.findByTestId('intent-brief')
    expect(current()).toHaveTextContent('Capability binding')

    fireEvent.click(screen.getByRole('button', { name: /Build proposal/i }))
    await screen.findByTestId('workflow-proposal')
    // The review replaces the stages and names its own step.
    expect(screen.queryByTestId('ai-authoring-steps')).toBeNull()
    expect(screen.getByText(/^Step 3 of 4/)).toHaveTextContent('Step 3 of 4 · Review the proposal, then apply')
  })

  it('lays the review flat on a full-height rail with its actions pinned to the foot', async () => {
    const { rail, review } = await openReviewInRail()
    const railStyle = getComputedStyle(rail)
    expect(railStyle.borderLeftWidth).toBe('1px')
    expect(railStyle.borderTopWidth).toBe('0px')
    const reviewStyle = getComputedStyle(review)
    expect(reviewStyle.boxShadow).toBe('none')
    expect(reviewStyle.borderTopWidth).toBe('0px')

    const actions = screen.getByRole('group', { name: 'Review proposal' })
    expect(actions).toBe(screen.getByTestId('proposal-review-actions'))
    expect(review).not.toContainElement(actions)
    const atFoot = () => Math.abs(actions.getBoundingClientRect().bottom - rail.getBoundingClientRect().bottom) <= 1
    expect(rail.scrollHeight).toBeGreaterThan(rail.clientHeight)
    expect(atFoot()).toBe(true)
    rail.scrollTop = rail.scrollHeight / 3
    expect(atFoot()).toBe(true)
    const apply = screen.getByRole('button', { name: /Apply to canvas/i })
    const revise = screen.getByRole('button', { name: /Ask for a revision/i })
    expect(Math.round(apply.getBoundingClientRect().top)).toBe(Math.round(revise.getBoundingClientRect().top))
  })

  it('scrolls an opened diff above the pinned actions', async () => {
    const changed = proposal()
    const ids = ['a', 'b', 'c', 'd', 'e', 'f']
    changed.proposal.workflow.nodes = ids.map(id => ({ id, type: 'noop', label: `Step ${id}`, config: {} })) as typeof changed.proposal.workflow.nodes
    changed.proposal.changes = { truncated: false, entries: ids.map(id => ({
      kind: 'step_changed' as const, nodeId: id, nodeType: 'noop', label: `Step ${id}`, upstream: [], fieldsTruncated: false,
      fields: [{ path: 'config.note', before: '"old"', after: '"new"', masked: false }],
    })) }
    await openReviewInRail({ onProposeWorkflow: vi.fn(async () => changed) })
    fireEvent.click(screen.getByRole('button', { name: 'Show what changes in Step f' }))
    const diff = screen.getByTestId('proposal-diff-f').getBoundingClientRect()
    const actions = screen.getByTestId('proposal-review-actions').getBoundingClientRect()
    expect(diff.height).toBeGreaterThan(0)
    expect(diff.bottom).toBeLessThanOrEqual(actions.top)
  })

  it('renders visible Best-of-N backoff with accessible AI status contrast', async () => {
    const backedOff = proposal()
    backedOff.bonBackoff = { from: 4, to: 1 }
    render(
      <AiStudioPanel
        {...panelProps({
          health: {
            enabled: true,
            provider: 'anthropic',
            model: 'claude-haiku-4-5-20251001',
            timeoutMs: 30_000,
            maxRetries: 0,
          },
          onProposeWorkflow: vi.fn(async () => backedOff),
        })}
      />,
    )

    await screen.findByTestId('capability-catalog-summary')
    fireEvent.click(screen.getByRole('button', { name: /Compile intent brief/i }))
    await screen.findByTestId('intent-brief')
    fireEvent.click(screen.getByRole('button', { name: /Build proposal/i }))

    const notice = await screen.findByTestId('ai-candidate-backoff')
    expect(notice.getBoundingClientRect().height).toBeGreaterThan(0)
    expect(getComputedStyle(notice).display).not.toBe('none')
    expect(notice).toHaveTextContent('evaluated 1 of 4 candidates')

    const status = notice.querySelector<HTMLElement>('.ui-status-summary')!
    const title = getComputedStyle(notice.querySelector<HTMLElement>('.ui-status-summary__title')!)
    expect(contrastRatio(title.color, getComputedStyle(status).backgroundColor)).toBeGreaterThanOrEqual(4.5)
  })
})
