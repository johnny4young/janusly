import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import '../styles/canvas.css'
import { api } from '../api'
import { projectVisibleEdges, projectVisibleNodes } from '../canvas-projections'
import { initI18n } from '../i18n'
import { useWorkflowStore } from '../store'
import type { ToolSchema, WorkflowDefinition } from '../types'
import { ConfirmProvider } from './ConfirmDialog'
import { CanvasWorkspace } from './CanvasWorkspace'
import { ReactFlowProvider } from '@xyflow/react'
import { WorkflowCanvas } from './WorkflowCanvas'

vi.mock('../api', async importOriginal => {
  const actual = await importOriginal<typeof import('../api')>()
  const module = { api: vi.fn() }
  return {
    ...actual,
    ...module,
    contractApi: (_operation: string, path: string, _request: unknown, options?: RequestInit) =>
      options === undefined ? module.api(path) : module.api(path, options),
  }
})

const ID = 'wf_refunds'
const trigger = { id: 'disputed', type: 'webhook_received', label: 'Charge disputed', config: { endpointKey: 'charge-disputed' } }
const triage = { id: 'triage', type: 'agent', label: 'Triage dispute', config: { goal: 'Triage', maxSteps: 4 } }
const check = { id: 'check', type: 'condition', label: 'Amount under $50?', config: { expression: 'input.amount < 5000' } }
const ask = { id: 'ask', type: 'approval', label: 'Ask finance', config: { assignee: 'finance-oncall', decisionTimeoutMs: 3_600_000, onTimeout: 'fail' } }
const refund = { id: 'refund', type: 'tool', label: 'Refund', config: { tool: 'slack.post', input: { text: 'refund' } } }
const ticket = { id: 'ticket', type: 'tool', label: 'Open a ticket', config: { tool: 'json.pick' } }

const v1: WorkflowDefinition = { id: ID, name: 'Refunds', nodes: [trigger, triage], edges: [{ from: 'disputed', to: 'triage' }] }
const v2: WorkflowDefinition = {
  id: ID,
  name: 'Refunds',
  nodes: [trigger, triage, check, ask, refund, ticket],
  edges: [
    { from: 'disputed', to: 'triage' },
    { from: 'triage', to: 'check' },
    { from: 'check', to: 'refund', condition: 'context.check.output.result === true' },
    { from: 'check', to: 'ask', condition: 'context.check.output.result === false' },
    { from: 'ask', to: 'refund' },
    { from: 'triage', to: 'ticket', onError: true },
  ],
}
const ANA = { kind: 'person' as const, id: 'ana', name: 'ana.ruiz@example.com' }
const MARCO = { kind: 'person' as const, id: 'marco', name: 'marco.diaz@example.com' }
const rows = [
  { id: 'v2-id', version: 2, workflowId: ID, createdAt: null, source: 'editor', actor: MARCO, dagJson: v2 },
  { id: 'v1-id', version: 1, workflowId: ID, createdAt: null, source: 'editor', actor: ANA, dagJson: v1 },
]
const tools = [
  { name: 'slack.post', writeSide: true },
  { name: 'json.pick', writeSide: false },
] as ToolSchema[]

function mount() {
  useWorkflowStore.getState().hydrateWorkflow(v2, { version: { id: 'v2-id', version: 2 } })
  useWorkflowStore.setState({ currentWorkflowId: ID, userId: 'dev-user', orgId: 'default' })
  const { nodes, edges } = useWorkflowStore.getState()
  return render(
    <ConfirmProvider>
      <div style={{ width: 1600, height: 900, position: 'relative' }}>
        <CanvasWorkspace
          nodes={projectVisibleNodes(nodes, new Map(), [], null)}
          edges={projectVisibleEdges(edges, null)}
          onNodesChange={vi.fn()}
          onEdgesChange={vi.fn()}
          onConnect={vi.fn()}
          onNodeClick={vi.fn()}
          onEdgeClick={vi.fn()}
          tools={tools}
        />
      </div>
    </ConfirmProvider>,
  )
}

const step = (title: string) => screen.getByText(title, { selector: '.workflow-node-title' }).closest('.workflow-node') as HTMLElement

