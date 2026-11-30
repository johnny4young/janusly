/**
 * One run's page: `RunsPanel` owns identity and actions, this component the tabs.
 *
 * Used by:
 * - `ActivityWorkspace.tsx` for a run's page and the detailed run history.
 *
 * Invariants:
 * - A waiting run's decision sits beside every tab, before the tab's content.
 * - Every tab reuses the loaded run projections; Timeline and Steps also read
 *   the run map feed, and Timeline reads the run activity.
 * - A and D decide the one open decision only while focus is inside the page,
 *   and not in the first second after the run on screen changes.
 * - Changing the active run resets to Overview so controls for a prior run
 *   cannot remain visually selected against a new identity.
 */

import {
  lazy,
  Suspense,
  useEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
} from 'react'

import { isKeyboardShortcutTypingTarget } from '../keyboard-shortcut-target'
import { getToolApprovalRequest } from '../run-observability'
import type { RunEvent } from '../types'
import { useT } from '../i18n'
import { PanelChrome } from './panel-primitives'
import { RerunStepDialog, RunExplainChat, RunsPanel, type RunsPanelProps } from './RunsPanel'
import './RunWorkspace.css'

const ReasoningPanel = lazy(() => import('./ReasoningPanel').then(module => ({ default: module.ReasoningPanel })))
const RunActorLanes = lazy(() => import('./RunActorLanes').then(module => ({ default: module.RunActorLanes })))
const RunStepsTable = lazy(() => import('./RunStepsTable').then(module => ({ default: module.RunStepsTable })))

export type RunWorkspaceView = 'overview' | 'timeline' | 'steps' | 'events' | 'ask'

type LoadRunUsage = (runId: string, signal: AbortSignal) => Promise<unknown>
type ReplayDecision = (eventId: string, nodeId: string, signal: AbortSignal) => Promise<unknown>

export type RunWorkspaceProps = Omit<
  RunsPanelProps,
  'mode' | 'renderSheet' | 'variant'
> & {
  eventsHasMore?: boolean
  onLoadOlderEvents?: () => void | Promise<void>
  onLoadRunUsage?: LoadRunUsage
  onReplayDecision?: ReplayDecision
  runsPanelVariant?: RunsPanelProps['variant']
}

const VIEW_ORDER: readonly RunWorkspaceView[] = ['overview', 'timeline', 'steps', 'events', 'ask']
const EMPTY_RUN_EVENTS: RunEvent[] = []
const DECISION_KEY_SETTLE_MS = 1_000

export type RunWorkspaceNavigationProps = {
  activeView: RunWorkspaceView
  hasActiveRun: boolean
  stepCount: number
  eventCount: number
  onSelectView: (view: RunWorkspaceView) => void
}

