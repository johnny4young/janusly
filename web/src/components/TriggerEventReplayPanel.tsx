/**
 * Recent inbound trigger events & 1-click validation-mode replay panel.
 *
 * Mounted inside `WebhookReceivedConfigEditor` whenever a workflow id is
 * available. Lists bounded, redacted historical events from
 * `GET /v1/workflows/{id}/trigger-events` and starts validation-mode replays
 * via `POST /v1/workflows/{id}/replay-event` without executing write side effects.
 */

import { useCallback, useEffect, useRef, useState } from 'react'
import { ExternalLink, Play, RefreshCw } from 'lucide-react'
import { contractApi } from '../api'
import { getResolvedLocale, tApiError, useT } from '../i18n'
import { sessionCan } from '../identity-context'
import { isGetWorkflowsIdTriggerEventsResponse } from '../lib/api-guards/operations/GetWorkflowsIdTriggerEvents'
import { isPostWorkflowsIdReplayEventResponse } from '../lib/api-guards/operations/PostWorkflowsIdReplayEvent'
import type { ApiResponse } from '../lib/api-types.generated'
import { PLATFORM_TAG, useInvalidationNonce } from '../lib/query-cache'
import { relativeTime } from '../lib/relative-time'
import { useWorkflowStore } from '../store'
import { Button } from './ui/Button'
import './TriggerEventReplayPanel.css'

type TriggerEventItem = ApiResponse<'GET /workflows/{id}/trigger-events'>['events'][number]

type ReplayReceipt = {
  runId: string
  sourceTriggerEventId: string
}

const TRIGGER_EVENT_TAGS = [PLATFORM_TAG, 'workflows', 'runs'] as const

function isAbortError(error: unknown): boolean {
  return error instanceof DOMException && error.name === 'AbortError'
}

function formatPayloadPreview(preview: string): string {
  try {
    return JSON.stringify(JSON.parse(preview), null, 2)
  } catch {
    return preview
  }
}

function statusMeta(event: TriggerEventItem): {
  tone: 'success' | 'warning' | 'info' | 'danger' | 'neutral'
  labelKey: string | null
} {
  if (event.skippedReason === 'resource_deduplicated') {
    return { tone: 'warning', labelKey: 'rightPanel.triggerEvents.status.deduplicated' }
  }
  switch (event.status) {
    case 'started':
      return { tone: 'success', labelKey: 'rightPanel.triggerEvents.status.started' }
    case 'skipped':
      return { tone: 'warning', labelKey: 'rightPanel.triggerEvents.status.skipped' }
    case 'buffered':
      return { tone: 'info', labelKey: 'rightPanel.triggerEvents.status.buffered' }
    case 'backfilling':
      return { tone: 'info', labelKey: 'rightPanel.triggerEvents.status.backfilling' }
    case 'failed':
      return { tone: 'danger', labelKey: 'rightPanel.triggerEvents.status.failed' }
    default:
      return { tone: 'neutral', labelKey: null }
  }
}

export type TriggerEventReplayPanelProps = {
  workflowId: string
  /** Optional permission overrides for isolated component tests. */
  canRead?: boolean
  canReplay?: boolean
}

