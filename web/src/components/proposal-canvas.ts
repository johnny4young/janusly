import { placeRemoved, workflowToGraph } from '../canvas-projections'
import type { ProposalMark, WorkflowDefinition, WorkflowGraphEdge, WorkflowGraphNode, WorkflowProposalResponse } from '../types'

const connection = (edge: WorkflowGraphEdge) => `${edge.source}\u0000${edge.target}`

/** The canvas as Apply would leave it, plus the steps and paths it would remove, each marked. */
export function buildProposalPreview(current: WorkflowDefinition, proposal: WorkflowProposalResponse['proposal']) {
  const marks = new Map<string, ProposalMark>()
  for (const id of proposal.diff.nodesAdded) marks.set(id, 'added')
  for (const id of proposal.diff.nodesChanged) marks.set(id, 'changed')
  for (const id of proposal.diff.nodesRemoved) marks.set(id, 'removed')
  const currentGraph = workflowToGraph(current)
  const afterGraph = workflowToGraph(proposal.workflow)
  const placed = afterGraph.nodes.map(node => node.position)
  const removedNodes = currentGraph.nodes.filter(node => marks.get(node.id) === 'removed').map((node) => {
    const position = placeRemoved(node.position, placed)
    placed.push(position)
    return { ...node, position }
  })
  const nodes: WorkflowGraphNode[] = [...afterGraph.nodes, ...removedNodes]
    .map(node => ({ ...node, data: { ...node.data, proposalMark: marks.get(node.id) } }))
  const before = new Set(currentGraph.edges.map(connection))
  const after = new Set(afterGraph.edges.map(connection))
  const edges: WorkflowGraphEdge[] = [
    ...afterGraph.edges.map(edge => before.has(connection(edge)) ? edge : { ...edge, data: { ...edge.data, proposalMark: 'added' as const } }),
    ...currentGraph.edges.filter(edge => !after.has(connection(edge)))
      .map(edge => ({ ...edge, id: `removed:${edge.id}`, data: { ...edge.data, proposalMark: 'removed' as const } })),
  ]
  return { nodes, edges }
}
