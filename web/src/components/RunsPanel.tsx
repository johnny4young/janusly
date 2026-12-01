/**
 * Right-side Runs tab body. Renders:
 *  - Run sheet header (`RunSheetHeader`) and the decision a waiting run asks for (`RunDecisionPanel`).
 *  - Metric strip (shared VitalSignsStrip): total / active / done / failed.
 *  - Trigger input and workflow output of the active run.
 *  - Usage summary card (per-org cost/quota breakdown).
 *  - Failed-nodes action cards (per-node retry).
 *  - Fork-eligible nodes action cards (per-node Lab fork).
 *  - DeadLettersPanel.
 *  - History list with Open / Lab / Export / Send actions per row.
 *  - 4 overlay dialogs (HumanForm, ReplayLab, ReplayLabFork, ReportDelivery)
 *    keyed off local state hooks.
 *
 * Used by:
 * - `RightPanel.tsx` (mounted in the runs branch of the dispatcher).
 */

import { useCallback, useEffect, useMemo, useState, type ReactNode } from 'react'
import { Activity, CheckCircle2, CircleX, GitBranch, ListChecks } from 'lucide-react'
import type { RunEvent, RunNode, RunSummary, SavedWorkflow } from '../types'
import { isOpenRunStatus, isTerminalRunStatus } from '@/lib/status'
import { formatCompactDuration, formatNodeDuration } from '../constants'
import { useWorkflowStore } from '../store'
import { useT } from '../i18n'
import { DeadLettersPanel } from './DeadLettersPanel'
export { DeadLetterCloseDialog } from './DeadLetterCloseDialog'
export { RerunStepDialog } from './RerunStepDialog'
export { ToolApprovalDetails } from './ToolApprovalDetails'
export { RunExplainChat } from './RunExplainChat'
export { HumanFormDialog } from './HumanFormDialog'
import { HumanFormDialog } from './HumanFormDialog'
import { ReplayLabDialog } from './ReplayLabDialog'
import { ReplayLabForkDialog } from './ReplayLabForkDialog'
import { ReportDeliveryDialog } from './ReportDeliveryDialog'
import { PanelChrome } from './panel-primitives'
import { UsageSummaryCard } from './UsageSummaryCard'
import { VitalSignsStrip, withSeverityLabels, type VitalSignsTile } from './VitalSignsStrip'
import { pickErrorMessage } from './recovery-dialog/recovery-dialog-model'
import { getRunFinishedAt, getRunStepTitles, getRunTerminalAt, getRunTriggerInput, type ToolApprovalDecision } from '../run-observability'
import { readHumanFormWaiting } from '../lib/human-form-waiting'
import { RunHistoryList } from './RunHistoryList'
import { RunDecisionPanel } from './RunDecisionPanel'
import { RunSheetHeader } from './RunSheetHeader'
import './RunsPanel.css'
import { Button } from './ui/Button'

export type RunsPanelProps = {
  mode?: 'runs' | 'recovery'
  variant?: 'standalone' | 'activity-detail'
  runs: RunSummary[]
  workflows: SavedWorkflow[]
  usage: Record<string, number>
  runNodes: RunNode[]
  runEvents?: RunEvent[]
  activeRunId?: string | null
  onOpenRun: (id: string) => void | Promise<void>
  onRefreshPlatform: () => void
  onApproveNode: (nodeId: string, toolDecision?: ToolApprovalDecision) => void | Promise<void>
  onSubmitHumanForm: SubmitHumanFormHandler
  onReplayNode: (nodeId: string) => void
  onRedriveNode: (nodeId: string) => void
  onCancelActiveRun?: () => void | Promise<void>
  onReplayDeadLetter: (id: string, createdAtIso?: string) => boolean | Promise<boolean> | undefined
  onResolveDeadLetter: (id: string, reason: string) => boolean | Promise<boolean> | undefined
  canStartRuns?: boolean
  canCancelRuns?: boolean
  canReplayDeadLetters?: boolean
  canReadRuns?: boolean
  canResolveDeadLetters?: boolean
  canUseRecovery?: boolean
  canReadAutoHealing?: boolean
  canDecideAutoHealing?: boolean
  /** Lays out the sheet: the host places the header and overview between its tabs. */
  renderSheet?: (parts: { header: ReactNode; overview: ReactNode; decision: ReactNode }) => ReactNode
}

