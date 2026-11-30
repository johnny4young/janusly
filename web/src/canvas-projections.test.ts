import { describe, expect, it } from 'vitest'
import { branchAnswer, getRunWorkflowSnapshot, layoutSteps, targetsOnlyReachedBy, projectVisibleEdges, projectVisibleNodes, workflowToGraph } from './canvas-projections'
import type { WorkflowGraphEdge, WorkflowGraphNode } from './types'

const baseEdge = (id: string, extra: Partial<WorkflowGraphEdge> = {}): WorkflowGraphEdge => ({
  id,
  source: `${id}-src`,
  target: `${id}-tgt`,
  data: {},
  ...extra,
})

const baseNode = (id: string, type = 'http', extra: Partial<WorkflowGraphNode> = {}): WorkflowGraphNode => ({
  id,
  position: { x: 0, y: 0 },
  data: { label: '', type, config: {} },
  ...extra,
})

describe('getRunWorkflowSnapshot', () => {
  const validWorkflow = {
    id: 'wf-valid',
    name: 'Valid workflow',
    inputs: {
      type: 'object',
      properties: { invoiceId: { type: 'string' } },
      required: ['invoiceId'],
    },
    outputs: { result: '{{context.finish.output}}' },
    ui: { positions: { finish: { x: 240, y: 90 } } },
    nodes: [{ id: 'finish', type: 'noop', label: 'Finish billing', config: {} }],
    edges: [],
  }

  it('accepts the complete workflow shape used by drafts and run snapshots', () => {
    expect(getRunWorkflowSnapshot({ workflow: validWorkflow })).toBe(validWorkflow)
  })

  it('accepts the closed template policy and rejects malformed historical values', () => {
    const strict = { ...validWorkflow, templatePolicy: 'strict' }
    expect(getRunWorkflowSnapshot({ workflow: strict })).toBe(strict)
    expect(getRunWorkflowSnapshot({ workflow: { ...validWorkflow, templatePolicy: 'warn' } })).toBeNull()
  })

  it.each([
    { ...validWorkflow, id: '' },
    { ...validWorkflow, name: 42 },
    { ...validWorkflow, dslVersion: '2.0' },
    { ...validWorkflow, metadata: null },
    { ...validWorkflow, metadata: { description: 42 } },
    { ...validWorkflow, metadata: { tags: [''] } },
    { ...validWorkflow, inputs: { type: 'object', properties: { invoiceId: null } } },
    { ...validWorkflow, inputs: { type: 'date' } },
    { ...validWorkflow, outputs: { result: null } },
    { ...validWorkflow, ui: { positions: { finish: { x: Number.NaN, y: 0 } } } },
    { ...validWorkflow, ui: { positions: { missing: { x: 0, y: 0 } } } },
    { ...validWorkflow, nodes: [{ id: 'finish', type: 'noop', label: 'x'.repeat(81), config: {} }] },
    { ...validWorkflow, nodes: [{ id: 'finish', type: 'noop', label: `${' '.repeat(80)}x`, config: {} }] },
    { ...validWorkflow, edges: [{ id: '', from: 'finish', to: 'finish' }] },
    { ...validWorkflow, edges: [{ from: 'finish', to: 'finish', condition: '' }] },
    { ...validWorkflow, edges: [{ from: 'finish', to: 'finish', onError: 'false' }] },
  ])('rejects a malformed top-level or input/output shape', workflow => {
    expect(getRunWorkflowSnapshot({ workflow })).toBeNull()
  })

  it('does not invent a position-count cap absent from the canonical workflow contract', () => {
    const nodes = Array.from({ length: 10_001 }, (_, index) => ({
      id: `node-${index}`,
      type: 'noop',
      config: {},
    }))
    const positions = Object.fromEntries(nodes.map((node, index) => [node.id, { x: index, y: index }]))
    const workflow = { nodes, edges: [], ui: { positions } }

    expect(getRunWorkflowSnapshot({ workflow })).toBe(workflow)
  })

  it('shares the 512-node recursive input-schema boundary with Go', () => {
    const properties = Object.fromEntries(Array.from({ length: 511 }, (_, index) => [
      `field-${index}`,
      { type: 'string' },
    ]))
    const atLimit = { ...validWorkflow, inputs: { type: 'object', properties } }
    expect(getRunWorkflowSnapshot({ workflow: atLimit })).toBe(atLimit)

    const overLimit = {
      ...validWorkflow,
      inputs: {
        type: 'object',
        properties: { ...properties, extra: { type: 'string' } },
      },
    }
    expect(getRunWorkflowSnapshot({ workflow: overLimit })).toBeNull()
  })
})

