import { describe, expect, it } from 'vitest'
import { workflowProposal } from '../test/ai-studio-fixtures'
import type { WorkflowDefinition } from '../types'
import { buildProposalPreview } from './proposal-canvas'

const current = {
  dslVersion: '1.0',
  nodes: [
    { id: 'tick', type: 'schedule', config: {} },
    { id: 'build', type: 'noop', config: {} },
    { id: 'old', type: 'noop', config: {} },
  ],
  edges: [{ from: 'tick', to: 'build' }, { from: 'build', to: 'old' }],
  ui: { positions: { tick: { x: 0, y: 0 }, build: { x: 300, y: 0 }, old: { x: 600, y: 0 } } },
} as unknown as WorkflowDefinition

function proposalFor() {
  const response = workflowProposal()
  response.proposal.workflow = {
    dslVersion: '1.0',
    nodes: [
      { id: 'tick', type: 'schedule', config: {} },
      { id: 'build', type: 'tool', config: { tool: 'http.request' } },
      { id: 'ask', type: 'approval', config: {} },
    ],
    edges: [{ from: 'tick', to: 'ask' }, { from: 'ask', to: 'build' }],
    ui: { positions: { tick: { x: 0, y: 0 }, ask: { x: 300, y: 0 }, build: { x: 600, y: 0 } } },
  } as unknown as WorkflowDefinition
  response.proposal.diff = { nodesAdded: ['ask'], nodesChanged: ['build'], nodesRemoved: ['old'], edgesBefore: 2, edgesAfter: 2 }
  return response.proposal
}

describe('buildProposalPreview', () => {
  it('draws the applied layout with every step and path marked by what Apply would do', () => {
    const { nodes, edges } = buildProposalPreview(current, proposalFor())
    expect(nodes.map(node => [node.id, node.data.proposalMark])).toEqual([
      ['tick', undefined], ['build', 'changed'], ['ask', 'added'], ['old', 'removed'],
    ])
    expect(edges.map(edge => [`${edge.source}>${edge.target}`, edge.data?.proposalMark])).toEqual([
      ['tick>ask', 'added'], ['ask>build', 'added'], ['tick>build', 'removed'], ['build>old', 'removed'],
    ])
  })

  it('moves a removed step off a proposed step that now sits in its place', () => {
    const { nodes } = buildProposalPreview(current, proposalFor())
    const placed = new Map(nodes.map(node => [node.id, node.position]))
    expect(placed.get('build')).toEqual({ x: 600, y: 0 })
    expect(placed.get('old')).toEqual({ x: 840, y: 0 })
  })

  it('keeps removed path ids apart from the proposal path ids', () => {
    const ids = buildProposalPreview(current, proposalFor()).edges.map(edge => edge.id)
    expect(new Set(ids).size).toBe(ids.length)
  })
})
