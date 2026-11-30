import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest'
import '../styles/canvas.css'
import { projectVisibleEdges, projectVisibleNodes } from '../canvas-projections'
import { initI18n } from '../i18n'
import { useWorkflowStore } from '../store'
import { workflowProposal } from '../test/ai-studio-fixtures'
import type { WorkflowDefinition } from '../types'
import { setProposalPreview, useProposalPreview } from './proposal-preview'
import { CanvasWorkspace } from './CanvasWorkspace'

const current: WorkflowDefinition = {
  id: 'wf_live',
  name: 'Refunds',
  nodes: [
    { id: 'tick', type: 'schedule', label: 'Charge disputed', config: {} },
    { id: 'refund', type: 'noop', label: 'Refund', config: {} },
  ],
  edges: [{ from: 'tick', to: 'refund' }],
  ui: { positions: { tick: { x: 0, y: 0 }, refund: { x: 0, y: 220 } } },
}

function proposal() {
  const response = workflowProposal()
  response.proposal.workflow = {
    ...current,
    nodes: [
      { id: 'tick', type: 'schedule', label: 'Charge disputed', config: {} },
      { id: 'ask', type: 'approval', label: 'Ask finance', config: {} },
      { id: 'refund', type: 'tool', label: 'Refund', config: { tool: 'http.request' } },
    ],
    edges: [{ from: 'tick', to: 'ask' }, { from: 'ask', to: 'refund' }],
    ui: { positions: { tick: { x: 0, y: 0 }, ask: { x: 0, y: 220 }, refund: { x: 0, y: 440 } } },
  }
  response.proposal.diff = { nodesAdded: ['ask'], nodesChanged: ['refund'], nodesRemoved: [], edgesBefore: 1, edgesAfter: 2 }
  return response
}

function mount() {
  useWorkflowStore.getState().hydrateWorkflow(current)
  const { nodes, edges } = useWorkflowStore.getState()
  const onNodeClick = vi.fn()
  const onNodesChange = vi.fn()
  const view = render(
    <div style={{ width: 1024, height: 720, position: 'relative' }}>
      <CanvasWorkspace
        nodes={projectVisibleNodes(nodes, new Map(), [], null)}
        edges={projectVisibleEdges(edges, null)}
        onNodesChange={onNodesChange}
        onEdgesChange={vi.fn()}
        onConnect={vi.fn()}
        onNodeClick={onNodeClick}
        onEdgeClick={vi.fn()}
        onAddNode={vi.fn()}
      />
    </div>,
  )
  return { ...view, onNodeClick, onNodesChange }
}

const proposed = (container: HTMLElement, mark: string) => container.querySelectorAll(`.workflow-node[data-proposal="${mark}"]`)

describe('CanvasWorkspace with an AI proposal under review', () => {
  beforeAll(async () => { await initI18n('en') })
  afterEach(() => {
    cleanup()
    act(() => setProposalPreview(null))
  })

  it('draws proposed steps dashed and tagged, read-only, until hidden with G', async () => {
    const { container } = mount()
    await waitFor(() => expect(container.querySelector('.react-flow__node')).not.toBeNull())
    expect(screen.getByRole('button', { name: 'Add step' })).toBeInTheDocument()

    act(() => setProposalPreview(proposal()))
    await waitFor(() => expect(proposed(container, 'added')).toHaveLength(1))
    const added = proposed(container, 'added')[0] as HTMLElement
    expect(getComputedStyle(added).borderStyle).toBe('dashed')
    expect(added).toHaveTextContent('+ new')
    expect(added).toHaveTextContent('Proposed by Janusly AI')
    expect(proposed(container, 'changed')[0]).toHaveTextContent('~ changed')
    expect(container.querySelector('[aria-label="Step: Ask finance. Proposed new step"]')).not.toBeNull()
    await waitFor(() => expect(container.querySelector('.we-edge[data-proposal="added"]')).not.toBeNull())
    expect(container.querySelector('.we-edge[data-proposal="removed"]')).not.toBeNull()
    expect(screen.getByTestId('canvas-proposal-banner')).toHaveTextContent('Janusly AI proposes 2 changes')
    expect(screen.queryByRole('button', { name: 'Add step' })).toBeNull()

    fireEvent.keyDown(document.body, { key: 'g' })
    await waitFor(() => expect(proposed(container, 'added')).toHaveLength(0))
    expect(useProposalPreview.getState().hidden).toBe(true)
    expect(screen.getByTestId('canvas-proposal-toggle')).toHaveTextContent('Show')
    expect(screen.getByRole('button', { name: 'Add step' })).toBeInTheDocument()

    fireEvent.click(screen.getByTestId('canvas-proposal-toggle'))
    await waitFor(() => expect(proposed(container, 'added')).toHaveLength(1))
  })

  it('ignores G while typing and node clicks on the drawn proposal', async () => {
    const { container, onNodeClick, onNodesChange } = mount()
    await waitFor(() => expect(container.querySelector('.react-flow__node')).not.toBeNull())
    onNodesChange.mockClear()
    act(() => setProposalPreview(proposal()))
    await waitFor(() => expect(proposed(container, 'added')).toHaveLength(1))
    const input = document.createElement('input')
    document.body.append(input)
    try {
      fireEvent.keyDown(input, { key: 'g' })
      expect(useProposalPreview.getState().hidden).toBe(false)
    } finally {
      input.remove()
    }
    fireEvent.click(proposed(container, 'added')[0])
    expect(onNodeClick).not.toHaveBeenCalled()
    expect(onNodesChange).not.toHaveBeenCalled()
  })

  it('returns to the live graph once the proposal is dropped', async () => {
    const { container } = mount()
    act(() => setProposalPreview(proposal()))
    await waitFor(() => expect(proposed(container, 'added')).toHaveLength(1))
    act(() => setProposalPreview(null))
    await waitFor(() => expect(screen.queryByTestId('canvas-proposal-banner')).toBeNull())
    expect(container.querySelectorAll('.workflow-node[data-proposal]')).toHaveLength(0)
    expect(container.querySelectorAll('.react-flow__node')).toHaveLength(2)
  })

  it('shows every proposed step on the minimap, though the review never stores node sizes', async () => {
    const { container } = mount()
    const large = proposal()
    const extra = ['one', 'two', 'three', 'four'].map(id => ({ id, type: 'noop', label: id, config: {} }))
    large.proposal.workflow = { ...large.proposal.workflow, nodes: [...large.proposal.workflow.nodes, ...extra], ui: undefined }
    large.proposal.diff = { ...large.proposal.diff, nodesAdded: ['ask', ...extra.map(node => node.id)] }
    act(() => setProposalPreview(large))
    await waitFor(() => expect(container.querySelectorAll('.react-flow__minimap-node')).toHaveLength(7))
  })
})