describe('projectVisibleEdges', () => {
  it('sets type, animated, and hasCondition based on the data.condition flag', () => {
    const edges = [
      baseEdge('a', { data: { condition: 'x > 0' } }),
      baseEdge('b', { data: {} }),
    ]
    const [withCondition, withoutCondition] = projectVisibleEdges(edges, null)
    expect(withCondition.type).toBe('workflowEdge')
    expect(withCondition.animated).toBe(true)
    expect((withCondition.data as { hasCondition?: boolean }).hasCondition).toBe(true)
    expect(withoutCondition.animated).toBe(false)
    expect((withoutCondition.data as { hasCondition?: boolean }).hasCondition).toBe(false)
  })

  it('flags only the edge matching selectedEdgeId as selected', () => {
    const edges = [baseEdge('a'), baseEdge('b'), baseEdge('c')]
    const projected = projectVisibleEdges(edges, 'b')
    expect(projected.map((e) => e.selected)).toEqual([false, true, false])
  })

  it('produces deeply equal output when called twice with the same inputs', () => {
    const edges = [baseEdge('a'), baseEdge('b', { data: { condition: 'y < 5' } })]
    expect(projectVisibleEdges(edges, 'a')).toEqual(projectVisibleEdges(edges, 'a'))
  })

  it('does NOT carry a label string — the condition label is resolved inside WorkflowEdge', () => {
    const edges = [baseEdge('a', { data: { condition: 'z !== null' } })]
    const [projected] = projectVisibleEdges(edges, null)
    // The projection must not embed a locale-dependent label; that
    // would leak `t` into the upstream memo's dep array.
    expect((projected as { label?: unknown }).label).toBeUndefined()
  })

  it('omits style and arrowheads: a thin path reads left to right', () => {
    const [first] = projectVisibleEdges([baseEdge('a')], 'a')
    expect((first as { style?: unknown }).style).toBeUndefined()
    expect(first.markerEnd).toBeUndefined()
    expect(first.sourceHandle).toBeUndefined()
  })

  it('draws error routes and a branch\'s no downward, from the bottom anchor to the top one', () => {
    const edges = [
      { ...baseEdge('err'), data: { onError: true } },
      { ...baseEdge('no'), source: 'gate', data: { condition: 'context.gate.output.result === false' } },
      { ...baseEdge('yes'), source: 'gate', data: { condition: 'context.gate.output.result' } },
    ]
    expect(projectVisibleEdges(edges, null).map(edge => [edge.id, edge.sourceHandle, edge.targetHandle])).toEqual([
      ['err', 'down', 'down-in'],
      ['no', 'down', 'down-in'],
      ['yes', undefined, undefined],
    ])
  })
})

describe('workflowToGraph', () => {
  it('lays steps out left to right by longest path, siblings a row apart', () => {
    const graph = workflowToGraph({
      id: 'billing',
      nodes: [
        { id: 'start', type: 'noop', config: {} },
        { id: 'left', type: 'http', config: {} },
        { id: 'right', type: 'ai', config: {} },
        { id: 'finish', type: 'approval', config: {} },
      ],
      edges: [
        { from: 'start', to: 'left' },
        { from: 'start', to: 'right' },
        { from: 'left', to: 'finish' },
        { from: 'right', to: 'finish' },
      ],
    })

    expect(graph.nodes.map(node => ({ id: node.id, position: node.position }))).toEqual([
      { id: 'start', position: { x: 80, y: 80 } },
      { id: 'left', position: { x: 340, y: 80 } },
      { id: 'right', position: { x: 340, y: 270 } },
      { id: 'finish', position: { x: 600, y: 80 } },
    ])
    expect(graph.edges.map(edge => [edge.source, edge.target])).toEqual([
      ['start', 'left'],
      ['start', 'right'],
      ['left', 'finish'],
      ['right', 'finish'],
    ])
  })

  it('keeps cyclic nodes visible because layout never drops persisted evidence', () => {
    const graph = workflowToGraph({
      nodes: [
        { id: 'a', type: 'noop', config: {} },
        { id: 'b', type: 'noop', config: {} },
      ],
      edges: [{ from: 'a', to: 'b' }, { from: 'b', to: 'a' }],
    })
    expect(graph.nodes.map(node => node.position)).toEqual([
      { x: 80, y: 80 },
      { x: 340, y: 80 },
    ])
  })

  it('restores persisted positions and custom labels while falling back per node', () => {
    const graph = workflowToGraph({
      nodes: [
        { id: 'placed', type: 'noop', label: 'Review invoice', config: {} },
        { id: 'fallback', type: 'http', config: {} },
      ],
      edges: [],
      ui: { positions: { placed: { x: 777, y: 333 } } },
    })

    expect(graph.nodes[0].position).toEqual({ x: 777, y: 333 })
    expect(graph.nodes[0].data.label).toBe('Review invoice')
    expect(graph.nodes[1].position).toEqual({ x: 80, y: 80 })
    expect(graph.nodes[1].data.label).toBe('')
  })

  it('preserves contract edge ids while keeping React Flow ids unique', () => {
    const graph = workflowToGraph({
      nodes: [
        { id: 'start', type: 'noop', config: {} },
        { id: 'middle', type: 'noop', config: {} },
        { id: 'finish', type: 'noop', config: {} },
      ],
      edges: [
        { id: 'route', from: 'start', to: 'middle' },
        { id: 'route', from: 'middle', to: 'finish' },
      ],
    })

    expect(graph.edges.map(edge => edge.id)).toEqual(['route', 'e1'])
    expect(graph.edges.map(edge => edge.data?.contractId)).toEqual(['route', 'route'])
  })
})

