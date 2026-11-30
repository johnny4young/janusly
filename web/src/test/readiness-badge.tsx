import type { ReadinessResult } from '../types'
import { ReadinessSummary, useWorkflowReadiness } from '../components/WorkflowReadinessBadge'

/** The readiness check with its summary, as the Builder bar composes them. */
export function ReadinessBadge({ onOpenProblems, onResult }: {
  onOpenProblems: () => void
  onResult?: (result: ReadinessResult | null) => void
}) {
  return <ReadinessSummary readiness={useWorkflowReadiness(true, onResult)} onOpenProblems={onOpenProblems} />
}
