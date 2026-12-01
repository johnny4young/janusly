/**
 * AI Studio is the governed, contract-first authoring surface.
 *
 * Authoring is intentionally split into four operations:
 * Intent Brief → Capability Binding → Proposal → explicit Apply.
 * A proposal is drawn on the canvas but never mutates it. Apply only copies an
 * exact, bound proposal into an unsaved dirty draft; save, validate, and run
 * stay separate.
 */
import { AiStudioFooter } from './ai-studio/AiStudioFooter'
import { AiStudioHero } from './ai-studio/AiStudioHero'
import { AuthoringStages } from './ai-studio/AuthoringStages'
import { CurrentWorkflowSection } from './ai-studio/CurrentWorkflowSection'
import type { AiStudioPanelProps } from './ai-studio/model'
import { ProposalReview, ProposalReviewActions } from './ai-studio/ProposalReview'
import { useAiStudioController } from './ai-studio/useAiStudioController'

export function AiStudioPanel(props: AiStudioPanelProps) {
  const model = useAiStudioController(props)
  // A proposal under review replaces the authoring stages; it is drawn on the canvas beside them.
  // Its actions stay pinned to the foot of the rail while the review scrolls.
  if (model.reviewing) {
    return (
      <div className="proposal-rail">
        <div className="panel-stack">
          <ProposalReview model={model} />
          <CurrentWorkflowSection model={model} />
        </div>
        <ProposalReviewActions model={model} />
      </div>
    )
  }
  return (
    <div className="panel-stack">
      <AiStudioHero model={model} />
      <AuthoringStages model={model} />
      <CurrentWorkflowSection model={model} />
      <AiStudioFooter model={model} />
    </div>
  )
}