describe('workflow step anatomy on the canvas', () => {
  beforeAll(async () => { await initI18n('en') })
  beforeEach(() => {
    vi.mocked(api).mockImplementation(async (path: string) => {
      if (path === '/org/config') return { config: [{ key: 'tools.approvalRequired', value: 'slack.post' }] }
      if (path.startsWith('/workflows/versions')) {
        const before = Number(new URL(path, 'http://localhost').searchParams.get('beforeVersion'))
        return rows.filter(row => row.version < before)
      }
      throw new Error(`Unexpected API call: ${path}`)
    })
  })
  afterEach(() => {
    cleanup()
    vi.mocked(api).mockReset()
  })

  it('fits a workflow that was opened while the canvas was hidden', async () => {
    useWorkflowStore.getState().hydrateWorkflow(v2, { version: { id: 'v2-id', version: 2 } })
    const { nodes, edges } = useWorkflowStore.getState()
    const canvas = (active: boolean) => (
      <ConfirmProvider>
        <div style={{ width: 1600, height: 900, position: 'relative', display: active ? undefined : 'none' }}>
          <CanvasWorkspace
            active={active}
            nodes={projectVisibleNodes(nodes, new Map(), [], null)}
            edges={projectVisibleEdges(edges, null)}
            onNodesChange={vi.fn()}
            onEdgesChange={vi.fn()}
            onConnect={vi.fn()}
            onNodeClick={vi.fn()}
            onEdgeClick={vi.fn()}
            tools={tools}
          />
        </div>
      </ConfirmProvider>
    )
    const view = render(canvas(false))
    await new Promise(resolve => setTimeout(resolve, 100))
    view.rerender(canvas(true))

    const frame = (await screen.findByTestId('workflow-canvas')).getBoundingClientRect()
    await waitFor(() => {
      const boxes = [...document.querySelectorAll('.react-flow__node')].map(node => node.getBoundingClientRect())
      expect(boxes).toHaveLength(6)
      for (const box of boxes) {
        expect(box.width).toBeGreaterThan(0)
        expect(box.left).toBeGreaterThanOrEqual(frame.left)
        expect(box.right).toBeLessThanOrEqual(frame.right)
        expect(box.top).toBeGreaterThanOrEqual(frame.top)
        expect(box.bottom).toBeLessThanOrEqual(frame.bottom)
      }
    })
  })

  it('names what each step does, the exact call and who last changed it, with no status on healthy steps', async () => {
    const { container } = mount()
    await waitFor(() => expect(within(step('Refund')).getByTestId('workflow-node-author')).toHaveTextContent('Marco D. · v2'))

    const read = (title: string) => {
      const node = step(title)
      return [
        within(node).queryByTestId('workflow-node-kicker')?.textContent ?? null,
        within(node).queryByTestId('workflow-node-call')?.textContent ?? null,
        within(node).queryByTestId('workflow-node-author')?.textContent ?? null,
      ]
    }
    expect(read('Charge disputed')).toEqual(['Trigger', 'charge-disputed', 'Ana R. · v1'])
    expect(read('Triage dispute')).toEqual(['Agent · reads only', 'maxSteps 4', 'Ana R. · v1'])
    expect(read('Amount under $50?')).toEqual(['Branch', 'input.amount < 5000', 'Marco D. · v2'])
    expect(read('Ask finance')).toEqual(['Asks a person · 1h', 'assignee: finance-oncall', 'Marco D. · v2'])
    expect(read('Refund')).toEqual(['Writes', 'slack.post', 'Marco D. · v2'])
    expect(read('Open a ticket')).toEqual(['On error', 'json.pick', 'Marco D. · v2'])

    expect(within(step('Refund')).getByTestId('workflow-node-needs-approval')).toHaveTextContent('needs approval')
    expect(step('Refund')).toHaveAttribute('data-tone', 'write')
    expect(step('Triage dispute')).toHaveAttribute('data-tone', 'agent')
    expect(container.querySelectorAll('.workflow-node-status')).toHaveLength(0)
    expect(container.querySelectorAll('.workflow-node p')).toHaveLength(0)

    const labels = [...container.querySelectorAll('.we-edge-label')].map(label => label.textContent).sort()
    expect(labels).toEqual(['no', 'on error', 'yes'])
    expect(container.querySelector('.react-flow__edge path[marker-end]')).toBeNull()
  })

  it('lays the flow out left to right and drops error and "no" routes under their step', async () => {
    mount()
    await waitFor(() => expect(step('Refund')).toBeInTheDocument())
    const box = (title: string) => (step(title).closest('.react-flow__node') as HTMLElement).getBoundingClientRect()
    expect(box('Triage dispute').left).toBeGreaterThan(box('Charge disputed').right)
    expect(box('Amount under $50?').left).toBeGreaterThan(box('Triage dispute').right)
    expect(box('Ask finance').left).toBeCloseTo(box('Amount under $50?').left, 0)
    expect(box('Ask finance').top).toBeGreaterThan(box('Amount under $50?').bottom)
    expect(box('Open a ticket').left).toBeCloseTo(box('Triage dispute').left, 0)
    expect(box('Refund').top).toBeCloseTo(box('Amount under $50?').top, 0)
  })

  it('credits a step edited on the canvas to the viewer as a draft', async () => {
    mount()
    await waitFor(() => expect(within(step('Refund')).getByTestId('workflow-node-author')).toHaveTextContent('Marco D. · v2'))
    act(() => {
      const { nodes } = useWorkflowStore.getState()
      useWorkflowStore.setState({ nodes: nodes.map(node => node.id === 'refund' ? { ...node, data: { ...node.data, label: 'Refund now' } } : node) })
    })
    cleanup()
    const { nodes, edges } = useWorkflowStore.getState()
    render(
      <ConfirmProvider>
        <div style={{ width: 1600, height: 900, position: 'relative' }}>
          <CanvasWorkspace nodes={projectVisibleNodes(nodes, new Map(), [], null)} edges={projectVisibleEdges(edges, null)} onNodesChange={vi.fn()} onEdgesChange={vi.fn()} onConnect={vi.fn()} onNodeClick={vi.fn()} onEdgeClick={vi.fn()} tools={tools} />
        </div>
      </ConfirmProvider>,
    )
    await waitFor(() => expect(within(step('Refund now')).getByTestId('workflow-node-author')).toHaveTextContent('You · draft'))
    expect(within(step('Ask finance')).getByTestId('workflow-node-author')).toHaveTextContent('Marco D. · v2')
  })

  it('draws the paths of a run between its steps while observing, with the handles hidden', async () => {
    useWorkflowStore.getState().hydrateWorkflow(v2, { version: { id: 'v2-id', version: 2 } })
    const { nodes, edges } = useWorkflowStore.getState()
    const { container } = render(
      <div style={{ width: 1600, height: 900, position: 'relative' }}>
        <ReactFlowProvider>
          <WorkflowCanvas mode="observe" nodes={projectVisibleNodes(nodes, new Map(), [], null)} edges={projectVisibleEdges(edges, null)} onNodesChange={vi.fn()} onEdgesChange={vi.fn()} onConnect={vi.fn()} onNodeClick={vi.fn()} onEdgeClick={vi.fn()} />
        </ReactFlowProvider>
      </div>,
    )
    await waitFor(() => expect(container.querySelectorAll('path.we-edge')).toHaveLength(6))
    const starts = new Set([...container.querySelectorAll('path.we-edge')].map(path => path.getAttribute('d')?.split(' ')[0]))
    expect(starts.size).toBeGreaterThan(3)
    const handle = container.querySelector('.workflow-handle-source') as HTMLElement
    expect(getComputedStyle(handle).opacity).toBe('0')
    expect(handle.getBoundingClientRect().width).toBeGreaterThan(0)
  })

  it('wraps long unbroken expressions inside workflow-node hint text without overflowing the node', async () => {
    const longPromptWorkflow: WorkflowDefinition = {
      id: 'wf_long_hint',
      name: 'PR Triage',
      nodes: [
        trigger,
        {
          id: 'classify',
          type: 'ai',
          label: 'Classify PR Risk',
          config: { prompt: 'Inspect {{context.on_github.output.pull_request.title}} and assign risk' },
        },
      ],
      edges: [{ from: 'disputed', to: 'classify' }],
    }
    useWorkflowStore.getState().hydrateWorkflow(longPromptWorkflow, { version: { id: 'v1-id', version: 1 } })
    const { nodes, edges } = useWorkflowStore.getState()
    render(
      <div style={{ width: 1600, height: 900, position: 'relative' }}>
        <ReactFlowProvider>
          <WorkflowCanvas
            nodes={projectVisibleNodes(nodes, new Map(), [], null)}
            edges={projectVisibleEdges(edges, null)}
            onNodesChange={vi.fn()}
            onEdgesChange={vi.fn()}
            onConnect={vi.fn()}
            onNodeClick={vi.fn()}
            onEdgeClick={vi.fn()}
          />
        </ReactFlowProvider>
      </div>,
    )
    await waitFor(() => expect(step('Classify PR Risk')).toBeInTheDocument())
    const node = step('Classify PR Risk')
    const hint = node.querySelector('.workflow-node-hint') as HTMLElement
    expect(hint).not.toBeNull()
    expect(hint.scrollWidth).toBeLessThanOrEqual(hint.clientWidth + 1)
    expect(hint.getBoundingClientRect().right).toBeLessThanOrEqual(node.getBoundingClientRect().right)
  })
})
