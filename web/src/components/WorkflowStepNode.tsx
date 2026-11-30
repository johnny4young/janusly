/**
 * Custom React Flow node renderer for Janusly steps: what the step does, its
 * title, the exact call it makes and who last changed it. The
 * `workflowNodeTypes` export plugs this renderer into the canvas via React
 * Flow's `nodeTypes` prop.
 *
 * Used by `WorkflowCanvas.tsx`.
 */

import { Handle, Position } from '@xyflow/react'
import type { NodeProps } from '@xyflow/react'
import { formatStatusLabel, getNodeConfigSummary, getNodeLabel } from '../constants'
import { getResolvedLocale, useT } from '../i18n'
import type { Translate } from '../i18n/resources'
import { localizeAuthoringProblem } from './authoring-problems'
import { openAuthoringProblem } from './open-authoring-problem'
import { Button } from './ui/Button'
import type { WorkflowGraphNode } from '../types'
import { useTestDataPins } from '../lib/test-data'
import { useWorkflowStore } from '../store'
import { RunMapNodeFacts, RunMapNodeFlags } from './RunMapOverlay'
import { actorName, JANUSLY_AI, shortActorName } from '../lib/actors'
import { formatUnit } from '../lib/unit-format'
import { readStepAnatomy, type StepAnatomy } from '../lib/step-anatomy'
import { ActorGlyph } from './ui/ActorGlyph'
import { useCanvasStepFacts } from './canvas-step-facts'
import { versionActor, viewerActor } from './version-canvas'

const TONES: Partial<Record<StepAnatomy['kind'], string>> = { writes: 'write', agent: 'agent', agentWrites: 'agent' }

/** An approval window in the largest whole unit: "1h", "30 min", "2d". */
function formatWindow(ms: number, locale: string): string {
  const minutes = Math.max(1, Math.round(ms / 60_000))
  if (minutes % 1440 === 0) return formatUnit(minutes / 1440, 'day', locale, 'narrow')
  if (minutes % 60 === 0) return formatUnit(minutes / 60, 'hour', locale, 'narrow')
  return formatUnit(minutes, 'minute', locale, 'narrow')
}

function kicker(anatomy: StepAnatomy, type: string, t: Translate, locale: string): string {
  if (anatomy.kind === 'other') return getNodeLabel(type)
  if (anatomy.kind === 'person' && anatomy.windowMs !== null) {
    return t('canvas.step.kind.personWithin', { window: formatWindow(anatomy.windowMs, locale) })
  }
  return t(`canvas.step.kind.${anatomy.kind}`)
}

/** Render one workflow step on the canvas. */
export function WorkflowStepNode({ id, data, selected }: NodeProps<WorkflowGraphNode>) {
  // The leaf component is the locale reactivity boundary, so the canvas
  // projection identity stays stable across language toggles.
  const { t } = useT()
  const facts = useCanvasStepFacts()
  const status = data.status ?? 'pending'
  const type = data.type
  const config = data.config ?? {}
  const typeLabel = getNodeLabel(type)
  const title = data.label?.trim() || typeLabel
  const anatomy = readStepAnatomy(type, config, facts.catalog, data.onErrorOnly)
  const tone = data.hasValidationError ? 'error' : status
  const problem = data.problem
  const workflowId = useWorkflowStore(state => state.currentWorkflowId)
  const standIn = useTestDataPins(workflowId)?.[id]?.kind
  const runMap = data.runMap
  const proposalMark = data.proposalMark
  // An unlabelled step of a type without a class is already named by its title.
  const kickerText = anatomy.kind === 'other' && !data.label?.trim() ? null : kicker(anatomy, type, t, getResolvedLocale())
  const authorship = proposalMark ? undefined : facts.authors?.get(id)
  const author = authorship === 'draft' ? { actor: viewerActor(t), note: t('canvas.step.draft') }
    : authorship ? { actor: versionActor(authorship.row, t), note: `v${authorship.row.version}` } : null

  return (
    <div
      className="workflow-node"
      data-status={tone}
      data-kind={anatomy.kind}
      data-tone={TONES[anatomy.kind]}
      data-selected={selected ? 'true' : 'false'}
      data-stuck={runMap?.stuck ? 'true' : undefined}
      data-needs-you={runMap?.needsYou ? 'true' : undefined}
      data-proposal={proposalMark}
    >
      <Handle className="workflow-handle workflow-handle-target" type="target" position={Position.Left} />
      <Handle className="workflow-handle workflow-handle-down" id="down-in" type="target" position={Position.Top} isConnectable={false} />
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
        <div className="workflow-node-name">
          {kickerText && <span className="workflow-node-kicker" data-testid="workflow-node-kicker">{kickerText}</span>}
          <span className="workflow-node-title">{title}</span>
        </div>
        {/* A healthy step shows no status; a run or a problem does. */}
        {tone !== 'pending' && <span className="status-pill workflow-node-status" data-status={tone}>{formatStatusLabel(status)}</span>}
      </div>
      {runMap && <RunMapNodeFlags overlay={runMap} />}
      {standIn && <p><span className="we-pill" data-tone="primary" data-testid="workflow-node-stand-in">{t(`testData.badge.${standIn}`)}</span></p>}
      {data.errorSummary
        ? <div className="workflow-node-summary workflow-node-error" data-testid="workflow-node-error">{data.errorSummary}</div>
        : anatomy.call
          ? <code className="workflow-node-call" data-testid="workflow-node-call" title={anatomy.call}>{anatomy.call}</code>
          : <p className="workflow-node-hint">{getNodeConfigSummary(type, config)}</p>}
      {runMap && <RunMapNodeFacts nodeId={id} title={title} overlay={runMap} />}
      {(author || anatomy.needsApproval || proposalMark === 'added') && (
        <div className="workflow-node-foot">
          {proposalMark === 'added' ? (
            <span className="workflow-node-proposed-by" data-testid="workflow-node-proposed-by">
              <span aria-hidden="true"><ActorGlyph actor={JANUSLY_AI} size="sm" /></span>
              {t('canvas.proposal.proposedBy')}
            </span>
          ) : author && (
            <span className="workflow-node-author" title={t('canvas.step.authorTitle', { actor: actorName(author.actor, t), note: author.note })}>
              <span aria-hidden="true"><ActorGlyph actor={author.actor} size="sm" /></span>
              <span data-testid="workflow-node-author">{shortActorName(author.actor, t)} · {author.note}</span>
            </span>
          )}
          {anatomy.needsApproval && (
            <span className="workflow-node-needs-approval" data-testid="workflow-node-needs-approval">{t('canvas.step.needsApproval')}</span>
          )}
        </div>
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
      <Handle className="workflow-handle workflow-handle-source" type="source" position={Position.Right} />
      <Handle className="workflow-handle workflow-handle-down" id="down" type="source" position={Position.Bottom} isConnectable={false} />
    </div>
  )
}

/** Map of React Flow `nodeTypes` — one entry, registered as `default`. */
export const workflowNodeTypes = {
  workflowStep: WorkflowStepNode,
}
