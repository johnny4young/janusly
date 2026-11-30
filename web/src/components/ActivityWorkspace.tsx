import { readDeadLetterDetail } from '../lib/dead-letter-contract'
import {
  lazy,
  Suspense,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  type ReactNode,
} from 'react'
import {
  Activity,
  AlertTriangle,
  CheckCircle2,
  Clock3,
  CornerDownRight,
  History,
  ListChecks,
  RefreshCw,
  ShieldAlert,
  Wrench,
} from 'lucide-react'

import {
  ACTIVITY_FILTERS,
  buildActivityFeed,
  compactActivityTime,
  countActivityFeed,
  filterActivityFeed,
  fullActivityTime,
  groupActivityFeed,
  type ActivityFeedRow,
  type ActivityFilter,
} from '../activity-feed'
import { formatStatusLabel, getNodeLabel } from '../constants'
import { usePrefersReducedMotion } from '../hooks/usePrefersReducedMotion'
import { useVirtualList } from '../hooks/useVirtualList'
import { getResolvedLocale, useT } from '../i18n'
import type { DeadLetter } from './dead-letter-types'
import { EmptyView } from './panel-primitives'
import {
  consumeRecoveryQueueFocus,
  parseRecoveryQueueFocusEvent,
  RECOVERY_QUEUE_FOCUS_EVENT,
  type RecoveryQueueFocusRequest,
} from './recovery-queue-focus-bus'
import { onRouteChange, readRoute } from '../lib/route'
import type { RunWorkspaceProps } from './RunWorkspace'
import './ActivityWorkspace.css'
import { Button } from './ui/Button'

const RunWorkspace = lazy(() => import('./RunWorkspace').then(module => ({
  default: module.RunWorkspace,
})))
const ActivityRecoveryDetail = lazy(() => import('./ActivityRecoveryDetail').then(module => ({
  default: module.ActivityRecoveryDetail,
})))

const ACTIVITY_ROW_HEIGHT = 44
const ACTIVITY_COLUMNS = ['kind', 'workflow', 'step', 'status', 'time', 'run', 'next'] as const

const readRouteRunId = () => readRoute()?.runId ?? null

type ActivitySelection =
  | { kind: 'run'; id: string }
  | { kind: 'recovery'; id: string }

export type ActivityWorkspaceProps = RunWorkspaceProps & {
  deadLetters: DeadLetter[]
  activeRecoveryId?: string | null
  onSelectRecovery: (id: string | null) => void
  onClearActiveRun: () => void
  onOpenRecoveryTools: () => void
  canReadDeadLetters?: boolean
}

function filterIcon(filter: ActivityFilter) {
  if (filter === 'running') return <Activity size={13} aria-hidden="true" />
  if (filter === 'needs_action') return <Clock3 size={13} aria-hidden="true" />
  if (filter === 'failed') return <AlertTriangle size={13} aria-hidden="true" />
  if (filter === 'recovered') return <CheckCircle2 size={13} aria-hidden="true" />
  return <ListChecks size={13} aria-hidden="true" />
}

function ActivityRow({
  row: { item, nested },
  rowIndex,
  selected,
  onSelect,
}: {
  row: ActivityFeedRow
  rowIndex: number
  selected: boolean
  onSelect: () => void
}) {
  const { t } = useT()
  const recovery = item.kind === 'recovery' ? item.deadLetter : null
  const workflowName = item.workflowName || t('activity.unknownWorkflow')
  const status = item.kind === 'run' ? item.run.status : item.deadLetter.status
  const needsAction = item.category === 'needs_action'
  const displayedStatus = needsAction
    ? t('activity.filter.needs_action')
    : formatStatusLabel(status)
  const KindIcon = nested ? CornerDownRight : recovery ? ShieldAlert : Activity
  const nextAction = t(`activity.nextAction.${item.nextAction}`)
  const kind = t(`activity.kind.${item.kind}`)
  const step = recovery && (recovery.nodeType
    ? `${recovery.nodeId} · ${getNodeLabel(recovery.nodeType)}`
    : recovery.nodeId)
  const cells: Record<(typeof ACTIVITY_COLUMNS)[number], ReactNode> = {
    kind: (
      <button
        type="button"
        className="we-activity-row__open"
        data-testid={`activity-open-${item.key}`}
        aria-pressed={selected}
        title={[
          workflowName,
          step,
          displayedStatus,
          nextAction,
          item.runId,
          fullActivityTime(item.createdAt, getResolvedLocale()),
        ].filter(Boolean).join(' · ')}
        onClick={onSelect}
        aria-label={t('activity.rowAria', {
          kind,
          workflow: workflowName,
          status: displayedStatus,
          nextAction,
        })}
      >
        <KindIcon size={14} aria-hidden="true" />
        <span>{kind}</span>
      </button>
    ),
    workflow: nested ? workflowName : <strong>{workflowName}</strong>,
    step,
    status: (
      <span className="status-pill" data-status={needsAction ? 'waiting' : status}>{displayedStatus}</span>
    ),
    time: (
      <time dateTime={item.createdAt ?? undefined}>
        {compactActivityTime(item.createdAt, getResolvedLocale())}
      </time>
    ),
    run: <code>{item.runId.slice(0, 8)}…</code>,
    next: nextAction,
  }

  return (
    <div
      role="row"
      aria-rowindex={rowIndex}
      className="we-activity-row"
      data-selected={selected ? 'true' : 'false'}
      data-category={item.category}
      data-nested={nested ? 'true' : undefined}
      data-testid={`activity-row-${item.key}`}
    >
      {ACTIVITY_COLUMNS.map((column, index) => (
        <div role="cell" key={column} aria-colindex={index + 1} className={`we-activity-cell-${column}`}>
          {cells[column]}
        </div>
      ))}
    </div>
  )
}

