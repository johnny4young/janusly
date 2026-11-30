import { downloadFromApi } from '../api'
import { formatStatusLabel, getNodeLabel } from '../constants'
import { useNow } from '../hooks/useNow'
import { useRunMap } from '../hooks/useRunMap'
import { useT } from '../i18n'
import { getResolvedLocale } from '../i18n/runtime'
import { actorFromRunView, actorFromView } from '../lib/actors'
import { isTerminalRunStatus } from '../lib/status'
import { agentStepName } from '../run-map'
import { getRunWorkflowIdentity, nearestPersonDeadline, waitsForPerson } from '../run-observability'
import { useWorkflowStore } from '../store'
import type { RunNode, RunSummary } from '../types'
import { SemanticOutcomePill } from './SemanticOutcomePill'
import { ActorGlyph } from './ui/ActorGlyph'
import { Button } from './ui/Button'
import { deadlineLeftLabel } from './ui/DeadlineRing'
import { ValidationEvidencePill } from './ValidationEvidencePill'

type RunSheetHeaderProps = {
  runId: string
  run: RunSummary | null
  runNodes: RunNode[]
  duration: string | null
  userId: string | null
  canOpenLab: boolean
  cancellable: boolean
  onCancel: () => void
  onOpenLab: (run: RunSummary) => void
  onSend: (run: RunSummary) => void
  onOpenRun: (id: string) => void
}

