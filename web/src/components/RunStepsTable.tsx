import { useMemo, useState, type ComponentType } from 'react'
import { RotateCcw } from 'lucide-react'

import { formatCompactDuration, formatStatusLabel } from '../constants'
import { useNow } from '../hooks/useNow'
import { useRunMap } from '../hooks/useRunMap'
import { useT } from '../i18n'
import { isTerminalRunStatus } from '../lib/status'
import { agentActor, type Actor } from '../lib/actors'
import { agentStepName, isAgentStepType } from '../run-map'
import { getRunStepTitles, waitsForPerson } from '../run-observability'
import { firstStart, projectRunSteps } from '../run-steps'
import type { RunEvent, RunNode, RunSummary } from '../types'
import { LoadOlderEvents } from './LoadOlderEvents'
import { ActorGlyph } from './ui/ActorGlyph'
import { Button } from './ui/Button'
import './RunStepsTable.css'


/** The Steps tab: one row per step with who ran it, its attempts, how long it took and where it stands. */
export function RunStepsTable({
  runId,
  events,
  nodes,
  eventsHasMore,
  onLoadOlderEvents,
  run,
  RerunDialog,
}: {
  runId: string
  events: RunEvent[]
  nodes: RunNode[]
  eventsHasMore?: boolean
  onLoadOlderEvents?: () => void | Promise<void>
  run?: RunSummary
  /** Injected so this lazy chunk does not preload everything the run panel needs. */
  RerunDialog?: ComponentType<{ runId: string; nodeId: string; onClose: () => void }>
}) {
  const { t } = useT()
  const snapshot = useRunMap(runId)
  const [rerunNodeId, setRerunNodeId] = useState<string | null>(null)
  const canRerun = RerunDialog && run && !run.replayMode && isTerminalRunStatus(run.status)
  const live = run ? !isTerminalRunStatus(run.status) : false
  const now = useNow(live)
  const steps = useMemo(() => {
    const list = projectRunSteps(events, nodes).steps
    return list.sort((a, b) => (firstStart(a) ?? Number.POSITIVE_INFINITY) - (firstStart(b) ?? Number.POSITIVE_INFINITY))
  }, [events, nodes])
  const mapNodes = useMemo(() => new Map((snapshot?.map.nodes ?? []).map(node => [node.nodeId, node])), [snapshot])
  const rows = useMemo(() => new Map(nodes.map(node => [node.nodeId, node])), [nodes])
  const title = useMemo(() => getRunStepTitles(run), [run])

  return (
    <div className="we-card we-run-steps" data-testid="run-steps-table">
      {steps.length === 0 ? (
        <p className="helper-text">{t('runWorkspace.steps.empty')}</p>
      ) : (
        <table aria-label={t('runWorkspace.steps.aria')}>
          <thead>
            <tr>
              <th scope="col">{t('runWorkspace.steps.col.step')}</th>
              <th scope="col">{t('runWorkspace.steps.col.who')}</th>
              <th scope="col">{t('runWorkspace.steps.col.attempts')}</th>
              <th scope="col">{t('runWorkspace.steps.col.took')}</th>
              <th scope="col">{t('runWorkspace.steps.col.status')}</th>
              {canRerun && <th scope="col"><span className="we-sr-only">{t('runWorkspace.steps.col.actions')}</span></th>}
            </tr>
          </thead>
          <tbody>
            {steps.map(step => {
              const mapNode = mapNodes.get(step.nodeId)
              const row = rows.get(step.nodeId)
              const agent = isAgentStepType(mapNode?.type)
              const needsPerson = row !== undefined && waitsForPerson(row)
              const lease = mapNode?.writeLease ?? null
              const start = firstStart(step)
              const last = step.attempts.at(-1)
              const end = last?.finishedAt ?? (live ? now : null)
              const took = start !== null && end !== null ? formatCompactDuration(Math.max(0, end - start)) : '—'
              const attempts = mapNode?.attempts ?? row?.attempts ?? step.attempts.length
              let who: Actor = { kind: 'system', name: null, monogram: null }
              let status = formatStatusLabel(step.status)
              if (needsPerson) {
                who = { kind: 'person', name: t('runWorkspace.steps.waitingForPerson'), monogram: null }
                status = t('runWorkspace.steps.needsPerson')
              } else if (agent) {
                who = agentActor(agentStepName(snapshot?.map, step.nodeId) ?? title(step.nodeId))
                if (step.status === 'succeeded' && !lease) status = t('runWorkspace.steps.doneReadOnly')
              }
              const error = step.status === 'failed' ? last?.error ?? null : null
              return (
                <tr key={step.nodeId} data-testid={`run-step-${step.nodeId}`} data-needs-person={needsPerson || undefined}>
                  <th scope="row">
                    <span className="we-run-steps__name" title={step.nodeId}>{title(step.nodeId)}</span>
                    {lease && <span className="we-run-steps__write">{t('runWorkspace.steps.write')}</span>}
                    {error && <p className="we-run-steps__error" title={error}>{error}</p>}
                    {step.attempts.length > 1 && (
                      <details className="we-run-steps__history" data-testid={`run-step-history-${step.nodeId}`}>
                        <summary>{t('runWorkspace.steps.retries', { count: step.attempts.length - 1 })}</summary>
                        <ol>
                          {step.attempts.map(item => (
                            <li key={item.attempt}>
                              {[
                                t('rightPanel.runs.nodeAttempt', { count: item.attempt }),
                                item.outcome === 'retried' ? t('runWorkspace.steps.retried') : formatStatusLabel(item.outcome),
                                item.startedAt === null ? null : formatCompactDuration(Math.max(0, (item.finishedAt ?? now) - item.startedAt)),
                              ].filter(Boolean).join(' · ')}
                              {item.error && <p title={item.error}>{item.error}</p>}
                            </li>
                          ))}
                        </ol>
                      </details>
                    )}
                  </th>
                  <td><ActorGlyph actor={who} size="sm" withName /></td>
                  <td data-testid={`run-step-attempts-${step.nodeId}`}>{attempts}</td>
                  <td className="we-run-steps__took">{took}</td>
                  <td>
                    <span className="status-pill" title={status} data-status={step.status} data-testid={`run-step-status-${step.nodeId}`}>
                      {status}
                    </span>
                  </td>
                  {canRerun && (
                    <td>
                      {step.status !== 'pending' && step.status !== 'skipped' && (
                        <Button
                          size="icon"
                          variant="ghost"
                          aria-label={t('runWorkspace.rerun.title', { nodeId: step.nodeId })}
                          title={t('runWorkspace.rerun.title', { nodeId: step.nodeId })}
                          data-testid={`run-step-rerun-${step.nodeId}`}
                          onClick={() => setRerunNodeId(step.nodeId)}
                        >
                          <RotateCcw size={13} aria-hidden="true" />
                        </Button>
                      )}
                    </td>
                  )}
                </tr>
              )
            })}
          </tbody>
        </table>
      )}
      {eventsHasMore && onLoadOlderEvents && <LoadOlderEvents onLoad={onLoadOlderEvents} />}
      {canRerun && rerunNodeId && (
        <RerunDialog runId={run.id} nodeId={rerunNodeId} onClose={() => setRerunNodeId(null)} />
      )}
    </div>
  )
}