export function TriggerEventReplayPanel({
  workflowId,
  canRead,
  canReplay,
}: TriggerEventReplayPanelProps) {
  const { t } = useT()
  const identityContext = useWorkflowStore(state => state.identityContext)
  const storeWorkflowId = useWorkflowStore(state => state.currentWorkflowId)
  const storeWorkflowSaved = useWorkflowStore(state => state.currentWorkflowSaved)
  const addToast = useWorkflowStore(state => state.addToast)
  const bumpPlatformVersion = useWorkflowStore(state => state.bumpPlatformVersion)
  const invalidationNonce = useInvalidationNonce(TRIGGER_EVENT_TAGS)

  const effectiveCanRead = canRead ?? sessionCan(identityContext, 'runs.read')
  const effectiveCanReplay = canReplay ?? sessionCan(identityContext, 'runs.start')
  const isUnsavedCurrent = workflowId === storeWorkflowId && !storeWorkflowSaved

  const [events, setEvents] = useState<TriggerEventItem[]>([])
  const [loading, setLoading] = useState(false)
  const [loadError, setLoadError] = useState<string | null>(null)
  const [refreshNonce, setRefreshNonce] = useState(0)
  const [replayingId, setReplayingId] = useState<string | null>(null)
  const [replayError, setReplayError] = useState<string | null>(null)
  const [lastReplay, setLastReplay] = useState<ReplayReceipt | null>(null)
  const activeWorkflowRef = useRef(workflowId)
  activeWorkflowRef.current = workflowId

  useEffect(() => {
    setLastReplay(null)
    setReplayError(null)
    setReplayingId(null)
  }, [workflowId])

  useEffect(() => {
    if (!effectiveCanRead || isUnsavedCurrent) {
      setEvents([])
      setLoadError(null)
      setLoading(false)
      return
    }
    const controller = new AbortController()
    setLoading(true)
    setLoadError(null)
    contractApi(
      'GET /workflows/{id}/trigger-events',
      `/v1/workflows/${encodeURIComponent(workflowId)}/trigger-events`,
      undefined,
      { signal: controller.signal, guard: isGetWorkflowsIdTriggerEventsResponse },
    )
      .then((response) => {
        if (controller.signal.aborted) return
        setEvents(response.events)
        setLoading(false)
      })
      .catch((error: unknown) => {
        if (controller.signal.aborted || isAbortError(error)) return
        setLoadError(tApiError(error) || t('rightPanel.triggerEvents.loadError'))
        setLoading(false)
      })
    return () => controller.abort()
  }, [effectiveCanRead, invalidationNonce, isUnsavedCurrent, refreshNonce, t, workflowId])

  const openRun = useCallback((runId: string) => {
    const store = useWorkflowStore.getState()
    store.setRunId(runId)
    store.setRunDetail({
      id: runId,
      workflowId,
      status: 'running',
      replayMode: 'validation',
    })
    store.setActiveTab('runs')
    store.bumpPlatformVersion()
  }, [workflowId])

  const handleReplay = async (eventId: string) => {
    if (!effectiveCanReplay || replayingId !== null) return
    setReplayingId(eventId)
    setReplayError(null)
    try {
      const store = useWorkflowStore.getState()
      const useCurrentDraft = store.currentWorkflowId === workflowId && store.workflowDirty && store.nodes.length > 0
      const body = useCurrentDraft
        ? { triggerEventId: eventId, workflow: store.getWorkflowJson() }
        : { triggerEventId: eventId }
      const result = await contractApi(
        'POST /workflows/{id}/replay-event',
        `/v1/workflows/${encodeURIComponent(workflowId)}/replay-event`,
        body,
        { guard: isPostWorkflowsIdReplayEventResponse },
      )
      if (activeWorkflowRef.current !== workflowId) return
      setLastReplay({ runId: result.runId, sourceTriggerEventId: result.sourceTriggerEventId })
      bumpPlatformVersion()
      addToast(
        t('rightPanel.triggerEvents.replayStartedToast', { runId: result.runId.slice(0, 8) }),
        'success',
        {
          label: t('rightPanel.triggerEvents.openRun'),
          onClick: () => openRun(result.runId),
        },
      )
    } catch (error: unknown) {
      if (activeWorkflowRef.current !== workflowId) return
      const message = tApiError(error)
      setReplayError(message)
      addToast(message, 'error')
    } finally {
      if (activeWorkflowRef.current === workflowId) {
        setReplayingId(null)
      }
    }
  }

  if (!effectiveCanRead) return null

  const locale = getResolvedLocale()

  return (
    <section
      className="trigger-events-panel"
      data-testid="trigger-event-replay-panel"
      aria-labelledby="trigger-events-panel-title"
    >
      <div className="trigger-events-panel__header">
        <h4 id="trigger-events-panel-title" className="trigger-events-panel__title">
          {t('rightPanel.triggerEvents.title')}
        </h4>
        {!isUnsavedCurrent && (
          <Button
            size="sm"
            variant="ghost"
            leadingIcon={<RefreshCw size={12} />}
            loading={loading}
            data-testid="trigger-events-refresh"
            onClick={() => setRefreshNonce(count => count + 1)}
          >
            {t('rightPanel.triggerEvents.refresh')}
          </Button>
        )}
      </div>

      {isUnsavedCurrent && (
        <p className="helper-text" data-testid="trigger-events-unsaved">
          {t('rightPanel.triggerEvents.unsaved')}
        </p>
      )}

      {!isUnsavedCurrent && lastReplay && (
        <div
          className="trigger-events-panel__notice"
          role="status"
          data-testid="trigger-event-replay-confirmation"
        >
          <div className="trigger-events-panel__notice-copy">
            <span className="we-pill" data-tone="validation">
              {t('rightPanel.triggerEvents.validationBadge')}
            </span>
            <span className="mono" title={lastReplay.runId}>
              {t('rightPanel.triggerEvents.replayConfirmation', { runId: lastReplay.runId.slice(0, 8) })}
            </span>
          </div>
          <Button
            size="sm"
            variant="secondary"
            leadingIcon={<ExternalLink size={12} />}
            data-testid="trigger-event-open-run"
            onClick={() => openRun(lastReplay.runId)}
          >
            {t('rightPanel.triggerEvents.openRun')}
          </Button>
        </div>
      )}

      {!isUnsavedCurrent && replayError && (
        <p className="trigger-events-panel__error" role="alert" data-testid="trigger-event-replay-error">
          {replayError}
        </p>
      )}

      {!isUnsavedCurrent && loadError && (
        <p className="trigger-events-panel__error" role="alert" data-testid="trigger-events-error">
          {loadError}
        </p>
      )}

      {!isUnsavedCurrent && loading && events.length === 0 && (
        <p className="helper-text" role="status" data-testid="trigger-events-loading">
          {t('rightPanel.triggerEvents.loading')}
        </p>
      )}

      {!isUnsavedCurrent && !loading && !loadError && events.length === 0 && (
        <p className="helper-text" data-testid="trigger-events-empty">
          {t('rightPanel.triggerEvents.empty')}
        </p>
      )}

      {!isUnsavedCurrent && events.length > 0 && (
        <div className="trigger-events-panel__list" data-testid="trigger-events-list">
          {events.map((event) => {
            const meta = statusMeta(event)
            const statusText = meta.labelKey ? t(meta.labelKey) : event.status
            const isReplaying = replayingId === event.id
            return (
              <article
                key={event.id}
                className="trigger-events-panel__row"
                data-testid={`trigger-event-${event.id}`}
              >
                <div className="trigger-events-panel__row-top">
                  <div className="trigger-events-panel__identity">
                    <span className="trigger-events-panel__event-type">
                      {event.eventType ?? event.triggerType}
                    </span>
                    {event.provider && (
                      <span className="we-pill" data-tone="neutral">
                        {event.provider}
                      </span>
                    )}
                  </div>
                  <span
                    className="we-pill"
                    data-tone={meta.tone}
                    title={event.skippedReason ?? undefined}
                    data-testid={`trigger-event-status-${event.id}`}
                  >
                    {statusText}
                  </span>
                </div>

                <div className="trigger-events-panel__meta">
                  {event.createdAt ? (
                    <time
                      className="trigger-events-panel__time"
                      dateTime={event.createdAt}
                      title={new Date(event.createdAt).toLocaleString(locale)}
                    >
                      {relativeTime(event.createdAt, locale)}
                    </time>
                  ) : (
                    <span className="trigger-events-panel__time" />
                  )}
                  {effectiveCanReplay && (
                    <Button
                      size="sm"
                      variant="secondary"
                      leadingIcon={<Play size={12} />}
                      loading={isReplaying}
                      loadingLabel={t('rightPanel.triggerEvents.replaying')}
                      disabled={replayingId !== null && !isReplaying}
                      data-testid={`trigger-event-replay-${event.id}`}
                      onClick={() => { void handleReplay(event.id) }}
                    >
                      {t('rightPanel.triggerEvents.replayButton')}
                    </Button>
                  )}
                </div>

                <details className="trigger-events-panel__payload" data-testid={`trigger-event-payload-${event.id}`}>
                  <summary>{t('rightPanel.triggerEvents.payloadPreview')}</summary>
                  <pre className="trigger-events-panel__json">{formatPayloadPreview(event.payloadPreview)}</pre>
                </details>
              </article>
            )
          })}
        </div>
      )}
    </section>
  )
}