/** The run's identity, status and actions, then one line: who started it, the version, its mode, time and trace. */
export function RunSheetHeader({
  runId, run, runNodes, duration, userId, canOpenLab, cancellable, onCancel, onOpenLab, onSend, onOpenRun,
}: RunSheetHeaderProps) {
  const { t } = useT()
  const addToast = useWorkflowStore(state => state.addToast)
  const map = useRunMap(runId)?.map ?? null
  const origin = map?.run ?? null
  const identity = run ? getRunWorkflowIdentity(run) : null
  const traceId = run?.traceId ?? null
  const waiting = Boolean(run && !isTerminalRunStatus(run.status) && runNodes.some(waitsForPerson))
  const now = useNow(waiting)
  const left = waiting ? deadlineLeftLabel(nearestPersonDeadline(runNodes), now, t) : null
  const starter = origin && actorFromRunView(
    origin.startedBy, userId, t, origin.startedBy.id && agentStepName(map, origin.startedBy.id.replace(/^agent-step:/, '')),
  )
  // A system start reads as the trigger behind it.
  const startedBy = starter?.kind === 'system' && origin?.triggerKind ? { ...starter, name: getNodeLabel(origin.triggerKind) } : starter
  const savedBy = origin?.version?.savedBy ? actorFromView(origin.version.savedBy, userId, t) : null
  const mode = run?.inputJson?.draftTest ? 'test' : run?.replayMode === 'validation' ? 'validation' : 'production'

  return (
    <section className="we-run-overview" data-testid="run-overview">
      <div className="we-run-overview__header">
        <div className="we-run-overview__title">
          <h2>{identity?.name ?? identity?.id ?? t('rightPanel.runs.activeRun')}</h2>
          <code className="we-run-overview__id" title={runId} data-testid="run-sheet-id">{t('runSheet.runId', { id: runId.slice(0, 8) })}</code>
          <span className="we-run-overview__status" data-testid="run-sheet-status">
            {!run
              ? t('rightPanel.runs.activeRunLoading')
              : waiting
                ? (
                    <span className="we-pill" data-tone="warning">
                      {left ? `${t('runSheet.waitingOnPerson')} · ${left}` : t('runSheet.waitingOnPerson')}
                    </span>
                  )
                : <span className="status-pill" data-status={run.status}>{formatStatusLabel(run.status)}</span>}
            {run?.outcomeStatus && <SemanticOutcomePill status={run.outcomeStatus} testId="active-run-semantic-outcome" />}
            {run?.replayMode === 'validation' && (
              <ValidationEvidencePill level={run.validationEvidenceLevel} testId="active-run-validation-evidence" />
            )}
          </span>
        </div>
        <div className="we-run-overview__actions">
          {canOpenLab && run && (
            <Button size="sm" onClick={() => onOpenLab(run)} data-testid="active-run-replay-in-lab">
              {t('rightPanel.runs.openInLab')}
            </Button>
          )}
          {run && (
            <>
              <Button
                size="sm"
                onClick={async () => {
                  try {
                    await downloadFromApi(`/reports/run-explain?runId=${encodeURIComponent(run.id)}`)
                    addToast(t('rightPanel.runs.exportSuccess'), 'success')
                  } catch (error) {
                    addToast(error instanceof Error ? error.message : t('rightPanel.runs.exportFailed'), 'error')
                  }
                }}
                aria-label={t('rightPanel.runs.exportAria', { id: run.id })}
                data-testid="run-sheet-export"
              >
                {t('rightPanel.runs.export')}
              </Button>
              <Button
                size="sm"
                onClick={() => onSend(run)}
                aria-label={t('rightPanel.runs.sendAria', { id: run.id })}
                data-testid="run-sheet-send"
              >
                {t('rightPanel.runs.send')}
              </Button>
            </>
          )}
          {cancellable && (
            <Button size="sm" variant="danger-outline" onClick={onCancel} data-testid="run-sheet-cancel">{t('rightPanel.runs.cancelRun')}</Button>
          )}
        </div>
      </div>
      <dl className="we-run-overview__facts">
        {startedBy && (
          <div data-testid="run-sheet-started-by">
            <dt>{t('runSheet.startedBy')}</dt>
            <dd><ActorGlyph actor={startedBy} size="sm" withName /></dd>
          </div>
        )}
        {(origin?.version || run?.workflowVersionId) && (
          <div data-testid="run-sheet-version">
            <dt>{t('runSheet.version')}</dt>
            {origin?.version ? (
              <dd>
                <b title={run?.workflowVersionId}>v{origin.version.number}</b>
                {savedBy && <> · {t('runSheet.savedBy')} <ActorGlyph actor={savedBy} size="sm" withName /></>}
              </dd>
            ) : (
              <dd><code title={run?.workflowVersionId}>{run?.workflowVersionId?.slice(0, 12)}…</code></dd>
            )}
          </div>
        )}
        {run && (
          <div data-testid="run-sheet-mode">
            <dt>{t('runSheet.mode')}</dt>
            <dd data-testid={mode === 'test' ? 'active-run-test-data' : undefined}>
              {mode === 'test' ? t('testData.runBadge') : t(`runSheet.modeValue.${mode}`)}
            </dd>
          </div>
        )}
        <div>
          <dt>{t('runSheet.elapsed')}</dt>
          <dd title={run?.createdAt ? new Date(run.createdAt).toLocaleString(getResolvedLocale()) : undefined}>{duration ?? '—'}</dd>
        </div>
        {traceId && (
          <div>
            <dt>{t('runSheet.trace')}</dt>
            <dd>
              <button
                type="button"
                className="ui-text-button we-run-overview__copy"
                aria-label={t('rightPanel.runs.copyTraceAria', { id: traceId })}
                title={t('rightPanel.runs.copyTrace')}
                data-testid="run-sheet-trace"
                onClick={async () => {
                  try {
                    await navigator.clipboard.writeText(traceId)
                    addToast(t('rightPanel.runs.traceCopied'), 'success')
                  } catch {
                    addToast(t('rightPanel.runs.traceCopyFailed'), 'error')
                  }
                }}
              >
                <code>{traceId.slice(0, 8)}…</code>
              </button>
            </dd>
          </div>
        )}
        {run?.parentRunId && (
          <div>
            <dt>{t('replayLab.sourceRun')}</dt>
            <dd>
              <Button size="sm" variant="ghost" data-testid="run-sheet-source-run" onClick={() => onOpenRun(run.parentRunId as string)}>
                {run.parentRunId.slice(0, 8)}…
              </Button>
            </dd>
          </div>
        )}
      </dl>
    </section>
  )
}