describe('projectVisibleNodes', () => {
  it('reads status from the statusMap and falls back to pending when missing', () => {
    const nodes = [baseNode('a'), baseNode('b'), baseNode('c')]
    const statusMap = new Map<string, 'pending' | 'running'>([
      ['a', 'running'],
      ['b', 'pending'],
    ])
    const projected = projectVisibleNodes(nodes, statusMap, [], null)
    expect(projected.map((n) => (n.data as { status?: string }).status)).toEqual(['running', 'pending', 'pending'])
  })

  it('flags hasValidationError on nodes that appear in the issue list', () => {
    const nodes = [baseNode('a'), baseNode('b')]
    const issues = [{ nodeId: 'b' }]
    const projected = projectVisibleNodes(nodes, new Map(), issues, null)
    expect((projected[0].data as { hasValidationError?: boolean }).hasValidationError).toBe(false)
    expect((projected[1].data as { hasValidationError?: boolean }).hasValidationError).toBe(true)
  })

  it('does NOT pre-resolve label or helper — WorkflowStepNode reads getNodeLabel/getNodeHelper at render time', () => {
    const nodes = [baseNode('a', 'http')]
    const [projected] = projectVisibleNodes(nodes, new Map(), [], null)
    // The projection inherits `data.label` from the input via the spread,
    // but does not OVERWRITE it with a t()-resolved string. Inputs from
    // the editor carry `label: ''` (empty), so the WorkflowStepNode
    // fallback resolves the label via `getNodeLabel(type)` at render
    // time, which lets the locale-runtime dependency drop from the upstream memo.
    expect((projected.data as { label: string }).label).toBe('')
  })
})

describe('layoutSteps', () => {
  const link = (from: string, to: string, down = false) => ({ from, to, down })

  it('puts a step reached only on a downward path under its parent, in the same column', () => {
    const positions = layoutSteps(['branch', 'ask', 'write', 'ticket'], [
      link('branch', 'write'), link('branch', 'ask', true), link('ask', 'write'), link('write', 'ticket', true),
    ], {})
    expect(Object.fromEntries(positions)).toEqual({
      branch: { x: 80, y: 80 },
      ask: { x: 80, y: 270 },
      write: { x: 340, y: 80 },
      ticket: { x: 340, y: 270 },
    })
  })

  it('stacks a chain of downward paths in order, whatever the step order', () => {
    const positions = layoutSteps(['start', 'second', 'first'], [link('start', 'first', true), link('first', 'second', true)], {})
    expect(positions.get('first')).toEqual({ x: 80, y: 270 })
    expect(positions.get('second')).toEqual({ x: 80, y: 460 })
  })

  it('keeps longest-path columns for the steps after a cycle', () => {
    const positions = layoutSteps(['a', 'b', 'x', 'c'], [link('a', 'b'), link('b', 'a'), link('b', 'c'), link('c', 'x')], {})
    expect(positions.get('c')?.x).toBe(600)
    expect(positions.get('x')?.x).toBe(860)
  })

  it('keeps stored positions and moves a new step down until it is clear of them', () => {
    const positions = layoutSteps(['start', 'next'], [link('start', 'next')], { start: { x: 80, y: 80 }, other: { x: 340, y: 80 } })
    expect(positions.get('start')).toEqual({ x: 80, y: 80 })
    expect(positions.get('next')).toEqual({ x: 340, y: 80 })
    const crowded = layoutSteps(['start', 'blocker', 'next'], [link('start', 'next')], { start: { x: 80, y: 80 }, blocker: { x: 340, y: 80 } })
    expect(crowded.get('next')).toEqual({ x: 340, y: 270 })
  })
})

describe('route helpers', () => {
  it('lists the steps every incoming path reaches only one way', () => {
    const links = [
      { to: 'ticket', onError: true }, { to: 'both', onError: true }, { to: 'both', onError: false }, { to: 'next', onError: false },
    ]
    expect([...targetsOnlyReachedBy(links, link => link.onError)]).toEqual(['ticket'])
  })

  it.each([
    ['context.gate.output.result', 'yes'],
    ['context.gate.output.result === true', 'yes'],
    ['context.gate.output.result  ==  true', 'yes'],
    ['!context.gate.output.result', 'no'],
    ['context.gate.output.result === false', 'no'],
    ['context.gate.output.result !== false', null],
    ['context.other.output.result', null],
    ['input.amount < 5000', null],
  ])('%s reads as %s', (condition, answer) => {
    expect(branchAnswer(condition, 'gate')).toBe(answer)
  })
})
