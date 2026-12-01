import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import type { ComponentProps } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { useWorkflowStore } from '../store'
import { deferred } from '../test/deferred'
import type { WorkflowProposalResponse } from '../types'
import { BuilderTopBar, nextVersion } from './BuilderTopBar'
import { setProposalPreview } from './proposal-preview'

const draftTest = vi.hoisted(() => ({ start: vi.fn(async () => 'run-1') }))
vi.mock('../lib/draft-test', () => ({ startDraftTest: draftTest.start }))
vi.mock('./UserMenu', () => ({ UserMenu: ({ compact }: { compact?: boolean }) => <span data-testid="user-menu" data-compact={String(compact)} /> }))
vi.mock('./WorkflowHealthBadge', () => ({ WorkflowHealthBadge: () => <span data-testid="health-badge" /> }))
vi.mock('./WorkflowReadinessBadge', () => ({
  ReadinessSummary: () => <span data-testid="readiness-summary" />,
  useWorkflowReadiness: () => ({ result: null, loading: false, error: false }),
}))

const WRITER = ['workflows.read', 'workflows.write', 'runs.start', 'ai.write']

function renderBar(overrides: Partial<ComponentProps<typeof BuilderTopBar>> = {}) {
  const props: ComponentProps<typeof BuilderTopBar> = {
    activeTab: 'inspector',
    permissions: WRITER,
    workflowName: 'Customer refunds',
    workflowId: 'wf-1',
    workflowSaved: true,
    workflowVersion: 4,
    environment: 'sandbox',
    aiHealth: null,
    docsUrl: null,
    operator: { stream: 'idle', dlq: 0, activeRuns: 0 },
    onWorkflowNameChange: vi.fn(),
    onValidate: vi.fn(),
    onSave: vi.fn(),
    onStart: vi.fn(),
    onOpenTab: vi.fn(),
    onOpenHelp: vi.fn(),
    onReadinessResult: vi.fn(),
    ...overrides,
  }
  render(<BuilderTopBar {...props} />)
  return props
}

const proposal = (added: string[]) => ({
  proposal: { diff: { nodesAdded: added, nodesChanged: ['notify'], nodesRemoved: [] } },
}) as unknown as WorkflowProposalResponse

describe('nextVersion', () => {
  it('names one past the newest saved version the canvas knows of', () => {
    expect(nextVersion(null, null)).toBe(1)
    expect(nextVersion(4, null)).toBe(5)
    expect(nextVersion(2, 7)).toBe(8)
    expect(nextVersion(9, 7)).toBe(10)
    // An AI apply leaves the canvas unsaved with no version, yet Save still adds to the workflow's history.
    expect(nextVersion(null, 7)).toBe(8)
  })
})

