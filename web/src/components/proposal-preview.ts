import { create } from 'zustand'
import type { WorkflowProposalResponse } from '../types'

type ProposalPreview = { proposal: WorkflowProposalResponse | null; hidden: boolean }

/** The proposal under review in AI Studio, drawn on the canvas until it is applied or dropped. */
export const useProposalPreview = create<ProposalPreview>(() => ({ proposal: null, hidden: false }))

export function setProposalPreview(proposal: WorkflowProposalResponse | null) {
  if (useProposalPreview.getState().proposal === proposal) return
  useProposalPreview.setState({ proposal, hidden: false })
}

export function toggleProposalPreview() {
  useProposalPreview.setState(state => ({ hidden: !state.hidden }))
}

/** Steps a proposal adds, changes or removes; the diff lists are complete where change entries are capped. */
export function proposalChangeCount(proposal: WorkflowProposalResponse): number {
  const { diff } = proposal.proposal
  return diff.nodesAdded.length + diff.nodesChanged.length + diff.nodesRemoved.length
}
