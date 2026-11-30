/**
 * Custom React Flow node renderer for Janusly steps. Per-type icon, label,
 * config summary, and status pill. The `workflowNodeTypes` export plugs
 * this renderer into the canvas via React Flow's `nodeTypes` prop.
 *
 * Used by `WorkflowCanvas.tsx`.
 */

import { Handle, Position } from '@xyflow/react'
import type { NodeProps } from '@xyflow/react'
import { formatStatusLabel, getNodeConfigSummary, getNodeHelper, getNodeLabel } from '../constants'
import { useT } from '../i18n'
import { localizeAuthoringProblem } from './authoring-problems'
import { openAuthoringProblem } from './open-authoring-problem'
import { Button } from './ui/Button'
import { workflowNodeIcon } from './workflow-node-icons'
import type { WorkflowGraphNode } from '../types'
import { useTestDataPins } from '../lib/test-data'
import { useWorkflowStore } from '../store'
import { RunMapNodeFacts, RunMapNodeFlags } from './RunMapOverlay'
import { JANUSLY_AI } from '../lib/actors'
import { ActorGlyph } from './ui/ActorGlyph'

/** Render one workflow step on the canvas with icon, label, summary, and status pill. */
export function WorkflowStepNode({ id, data, selected }: NodeProps<WorkflowGraphNode>) {
  // Subscribe to locale changes so `getNodeLabel` / `getNodeHelper` /
  // `getNodeConfigSummary` re-resolve through the catalog runtime
  // after a language toggle. The upstream `visibleNodes` memo
  // intentionally does NOT carry `i18n.language` in its dep array —
  // making the leaf component the locale reactivity boundary keeps
  // the canvas projection identity stable across toggles.
  const { t } = useT()
  const status = data.status ?? 'pending'
  const type = data.type
  const title = data.label?.trim() || getNodeLabel(type)
  const helper = data.helper || getNodeHelper(type)
  const summary = getNodeConfigSummary(type, data.config ?? {})
  const tone = data.hasValidationError ? 'error' : status
  const problem = data.problem
  const workflowId = useWorkflowStore(state => state.currentWorkflowId)
  const standIn = useTestDataPins(workflowId)?.[id]?.kind
  const runMap = data.runMap
  const proposalMark = data.proposalMark

  return (
    <div
      className="workflow-node"
      data-status={tone}
      data-selected={selected ? 'true' : 'false'}
      data-stuck={runMap?.stuck ? 'true' : undefined}
      data-needs-you={runMap?.needsYou ? 'true' : undefined}
      data-proposal={proposalMark}
    >
      <Handle className="workflow-handle workflow-handle-target" type="target" position={Position.Top} />
      {problem && (
        <Button
          variant="ghost"
          className="workflow-node-problem nodrag nopan nokey"
          data-severity={problem.severity}
          data-testid="workflow-node-problem"
          title={localizeAuthoringProblem(problem)}
          aria-label={t('problems.openNode', { id: title })}
          onClick={(event) => {
            event.stopPropagation()
            openAuthoringProblem(problem)
          }}
        />
      )}
      {proposalMark && (
        <span className="workflow-node-proposal-tag" data-mark={proposalMark} aria-hidden="true">
          {t(`canvas.proposal.mark.${proposalMark}`)}
        </span>
      )}
      <div className="workflow-node-head">
        <span className="workflow-node-icon">{workflowNodeIcon(type)}</span>
        <span className="workflow-node-title">{title}</span>
        {!proposalMark && <span className="status-pill workflow-node-status" data-status={tone}>{formatStatusLabel(status)}</span>}
      </div>
      {runMap && <RunMapNodeFlags overlay={runMap} />}
      <p>{helper}</p>
      {standIn && <p><span className="we-pill" data-tone="primary" data-testid="workflow-node-stand-in">{t(`testData.badge.${standIn}`)}</span></p>}
      {data.errorSummary
        ? <div className="workflow-node-summary workflow-node-error" data-testid="workflow-node-error">{data.errorSummary}</div>
        : <div className="workflow-node-summary">{summary}</div>}
      {runMap && <RunMapNodeFacts nodeId={id} title={title} overlay={runMap} />}
      {proposalMark === 'added' && (
        <span className="workflow-node-proposed-by" data-testid="workflow-node-proposed-by">
          <span aria-hidden="true"><ActorGlyph actor={JANUSLY_AI} size="sm" /></span>
          {t('canvas.proposal.proposedBy')}
        </span>
      )}
      {data.onRecover && (
        <Button
          size="sm"
          className="workflow-node-recover nodrag nopan"
          onClick={(event) => {
            event.stopPropagation()
            data.onRecover?.()
          }}
          data-testid="workflow-node-recover"
        >
          {t('canvas.recoverStep')}
        </Button>
      )}
      <Handle className="workflow-handle workflow-handle-source" type="source" position={Position.Bottom} />
    </div>
  )
}

/** Map of React Flow `nodeTypes` — one entry, registered as `default`. */
export const workflowNodeTypes = {
  workflowStep: WorkflowStepNode,
}