describe('<BuilderTopBar />', () => {
  beforeEach(() => {
    useWorkflowStore.setState({ workflowDirty: false, newestSavedVersion: null })
    draftTest.start.mockClear()
  })
  afterEach(() => setProposalPreview(null))

  it('leads back to Workflows and names the workflow', () => {
    const { onOpenTab } = renderBar()
    fireEvent.click(screen.getByTestId('builder-breadcrumb-workflows'))
    expect(onOpenTab).toHaveBeenCalledWith('workflows')
    expect(screen.getByRole('textbox', { name: 'Name' })).toHaveValue('Customer refunds')
    expect(screen.getByTestId('user-menu')).toHaveAttribute('data-compact', 'true')
  })

  it('says what the canvas holds: a saved version, a draft of it, and the proposal on top', () => {
    renderBar()
    const chip = screen.getByTestId('builder-chip')
    expect(chip).toHaveTextContent(/^v4$/)
    expect(chip).toHaveAttribute('data-state', 'saved')

    act(() => useWorkflowStore.setState({ workflowDirty: true }))
    expect(chip).toHaveTextContent(/^Draft · v4$/)
    expect(chip).toHaveAttribute('data-state', 'draft')

    act(() => setProposalPreview(proposal(['amount_check', 'ask_finance'])))
    expect(chip).toHaveTextContent(/^Draft · v4 \+ 3 proposed changes$/)
    expect(chip).toHaveAttribute('data-state', 'proposal')
  })

  it('calls a never-saved canvas a draft and saves it as v1', () => {
    renderBar({ workflowSaved: false, workflowVersion: null })
    expect(screen.getByTestId('builder-chip')).toHaveTextContent(/^Draft$/)
    expect(screen.getByTestId('builder-save')).toHaveTextContent('Save as v1')
  })

  it('names the version Save makes from the newest version read for this workflow', () => {
    useWorkflowStore.getState().noteSavedVersion('other', 40)
    renderBar({ workflowVersion: 2 })
    expect(screen.getByTestId('builder-save')).toHaveTextContent('Save as v3')
    act(() => useWorkflowStore.getState().noteSavedVersion('wf-1', 7))
    expect(screen.getByTestId('builder-save')).toHaveTextContent('Save as v8')
  })

  it('runs one action at a time and keeps the others disabled until it settles', async () => {
    const save = deferred()
    const onSave = vi.fn(() => save.promise)
    renderBar({ onSave })
    const saveButton = screen.getByTestId('builder-save')

    fireEvent.click(saveButton)
    fireEvent.click(saveButton)
    expect(onSave).toHaveBeenCalledTimes(1)
    await waitFor(() => expect(saveButton).toHaveAttribute('aria-busy', 'true'))
    for (const id of ['builder-validate', 'builder-test-draft', 'builder-run']) {
      expect(screen.getByTestId(id)).toBeDisabled()
    }

    await act(async () => { save.resolve() })
    await waitFor(() => expect(saveButton).not.toBeDisabled())
    expect(screen.getByTestId('builder-run')).not.toBeDisabled()
  })

  it('tests the draft in validation mode', async () => {
    renderBar()
    expect(screen.getByTestId('builder-test-draft')).toHaveTextContent(/^Test draft\s*· writes skipped$/)
    fireEvent.click(screen.getByTestId('builder-test-draft'))
    await waitFor(() => expect(draftTest.start).toHaveBeenCalledOnce())
  })

  it('disables what the viewer may not do', () => {
    renderBar({ permissions: ['workflows.read'] })
    for (const id of ['builder-validate', 'builder-test-draft', 'builder-save', 'builder-run']) {
      expect(screen.getByTestId(id)).toBeDisabled()
    }
    expect(screen.getByRole('textbox', { name: 'Name' })).toBeDisabled()
  })

  it('keeps readiness, score, mode and AI under Workflow details', () => {
    const { onOpenTab } = renderBar({ environment: 'production' })
    const trigger = screen.getByRole('button', { name: 'Workflow details' })
    fireEvent.click(trigger)
    const popover = screen.getByRole('dialog', { name: 'Workflow details' })
    expect(trigger).toHaveAttribute('aria-expanded', 'true')
    expect(within(popover).getByTestId('readiness-summary')).toBeInTheDocument()
    expect(within(popover).getByTestId('health-badge')).toBeInTheDocument()
    expect(within(popover).getByTestId('builder-details-mode')).toHaveTextContent('Production')

    fireEvent.click(within(popover).getByTestId('builder-details-ai'))
    expect(onOpenTab).toHaveBeenCalledWith('ai-studio')
    expect(screen.queryByRole('dialog', { name: 'Workflow details' })).toBeNull()

    fireEvent.click(trigger)
    fireEvent.keyDown(document, { key: 'Escape' })
    expect(screen.queryByRole('dialog', { name: 'Workflow details' })).toBeNull()
    expect(trigger).toHaveFocus()
  })

  it('leaves readiness out where it does not run', () => {
    renderBar({ activeTab: 'ai-studio' })
    fireEvent.click(screen.getByRole('button', { name: 'Workflow details' }))
    expect(screen.queryByTestId('readiness-summary')).toBeNull()
  })
})