/** Accessible inner navigation shared by the Runs workspace and browser tests. */
export function RunWorkspaceNavigation({
  activeView,
  hasActiveRun,
  stepCount,
  eventCount,
  onSelectView,
}: RunWorkspaceNavigationProps) {
  const { t } = useT()
  const tabRefs = useRef<Partial<Record<RunWorkspaceView, HTMLButtonElement | null>>>({})

  const selectView = (nextView: RunWorkspaceView, focus = false) => {
    if (nextView !== 'overview' && !hasActiveRun) return
    onSelectView(nextView)
    if (focus) requestAnimationFrame(() => tabRefs.current[nextView]?.focus())
  }

  const handleTabKeyDown = (event: KeyboardEvent<HTMLButtonElement>) => {
    if (!['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(event.key)) return
    event.preventDefault()
    const availableViews = hasActiveRun ? VIEW_ORDER : VIEW_ORDER.slice(0, 1)
    const currentIndex = availableViews.indexOf(activeView)
    let nextIndex = currentIndex
    if (event.key === 'Home') nextIndex = 0
    else if (event.key === 'End') nextIndex = availableViews.length - 1
    else if (event.key === 'ArrowRight') nextIndex = (currentIndex + 1) % availableViews.length
    else nextIndex = (currentIndex - 1 + availableViews.length) % availableViews.length
    const nextView = availableViews[nextIndex]
    if (nextView) selectView(nextView, true)
  }

  const counts: Partial<Record<RunWorkspaceView, number>> = {
    steps: stepCount,
    events: eventCount,
  }
  return (
    <div className="we-run-workspace__controls">
      <div className="we-run-workspace__tabs" role="tablist" aria-label={t('runWorkspace.tabsAria')}>
        {VIEW_ORDER.map(tab => {
          const selected = activeView === tab
          const count = counts[tab]
          return (
            <button
              key={tab}
              ref={element => { tabRefs.current[tab] = element }}
              type="button"
              role="tab"
              id={`run-workspace-tab-${tab}`}
              aria-controls={`run-workspace-panel-${tab}`}
              aria-selected={selected}
              aria-label={count === undefined ? undefined : t(`runWorkspace.tab.${tab}Aria`, { count })}
              tabIndex={selected ? 0 : -1}
              disabled={tab !== 'overview' && !hasActiveRun}
              className="we-run-workspace__tab"
              data-testid={`run-workspace-tab-${tab}`}
              onClick={() => selectView(tab)}
              onKeyDown={handleTabKeyDown}
            >
              {t(`runWorkspace.tab.${tab}`)}
              {count !== undefined && <span aria-hidden="true">{count}</span>}
            </button>
          )
        })}
      </div>
    </div>
  )
}

/** Run sheet with accessible, keyboard-navigable tabs. */
export function RunWorkspace({
  onLoadRunUsage,
  onReplayDecision,
  eventsHasMore,
  onLoadOlderEvents,
  runsPanelVariant,
  ...runsProps
}: RunWorkspaceProps) {
  const { t } = useT()
  const { activeRunId } = runsProps
  const [selection, setSelection] = useState<{
    runId: string | null | undefined
    view: RunWorkspaceView
    askOpened?: boolean
  }>({ runId: activeRunId, view: 'overview' })
  const events = runsProps.runEvents ?? EMPTY_RUN_EVENTS
  const stepCount = useMemo(() => new Set([
    ...runsProps.runNodes.map(node => node.nodeId),
    ...events.flatMap(event => event.nodeId ?? []),
  ]).size, [events, runsProps.runNodes])
  const hasActiveRun = Boolean(activeRunId)
  const activeRun = runsProps.runs.find(run => run.id === activeRunId)
  const currentSelection = hasActiveRun && selection.runId === activeRunId ? selection : null
  const effectiveView = currentSelection?.view ?? 'overview'

  useEffect(() => {
    if (selection.runId === activeRunId) return
    setSelection({ runId: activeRunId, view: 'overview' })
  }, [activeRunId, selection.runId])

  // A run or decision swapped in must be seen before a key decides it.
  const decisionKey = useMemo(() => runsProps.runNodes
    .filter(node => node.status === 'waiting')
    .map(node => `${node.nodeId}:${getToolApprovalRequest(node)?.approvalId ?? ''}`)
    .join('|'), [runsProps.runNodes])
  const shownAt = useRef(0)
  useEffect(() => {
    shownAt.current = Date.now()
  }, [activeRunId, decisionKey])

  // The keys listen here, so focus held by the page around this moves inside.
  const rootRef = useRef<HTMLDivElement>(null)
  useEffect(() => {
    const root = rootRef.current
    const active = document.activeElement
    if (root && active instanceof HTMLElement && active !== document.body && active !== root && active.contains(root)) {
      root.focus({ preventScroll: true })
    }
  }, [activeRunId])

  const selectView = (nextView: RunWorkspaceView) => {
    if (nextView !== 'overview' && !hasActiveRun) return
    setSelection(current => ({
      runId: activeRunId,
      view: nextView,
      askOpened: nextView === 'ask' || current.askOpened,
    }))
  }

  // The wait pill moves focus to the decision beside the tabs; without one it opens Overview.
  const bodyRef = useRef<HTMLDivElement>(null)
  const openDecision = () => {
    const decision = bodyRef.current?.querySelector<HTMLElement>('.we-run-decision')
    if (!decision) return selectView('overview')
    decision.scrollIntoView({ block: 'nearest' })
    decision.focus()
  }

  const panelProps = (view: RunWorkspaceView) => ({
    id: `run-workspace-panel-${view}`,
    role: 'tabpanel',
    'aria-labelledby': `run-workspace-tab-${view}`,
    'data-testid': `run-workspace-panel-${view}`,
    hidden: effectiveView !== view,
  })
  const fallback = <p className="helper-text">{t('common.working')}</p>

  // Built here, not in renderSheet, so the sheet's one-second clock leaves them alone.
  const navigation = (
    <RunWorkspaceNavigation
      activeView={effectiveView}
      hasActiveRun={hasActiveRun}
      stepCount={stepCount}
      eventCount={events.length}
      onSelectView={selectView}
    />
  )
  const panels = (
    <>
      <section {...panelProps('timeline')}>
        {effectiveView === 'timeline' && activeRunId && (
          <Suspense fallback={fallback}>
            <RunActorLanes
              runId={activeRunId}
              run={activeRun}
              events={events}
              nodes={runsProps.runNodes}
              eventsHasMore={eventsHasMore}
              onLoadOlderEvents={onLoadOlderEvents}
              onOpenDecision={openDecision}
            />
          </Suspense>
        )}
      </section>
      <section {...panelProps('steps')}>
        {effectiveView === 'steps' && activeRunId && (
          <Suspense fallback={fallback}>
            <RunStepsTable
              runId={activeRunId}
              events={events}
              nodes={runsProps.runNodes}
              eventsHasMore={eventsHasMore}
              onLoadOlderEvents={onLoadOlderEvents}
              run={activeRun}
              RerunDialog={runsProps.canStartRuns === false ? undefined : RerunStepDialog}
            />
          </Suspense>
        )}
      </section>
      <section {...panelProps('events')}>
        {effectiveView === 'events' && (
          <Suspense fallback={fallback}>
            <PanelChrome
              title={t('rightPanel.reasoning.title')}
              description={t('rightPanel.reasoning.description')}
            >
              <ReasoningPanel
                events={events}
                eventsHasMore={eventsHasMore}
                onLoadOlderEvents={onLoadOlderEvents}
                activeRunId={activeRunId}
                onLoadRunUsage={onLoadRunUsage}
                onReplayDecision={onReplayDecision}
              />
            </PanelChrome>
          </Suspense>
        )}
      </section>
      {/* Stays mounted once opened: the conversation survives a look at another tab. */}
      <section {...panelProps('ask')}>
        {currentSelection?.askOpened && <RunExplainChat runId={activeRunId} />}
      </section>
    </>
  )

  // Scoped to the page: nothing is intercepted while focus is elsewhere or in a field or dialog.
  const decideByKey = (event: KeyboardEvent<HTMLDivElement>) => {
    const key = event.key.toLowerCase()
    if ((key !== 'a' && key !== 'd') || event.repeat || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return
    if (isKeyboardShortcutTypingTarget(event.target) || (event.target as HTMLElement).closest?.('[role="dialog"]')) return
    if (Date.now() - shownAt.current < DECISION_KEY_SETTLE_MS) return
    const button = bodyRef.current?.querySelector<HTMLButtonElement>(`[aria-keyshortcuts="${key}"]:not(:disabled)`)
    if (!button) return
    event.preventDefault()
    button.click()
  }

  return (
    <div ref={rootRef} tabIndex={-1} className="we-run-workspace" data-testid="run-workspace" onKeyDown={decideByKey}>
      <RunsPanel
        {...runsProps}
        variant={runsPanelVariant}
        renderSheet={({ header, overview, decision }) => (
          <>
            <header className="we-card we-run-sheet">
              {header}
              {navigation}
            </header>
            <div ref={bodyRef} className="we-run-workspace__body" data-decision={decision ? '' : undefined}>
              {decision}
              <div className="we-run-workspace__view">
                <section {...panelProps('overview')}>
                  {effectiveView === 'overview' && overview}
                </section>
                {panels}
              </div>
            </div>
          </>
        )}
      />
    </div>
  )
}