export function ActivityWorkspace({
  deadLetters,
  activeRecoveryId = null,
  onSelectRecovery,
  onClearActiveRun,
  onOpenRecoveryTools,
  canReadDeadLetters = true,
  ...runWorkspaceProps
}: ActivityWorkspaceProps) {
  const { t } = useT()
  const [filter, setFilter] = useState<ActivityFilter>('all')
  const [pendingRunId, setPendingRunId] = useState<string | null>(null)
  const [offListRecovery, setOffListRecovery] = useState<DeadLetter | null>(null)
  const [showDetailedHistory, setShowDetailedHistory] = useState(false)
  const feedHeadingRef = useRef<HTMLHeadingElement | null>(null)
  const detailRef = useRef<HTMLElement | null>(null)
  const runPageRef = useRef<HTMLDivElement | null>(null)
  const reducedMotion = usePrefersReducedMotion()
  const { onOpenRun } = runWorkspaceProps
  const previousRunIdRef = useRef(runWorkspaceProps.activeRunId)
  // The URL names the run being opened (Back, Forward, a link); until it loads, the page waits rather than showing the last one.
  const routeRunId = useSyncExternalStore(onRouteChange, readRouteRunId, readRouteRunId)
  const selectedRunId = pendingRunId ?? routeRunId ?? runWorkspaceProps.activeRunId
  const selection: ActivitySelection | null = activeRecoveryId
    ? { kind: 'recovery', id: activeRecoveryId }
    : selectedRunId
      ? { kind: 'run', id: selectedRunId }
      : null
  const selectionKey = selection ? `${selection.kind}:${selection.id}` : null
  const offListRecoveryId = canReadDeadLetters && selection?.kind === 'recovery'
    && !deadLetters.some(item => item.id === selection.id)
    ? selection.id
    : null
  const feed = useMemo(
    () => buildActivityFeed(runWorkspaceProps.runs, deadLetters, runWorkspaceProps.workflows),
    [deadLetters, runWorkspaceProps.runs, runWorkspaceProps.workflows],
  )
  const counts = useMemo(() => countActivityFeed(feed), [feed])
  const filtered = useMemo(() => groupActivityFeed(filterActivityFeed(feed, filter)), [feed, filter])
  const selectedItem = selection
    ? feed.find(item => item.kind === selection.kind && item.entityId === selection.id) ?? null
    : null
  const selectedRecovery = selection?.kind === 'recovery'
    ? deadLetters.find(item => item.id === selection.id)
      ?? (canReadDeadLetters && offListRecovery?.id === selection.id ? offListRecovery : null)
    : null
  const {
    containerRef,
    visibleItems,
    totalHeight,
    startOffset,
  } = useVirtualList({
    items: filtered,
    rowHeight: ACTIVITY_ROW_HEIGHT,
    resetScrollKey: filter,
  })

  useEffect(() => {
    if (!selectionKey) return
    // A run's page replaces the list: it takes focus from the top, so its keys work at once.
    if (runPageRef.current) {
      const page = runPageRef.current
      // The decision keys listen on the run workspace, so focus goes inside it once it renders.
      const target = page.querySelector<HTMLElement>('[data-testid="run-workspace"]') ?? page
      target.focus({ preventScroll: true })
      page.scrollIntoView?.({ block: 'start' })
      return
    }
    const panel = detailRef.current
    if (!panel) return
    const bounds = panel.getBoundingClientRect()
    const offscreen = bounds.top >= window.innerHeight || bounds.bottom <= 0
    // Revealing detail is a courtesy, not a content dependency. Embedded or
    // simulated browsers without scrollIntoView must still retain the panel.
    if (offscreen && typeof panel.scrollIntoView === 'function') {
      panel.scrollIntoView({
        block: 'nearest',
        behavior: reducedMotion ? 'auto' : 'smooth',
      })
    }
    // Move assistive-technology context to the newly opened evidence without
    // adding another stop to the normal tab order.
    panel.focus({ preventScroll: true })
  }, [reducedMotion, selectionKey])

  const selectRun = useCallback((runId: string) => {
    setShowDetailedHistory(false)
    setPendingRunId(runId)
    onSelectRecovery(null)
    const opening = onOpenRun(runId)
    if (opening && typeof opening.then === 'function') {
      void opening.finally(() => {
        setPendingRunId(current => current === runId ? null : current)
      })
    }
  }, [onOpenRun, onSelectRecovery])

  const selectRecovery = useCallback((deadLetterId: string) => {
    setShowDetailedHistory(false)
    setPendingRunId(null)
    onSelectRecovery(deadLetterId)
    onClearActiveRun()
  }, [onClearActiveRun, onSelectRecovery])

  const adoptRecoveryRequest = useCallback((request: RecoveryQueueFocusRequest) => {
    setShowDetailedHistory(false)
    setPendingRunId(null)
    onClearActiveRun()
    if (request.deadLetterId) {
      setFilter('all')
      onSelectRecovery(request.deadLetterId)
      return
    }
    onSelectRecovery(null)
    setFilter('needs_action')
    requestAnimationFrame(() => feedHeadingRef.current?.focus())
  }, [onClearActiveRun, onSelectRecovery])

  useEffect(() => {
    const pending = consumeRecoveryQueueFocus()
    if (pending) adoptRecoveryRequest(pending)
    const onFocus = (event: Event) => {
      const request = consumeRecoveryQueueFocus() ?? parseRecoveryQueueFocusEvent(event)
      if (request) adoptRecoveryRequest(request)
    }
    window.addEventListener(RECOVERY_QUEUE_FOCUS_EVENT, onFocus)
    return () => window.removeEventListener(RECOVERY_QUEUE_FOCUS_EVENT, onFocus)
  }, [adoptRecoveryRequest])

  useEffect(() => {
    const activeRunId = runWorkspaceProps.activeRunId
    if (activeRunId && activeRunId !== previousRunIdRef.current) {
      setShowDetailedHistory(false)
      setPendingRunId(null)
    }
    previousRunIdRef.current = activeRunId
  }, [runWorkspaceProps.activeRunId])

  useEffect(() => {
    if (!offListRecoveryId) {
      setOffListRecovery(null)
      return
    }
    const controller = new AbortController()
    readDeadLetterDetail(offListRecoveryId, controller.signal)
      .then(value => {
        if (!controller.signal.aborted) setOffListRecovery(value)
      })
      .catch(() => {
        if (!controller.signal.aborted) setOffListRecovery(null)
      })
    return () => controller.abort()
  }, [offListRecoveryId])

  if (showDetailedHistory) {
    return (
      <div
        className="we-activity-workspace"
        data-testid="activity-workspace"
        data-mode="run-history"
      >
        <div className="we-card split-row we-activity-advanced-banner">
          <div>
            <span className="section-kicker">{t('activity.advanced.kicker')}</span>
            <strong>{t('activity.advanced.runHistory')}</strong>
          </div>
          <Button
            size="sm"
           
           
            onClick={() => setShowDetailedHistory(false)}
          >
            {t('activity.advanced.back')}
          </Button>
        </div>
        <div data-testid="activity-run-history">
          <Suspense fallback={<p className="helper-text">{t('common.working')}</p>}>
            <RunWorkspace {...runWorkspaceProps} />
          </Suspense>
        </div>
      </div>
    )
  }

  if (selection?.kind === 'run') {
    return (
      <div ref={runPageRef} tabIndex={-1} className="we-run-page" data-testid="run-page">
        <Suspense fallback={<p className="helper-text">{t('common.working')}</p>}>
          {runWorkspaceProps.activeRunId === selection.id ? (
            <RunWorkspace {...runWorkspaceProps} runsPanelVariant="activity-detail" />
          ) : (
            <p className="we-card we-activity-detail__state" role="status">{t('activity.runDetail.loading')}</p>
          )}
        </Suspense>
      </div>
    )
  }

  return (
    <div className="we-activity-workspace" data-testid="activity-workspace">
      <header className="we-card we-activity-header">
        <div className="we-activity-header__copy">
          <span className="section-kicker">{t('activity.kicker')}</span>
          <div>
            <h1>{t('activity.title')}</h1>
            <p>{t('activity.description')}</p>
          </div>
        </div>
        <div className="we-activity-header__tools">
          <Button
            size="sm"
           
           
            data-testid="activity-refresh"
            onClick={() => void runWorkspaceProps.onRefreshPlatform()}
          >
            <RefreshCw size={12} aria-hidden="true" />
            {t('common.refresh')}
          </Button>
          <Button
            size="sm"
           
           
            data-testid="activity-open-run-history"
            onClick={() => {
              setPendingRunId(null)
              onSelectRecovery(null)
              setShowDetailedHistory(true)
            }}
          >
            <History size={12} aria-hidden="true" />
            {t('activity.advanced.runHistory')}
          </Button>
          {canReadDeadLetters && (
            <Button
              size="sm"
             
             
              data-testid="activity-open-recovery-tools"
              onClick={onOpenRecoveryTools}
            >
              <Wrench size={12} aria-hidden="true" />
              {t('activity.advanced.recoveryTools')}
            </Button>
          )}
        </div>
        <div
          className="we-activity-filters"
          role="group"
          aria-label={t('activity.filtersAria')}
        >
          {ACTIVITY_FILTERS.map(value => (
            <Button
              size="sm"
              className="we-activity-filter"
              key={value}
             
             
              aria-pressed={filter === value}
              onClick={() => setFilter(value)}
              data-testid={`activity-filter-${value}`}
            >
              {filterIcon(value)}
              <span>{t(`activity.filter.${value}`)}</span>
              <strong>{counts[value]}</strong>
            </Button>
          ))}
        </div>
      </header>

      <div className="we-activity-layout" data-has-detail={selection ? 'true' : 'false'}>
        <section className="we-card we-activity-feed">
          <div className="split-row we-activity-feed__heading">
            <div>
              <h2 id="activity-feed-heading" ref={feedHeadingRef} tabIndex={-1}>{t('activity.feed.title')}</h2>
              <p>{t('activity.feed.description')}</p>
            </div>
            <span aria-live="polite">{t('activity.feed.count', { count: filtered.length })}</span>
          </div>

          {filtered.length === 0 ? (
            <EmptyView
              icon={<Activity size={22} />}
              title={t(feed.length === 0 ? 'activity.empty.title' : 'activity.noMatches.title')}
              body={t(feed.length === 0 ? 'activity.empty.body' : 'activity.noMatches.body')}
              cta={feed.length > 0 ? {
                label: t('activity.filter.all'),
                onClick: () => setFilter('all'),
              } : undefined}
            />
          ) : (
            <div
              role="table"
              aria-rowcount={filtered.length + 1}
              aria-colcount={ACTIVITY_COLUMNS.length}
              className="we-activity-feed__table"
              aria-label={t('activity.feed.listAria')}
            >
              <div role="rowgroup" className="we-activity-feed__head">
                <div role="row" aria-rowindex={1} className="we-activity-row">
                  {ACTIVITY_COLUMNS.map((column, index) => (
                    <div role="columnheader" key={column} aria-colindex={index + 1} className={`we-activity-cell-${column}`}>
                      {t(`activity.table.${column}`)}
                    </div>
                  ))}
                </div>
              </div>
              {/* The header stays outside the scroller so the virtual height matches its scroll range. */}
              <div ref={containerRef} className="we-activity-feed__list" data-testid="activity-feed-list">
                <div style={{ height: totalHeight, position: 'relative' }}>
                  <div role="rowgroup" style={{ transform: `translateY(${startOffset}px)` }}>
                    {visibleItems.map(({ item: row, index }) => (
                      <ActivityRow
                        key={row.item.key}
                        row={row}
                        rowIndex={index + 2}
                        selected={selectedItem?.key === row.item.key}
                        onSelect={() => {
                          if (row.item.kind === 'run') selectRun(row.item.entityId)
                          else selectRecovery(row.item.entityId)
                        }}
                      />
                    ))}
                  </div>
                </div>
              </div>
            </div>
          )}
        </section>

        {selection && (
          <aside
            ref={detailRef}
            tabIndex={-1}
            className="we-card we-activity-detail"
            data-testid="activity-detail"
          >
            <Suspense fallback={<p className="helper-text">{t('common.working')}</p>}>
              {selectedRecovery ? (
                <ActivityRecoveryDetail
                  deadLetter={selectedRecovery}
                  initialDetail={selectedRecovery === offListRecovery
                    ? offListRecovery
                    : undefined}
                  onOpenRun={selectRun}
                  onReplay={runWorkspaceProps.onReplayDeadLetter}
                  onResolve={runWorkspaceProps.onResolveDeadLetter}
                  canReplay={runWorkspaceProps.canReplayDeadLetters}
                  canResolve={runWorkspaceProps.canResolveDeadLetters}
                  canStartRuns={runWorkspaceProps.canStartRuns}
                  canUseRecovery={runWorkspaceProps.canUseRecovery}
                />
              ) : (
                <p className="we-activity-detail__state" role="status">
                  {t('activity.recoveryDetail.loadingEvidence')}
                </p>
              )}
            </Suspense>
          </aside>
        )}
      </div>
    </div>
  )
}