type SubmitHumanFormResult = string[] | undefined
type SubmitHumanFormPromise = Promise<
  SubmitHumanFormResult
>
type SubmitHumanFormHandler = (
  nodeId: string,
  input: unknown,
  resumeToken: string,
) => SubmitHumanFormResult | SubmitHumanFormPromise

export function RunsPanel({
  mode = 'runs',
  variant = 'standalone',
  runs,
  workflows,
  usage,
  runNodes,
  runEvents = [],
  activeRunId,
  onOpenRun,
  onRefreshPlatform,
  onApproveNode,
  onSubmitHumanForm,
  onReplayNode,
  onRedriveNode,
  onCancelActiveRun,
  onReplayDeadLetter,
  onResolveDeadLetter,
  canStartRuns = true,
  canCancelRuns = true,
  canReplayDeadLetters = true,
  canReadRuns = true,
  canResolveDeadLetters = true,
  canUseRecovery = true,
  canReadAutoHealing = true,
  canDecideAutoHealing = true,
  renderSheet,
}: RunsPanelProps) {
  const { t } = useT()
  // Stable between clock ticks, so the memoized decision panel skips them.
  const waitingNodes = useMemo(() => runNodes.filter(node => node.status === 'waiting'), [runNodes])
  const failedNodes = runNodes.filter(node => node.status === 'failed')
  const completedRuns = runs.filter(run => run.status === 'succeeded').length
  const activeRuns = runs.filter(run => isOpenRunStatus(run.status)).length
  const failedRuns = runs.filter(run => run.status === 'failed').length
  const [activeHumanFormNodeId, setActiveHumanFormNodeId] = useState<string | null>(null)
  const [humanFormErrors, setHumanFormErrors] = useState<string[]>([])
  const [humanFormSubmitting, setHumanFormSubmitting] = useState(false)
  const openForm = useCallback((nodeId: string) => {
    setHumanFormErrors([])
    setActiveHumanFormNodeId(nodeId)
  }, [])
  const userId = useWorkflowStore(state => state.userId)
  const setActiveTab = useWorkflowStore(state => state.setActiveTab)
  // Replay Lab source — set when the operator clicks "Open in Lab" from
  // the active-run card or a history row. The dialog mounts overlay-style
  // while non-null and the source run id stays around as state until the
  // operator dismisses the dialog.
  const [labSourceRun, setLabSourceRun] = useState<RunSummary | null>(null)
  // Replay Lab Fork target node id — set when the operator clicks a
  // per-node "Fork at <nodeId>" button. The dialog mounts overlay-style
  // against the active run; on success it switches the active run id
  // to the new fork run and unmounts.
  const [forkTargetNodeId, setForkTargetNodeId] = useState<string | null>(null)
  // Report-delivery source — set when the operator clicks "Send" next
  // to the Export action. Dialog mounts overlay-style while non-null.
  const [deliveryRun, setDeliveryRun] = useState<RunSummary | null>(null)
  const activeHumanFormNode = activeHumanFormNodeId
    ? waitingNodes.find(node => node.nodeId === activeHumanFormNodeId) ?? null
    : null
  const activeHumanForm = activeHumanFormNode ? readHumanFormWaiting(activeHumanFormNode) : null

  // Cancellable when the active run is in a non-terminal status.
  const activeRun = activeRunId ? runs.find(run => run.id === activeRunId) : null
  const activeRunInput = activeRun ? getRunTriggerInput(activeRun) : undefined
  // Keyed on the snapshot, so a polled summary leaves the memoized decision alone.
  const activeRunSnapshot = activeRun?.inputJson
  const stepTitle = useMemo(() => getRunStepTitles({ inputJson: activeRunSnapshot }), [activeRunSnapshot])
  const activeRunFinishedAt = getRunTerminalAt(runEvents) ?? getRunFinishedAt(runNodes)
  const [clockNow, setClockNow] = useState(() => Date.now())
  const shouldTickClock =
    (mode === 'runs' && Boolean(activeRun && !isTerminalRunStatus(activeRun.status)))
    || (mode === 'recovery' && waitingNodes.length > 0)
  useEffect(() => {
    if (!shouldTickClock) return
    setClockNow(Date.now())
    const interval = window.setInterval(() => setClockNow(Date.now()), 1_000)
    return () => window.clearInterval(interval)
  }, [shouldTickClock])

  const startedAtMs = activeRun?.createdAt ? Date.parse(activeRun.createdAt) : Number.NaN
  const finishedAtMs = activeRunFinishedAt ? Date.parse(activeRunFinishedAt) : Number.NaN
  const activeRunDuration = Number.isFinite(startedAtMs)
    ? formatCompactDuration(Math.max(0, (Number.isFinite(finishedAtMs) && activeRun && isTerminalRunStatus(activeRun.status) ? finishedAtMs : clockNow) - startedAtMs))
    : null
  const isActiveRunCancellable = Boolean(
    canCancelRuns && activeRunId && onCancelActiveRun && (!activeRun || !isTerminalRunStatus(activeRun.status)),
  )

  // Fork-eligible nodes: only terminal node states (succeeded / failed)
  // are forkable, and only when the source run itself is terminal and
  // NOT already a sandbox replay. The server enforces both invariants
  // too — this UI gate just hides the action so the operator doesn't
  // click into a guaranteed 4xx.
  const forkableNodes = (activeRun && !activeRun.replayMode && isTerminalRunStatus(activeRun.status))
    ? runNodes.filter(node => node.status === 'succeeded' || node.status === 'failed')
    : []

  // Unified metric recipe (shared `VitalSignsStrip`): Total neutral, Active
  // info, Done healthy, Failed danger — and the Failed tile graduates to a
  // clickable shortcut into the Recovery Center (home) whenever there's
  // something to recover, so "16 failed" stops being a dead number.
  const runMetricTiles: VitalSignsTile[] = [
    {
      icon: <ListChecks size={15} aria-hidden="true" />,
      label: t('rightPanel.runs.metric.total'),
      display: String(runs.length),
      severity: 'neutral',
      numericValue: runs.length,
      rationale: t('rightPanel.runs.metric.totalSub'),
      testId: 'runs-metric-total',
    },
    {
      icon: <Activity size={15} aria-hidden="true" />,
      label: t('rightPanel.runs.metric.active'),
      display: String(activeRuns),
      severity: 'info',
      numericValue: activeRuns,
      rationale: t('rightPanel.runs.metric.activeSub'),
      testId: 'runs-metric-active',
    },
    {
      icon: <CheckCircle2 size={15} aria-hidden="true" />,
      label: t('rightPanel.runs.metric.done'),
      display: String(completedRuns),
      severity: 'healthy',
      numericValue: completedRuns,
      rationale: t('rightPanel.runs.metric.doneSub'),
      testId: 'runs-metric-done',
    },
    {
      icon: <CircleX size={15} aria-hidden="true" />,
      label: t('rightPanel.runs.metric.failed'),
      display: String(failedRuns),
      severity: failedRuns > 0 ? 'unhealthy' : 'healthy',
      numericValue: failedRuns,
      rationale: failedRuns > 0
        ? (t('rightPanel.runs.metric.failedOpen'))
        : (t('rightPanel.runs.metric.failedClear')),
      onClick: failedRuns > 0 ? () => setActiveTab('recover') : undefined,
      ariaLabel: failedRuns > 0 ? (t('rightPanel.runs.metric.failedAria')) : undefined,
      testId: 'runs-metric-failed',
    },
  ]
  const recoveryMode = mode === 'recovery'
  const hasWorkflowOutput = activeRun?.status === 'succeeded' && Object.keys(activeRun.outputJson ?? {}).length > 0
  const activityDetail = variant === 'activity-detail'
  const showRunActions = recoveryMode || activityDetail

  const sheetHeader = !recoveryMode && activeRunId
    ? (
        <RunSheetHeader
          runId={activeRunId}
          run={activeRun ?? null}
          runNodes={runNodes}
          duration={activeRunDuration}
          userId={userId}
          canOpenLab={Boolean(canStartRuns && activeRun && !activeRun.replayMode && isTerminalRunStatus(activeRun.status))}
          cancellable={isActiveRunCancellable}
          onCancel={() => onCancelActiveRun?.()}
          onOpenLab={setLabSourceRun}
          onSend={setDeliveryRun}
          onOpenRun={onOpenRun}
        />
      )
    : null

  // Every run sheet asks the decision; the panel list only offers it in Recover.
  const showDecision = recoveryMode || renderSheet !== undefined
  const decision = showDecision && waitingNodes.length > 0
    ? (
        <RunDecisionPanel
          runId={activeRunId ?? ''}
          nodes={waitingNodes}
          userId={userId}
          canStartRuns={canStartRuns}
          onApproveNode={onApproveNode}
          onOpenForm={openForm}
          shortcuts={!recoveryMode}
          stepTitle={stepTitle}
        />
      )
    : null

  const overview = (
    <PanelChrome
      title={t(recoveryMode ? 'rightPanel.recover.title' : 'rightPanel.runs.title')}
      description={t(recoveryMode ? 'rightPanel.recover.description' : 'rightPanel.runs.description')}
    >
      {!recoveryMode && !activityDetail && <VitalSignsStrip
        tiles={withSeverityLabels(runMetricTiles, t)}
        ariaLabel={t('rightPanel.runs.summaryAria')}
        testId="runs-metric-strip"
      />}

      {!recoveryMode && (activeRunInput !== undefined || hasWorkflowOutput) && (
        <section className="we-card we-run-overview__payloads">
          {activeRunInput !== undefined && (
            <details data-testid="run-trigger-input" className="we-run-overview__payload">
              <summary>{t('rightPanel.runs.triggerInput')}</summary>
              <pre className="code-field">{JSON.stringify(activeRunInput, null, 2)}</pre>
            </details>
          )}
          {hasWorkflowOutput && (
            <details data-testid="workflow-output" className="we-run-overview__payload">
              <summary>{t('rightPanel.runs.workflowOutput')}</summary>
              <pre className="code-field">
                {JSON.stringify(activeRun.outputJson, null, 2)}
              </pre>
            </details>
          )}
        </section>
      )}

      {!recoveryMode && !activityDetail && (
        <UsageSummaryCard usage={usage} onRefreshPlatform={onRefreshPlatform} />
      )}

      {recoveryMode && decision}

      {showRunActions && failedNodes.length > 0 && (
        <section className="we-card action-card">
          <div>
            <strong>{t('rightPanel.runs.attentionTitle')}</strong>
            <p className="helper-text">{t('rightPanel.runs.attentionDescription')}</p>
          </div>
          {failedNodes.map(node => {
            const errorMessage = pickErrorMessage(node.errorJson)
            const duration = formatNodeDuration(node.startedAt, node.finishedAt)
            const meta: string[] = []
            if (typeof node.attempts === 'number' && node.attempts > 0) {
              meta.push(t('rightPanel.runs.nodeAttempt', { count: node.attempts }))
            }
            if (duration) meta.push(duration)
            return (
              <div key={node.nodeId} className="we-failed-node" data-testid={`failed-node-${node.nodeId}`}>
                <div className="split-row">
                  <code className="we-failed-node__id">{node.nodeId}</code>
                  {meta.length > 0 && (
                    <span className="helper-text we-failed-node__meta">{meta.join(' · ')}</span>
                  )}
                </div>
                {errorMessage && (
                  <p className="we-failed-node__error" title={errorMessage}>{errorMessage}</p>
                )}
                {(canReplayDeadLetters || canStartRuns) && (
                  <div className="split-row">
                    {canReplayDeadLetters && (
                      <Button size="sm" onClick={() => onReplayNode(node.nodeId)}>
                        {t('rightPanel.runs.retry', { nodeId: node.nodeId })}
                      </Button>
                    )}
                    {canStartRuns && (
                      <Button
                        size="sm"
                        variant="primary"
                       
                        onClick={() => onRedriveNode(node.nodeId)}
                        title={t('rightPanel.runs.redriveTitle')}
                        data-testid={`redrive-node-${node.nodeId}`}
                      >
                        {t('rightPanel.runs.redrive')}
                      </Button>
                    )}
                  </div>
                )}
              </div>
            )
          })}
        </section>
      )}

      {!recoveryMode && canStartRuns && forkableNodes.length > 0 && (
        <section className="we-card action-card">
          <div>
            <strong>{t('replayLab.fork.sectionKicker')}</strong>
          </div>
          {forkableNodes.map(node => (
            <Button
              size="sm"
              key={node.nodeId}
             
             
              onClick={() => setForkTargetNodeId(node.nodeId)}
              data-testid={`fork-in-lab-${node.nodeId}`}
            >
              <GitBranch size={12} aria-hidden="true" />
              {' '}
              {node.status === 'succeeded'
                ? t('replayLab.fork.buttonStatusSucceeded', { nodeId: node.nodeId })
                : t('replayLab.fork.buttonStatusFailed', { nodeId: node.nodeId })}
            </Button>
          ))}
        </section>
      )}

      {recoveryMode && <DeadLettersPanel
        onRefresh={onRefreshPlatform}
        onReplay={onReplayDeadLetter}
        onResolve={onResolveDeadLetter}
        canReplay={canReplayDeadLetters}
        canResolve={canResolveDeadLetters}
        canStartRuns={canStartRuns}
        canUseRecovery={canUseRecovery}
        canReadAutoHealing={canReadAutoHealing}
        canDecideAutoHealing={canDecideAutoHealing}
        onOpenRun={canReadRuns ? onOpenRun : undefined}
      />}

      {!recoveryMode && !activityDetail && <RunHistoryList
        runs={runs}
        workflows={workflows}
        onOpenRun={onOpenRun}
        onOpenLab={canStartRuns ? setLabSourceRun : undefined}
        onSend={setDeliveryRun}
      />}
    </PanelChrome>
  )

  const formDialog = showDecision && activeHumanFormNode && activeHumanForm && (
        <HumanFormDialog
          key={activeHumanFormNode.nodeId}
          title={activeHumanForm.title}
          description={activeHumanForm.description}
          schema={activeHumanForm.schema}
          initialValues={activeHumanForm.initialValues}
          serverErrors={humanFormErrors}
          submitting={humanFormSubmitting}
          onCancel={() => {
            setActiveHumanFormNodeId(null)
            setHumanFormErrors([])
          }}
          onSubmit={async (input) => {
            setHumanFormSubmitting(true)
            setHumanFormErrors([])
            try {
              const result = await onSubmitHumanForm(activeHumanFormNode.nodeId, input, activeHumanForm.resumeToken)
              if (Array.isArray(result) && result.length > 0) {
                setHumanFormErrors(result)
                return
              }
              setActiveHumanFormNodeId(null)
            } finally {
              setHumanFormSubmitting(false)
            }
          }}
        />
  )
  if (recoveryMode) return <>{overview}{formDialog}</>

  return (
    <>
      {renderSheet ? renderSheet({ header: sheetHeader, overview, decision }) : <>{sheetHeader}{overview}</>}
      {formDialog}

      {labSourceRun && (
        <ReplayLabDialog
          sourceRun={{
            id: labSourceRun.id,
            status: labSourceRun.status,
            workflowVersionId: labSourceRun.workflowVersionId,
            createdAt: labSourceRun.createdAt ?? null,
          }}
          onClose={() => setLabSourceRun(null)}
        />
      )}

      {forkTargetNodeId && activeRun && (
        <ReplayLabForkDialog
          sourceRun={{
            id: activeRun.id,
            status: activeRun.status,
            createdAt: activeRun.createdAt ?? null,
          }}
          forkNodeId={forkTargetNodeId}
          onClose={() => setForkTargetNodeId(null)}
        />
      )}

      {deliveryRun && (
        <ReportDeliveryDialog
          sourceRun={{
            id: deliveryRun.id,
            status: deliveryRun.status,
          }}
          onClose={() => setDeliveryRun(null)}
        />
      )}
    </>
  )
}
