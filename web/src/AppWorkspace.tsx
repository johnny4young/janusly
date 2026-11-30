import { lazy, memo, Suspense, type ReactNode } from 'react'
import type {
  Connection,
  EdgeMouseHandler,
  NodeMouseHandler,
  OnEdgesChange,
  OnNodesChange,
} from '@xyflow/react'
import {
  Activity,
  ChevronRight,
  PlayCircle,
  Search,
  ShieldAlert,
  ShieldCheck,
} from 'lucide-react'
import { Layout } from './Layout'
import { BrandMark } from './components/BrandMark'
import { BudgetBlockedBanner } from './components/BudgetBlockedBanner'
import { BuilderSidebar } from './components/BuilderSidebar'
import { ErrorBoundary } from './components/ErrorBoundary'
import { useRouteOpsSection } from './components/operations-section-bus'
import { PanelErrorFallback } from './components/PanelErrorFallback'
import { UserMenu } from './components/UserMenu'
import { WorkspaceArea, WorkspaceAreaLoading } from './components/WorkspaceArea'
import { WorkflowHealthBadge } from './components/WorkflowHealthBadge'
import { WorkflowReadinessBadge } from './components/WorkflowReadinessBadge'
import type { CommandPaletteProps } from './components/CommandPalette'
import type { RecoveryCenterPanelProps } from './components/RecoveryCenterPanel'
import type { RightPanelProps } from './components/RightPanel'
import type { RunInputDialogProps } from './components/RunInputDialog'
import {
  getCanvasVisibility,
  isCanvasTab,
  type ActiveTab,
  type AiHealth,
  type ReadinessResult,
  type RunNode,
  type RunSummary,
  type WorkflowGraphEdge,
  type WorkflowGraphNode,
} from './types'
import {
  getWorkspaceDestination,
  workspaceDestinationForTab,
  workspaceSectionForTab,
} from './workspace-locations'
import { DOCS_URL } from './docs-link'
import { useT } from './i18n'
import { readBuildId } from './lib/build-id'

const CanvasWorkspace = lazy(() => import('./components/CanvasWorkspace').then((module) => ({
  default: module.CanvasWorkspace,
})))
const RunObservationWorkspace = lazy(() => import('./components/CanvasWorkspace').then((module) => ({
  default: module.RunObservationWorkspace,
})))
const RecoveryCenterPanel = lazy(() => import('./components/RecoveryCenterPanel').then((module) => ({
  default: module.RecoveryCenterPanel,
})))
const RightPanel = lazy(() => import('./components/RightPanel').then((module) => ({
  default: module.RightPanel,
})))
// Ships with the panel beside it, so the top bar adds no chunk or eager code.
const WorkspaceSectionNav = lazy(() => import('./components/RightPanel').then((module) => ({
  default: module.WorkspaceSectionNav,
})))
const RunInputDialog = lazy(() => import('./components/RunInputDialog').then((module) => ({
  default: module.RunInputDialog,
})))
const CommandPalette = lazy(() => import('./components/CommandPalette').then((module) => ({
  default: module.CommandPalette,
})))
const SnippetInsertMenu = lazy(() => import('./components/SnippetInsertMenu').then((module) => ({
  default: module.SnippetInsertMenu,
})))
const ShortcutsModal = lazy(() => import('./components/ShortcutsModal').then((module) => ({
  default: module.ShortcutsModal,
})))

type WorkspaceEnvironment = 'sandbox' | 'production'
type RecoveryPosture = 'blocked' | 'attention' | 'clear'
export type StreamStatus = 'idle' | 'connecting' | 'connected' | 'closed' | 'error'

type CanvasModel = {
  activated: boolean
  nodes: WorkflowGraphNode[]
  edges: WorkflowGraphEdge[]
  onNodesChange: OnNodesChange<WorkflowGraphNode>
  onEdgesChange: OnEdgesChange<WorkflowGraphEdge>
  onConnect: (connection: Connection) => void
  onNodeClick: NodeMouseHandler<WorkflowGraphNode>
  onEdgeClick: EdgeMouseHandler<WorkflowGraphEdge>
  onAddNode: (type: string, position?: { x: number; y: number }) => void
  onOpenAiStudio: () => void
  readOnly: boolean
  workflowId: string
  viewportWorkflowId?: string
}

type HeaderModel = {
  environment: WorkspaceEnvironment
  organizationLabel: string
  workflowName: string
  workflowSaved: boolean
  workflowId: string
  workflowVersion: number | null
  workflowRunsCount: number
  aiHealth: AiHealth | null
  streamStatus: StreamStatus
  recoveryPosture: RecoveryPosture
  recoveryBlockerCount: number
  openRecoveryCount: number
  activeRunCount: number
}

type AppWorkspaceProps = {
  activeTab: ActiveTab
  permissions: readonly string[]
  header: HeaderModel
  rightPanel: Omit<RightPanelProps, 'tab' | 'permissions'>
  canvas: CanvasModel
  home: RecoveryCenterPanelProps
  observedRun?: RunSummary
  runNodes: RunNode[]
  runInput: (Omit<RunInputDialogProps, 'onCancel'> & { onCancel: () => void }) | null
  palette: CommandPaletteProps & { visible: boolean }
  shortcutsOpen: boolean
  snippetMenuOpen: boolean
  onWorkflowNameChange: (name: string) => void
  onValidate: () => unknown
  onSave: () => unknown
  onStart: () => unknown
  onOpenTab: (tab: ActiveTab) => void
  onOpenHelp: () => void
  onOpenRecovery: () => void
  onRecoverRunNode: (runId: string, nodeId: string) => void
  /** Leaves an open run's page for the Activity list. */
  onCloseRun: () => void
  onReadinessResult: (result: ReadinessResult | null) => void
  onOpenPalette: () => void
  onCloseShortcuts: () => void
  onCloseSnippetMenu: () => void
}

function WorkspaceContent(props: AppWorkspaceProps) {
  const { t } = useT()
  const {
    activeTab,
    permissions,
    header,
    canvas,
    home,
    observedRun,
    runNodes,
  } = props
  const authoringMode = isCanvasTab(activeTab)
  const destination = getWorkspaceDestination(workspaceDestinationForTab(activeTab))
  const section = workspaceSectionForTab(activeTab)
  const destinationLabel = t(destination.labelKey)
  const settingsPane = useRouteOpsSection()
  const sectionLabel = activeTab === 'operations' && settingsPane
    ? t(`operations.section.${settingsPane}.label`)
    : section ? t(section.labelKey) : null
  const environmentLabel = header.environment === 'production'
    ? t('topbar.env.production')
    : t('topbar.env.sandbox')
  const canWriteWorkflows = permissions.includes('workflows.write')
  const canReadRecovery = permissions.includes('recovery.read')
  const canReadDlq = permissions.includes('dlq.read')
  const canReadRuns = permissions.includes('runs.read')
  // An open run on Activity is a page of its own, named last in the breadcrumb.
  const runPage = activeTab === 'runs' && observedRun ? observedRun : null

  const rightPanelElement = (
    <ErrorBoundary
      resetKey={`workspace:${activeTab}`}
      logTag={`workspace:${activeTab}`}
      fallback={({ reset }) => <PanelErrorFallback onRetry={reset} />}
    >
      <Suspense fallback={<WorkspaceAreaLoading />}>
        <RightPanel
          {...props.rightPanel}
          tab={activeTab}
          permissions={permissions}
        />
      </Suspense>
    </ErrorBoundary>
  )

  const main: ReactNode = (() => {
    const visibility = getCanvasVisibility(activeTab, canvas.activated)
    if (activeTab === 'home') {
      return (
        <ErrorBoundary
          resetKey={activeTab}
          logTag="panel:home"
          fallback={({ reset }) => <PanelErrorFallback onRetry={reset} />}
        >
          <Suspense fallback={<WorkspaceAreaLoading />}>
            <RecoveryCenterPanel {...home} />
          </Suspense>
        </ErrorBoundary>
      )
    }

    return (
      <>
        {visibility.mounted && (
          <div
            className="workspace-canvas-wrapper"
            data-canvas-visible={visibility.visible ? 'true' : 'false'}
            data-testid="workspace-canvas-wrapper"
          >
            <Suspense fallback={<WorkspaceAreaLoading />}>
              <CanvasWorkspace
                key={canvas.workflowId}
                nodes={canvas.nodes}
                edges={canvas.edges}
                onNodesChange={canvas.onNodesChange}
                onEdgesChange={canvas.onEdgesChange}
                onConnect={canvas.onConnect}
                onNodeClick={canvas.onNodeClick}
                onEdgeClick={canvas.onEdgeClick}
                onAddNode={canvas.onAddNode}
                onOpenAiStudio={canvas.onOpenAiStudio}
                readOnly={canvas.readOnly}
                viewportWorkflowId={canvas.viewportWorkflowId}
                active={visibility.visible}
                validationIssues={props.rightPanel.authoring.validationIssues}
                readiness={props.rightPanel.authoring.readinessResult}
                aiReviewIssues={props.rightPanel.authoring.aiReviewIssues}
                tools={props.rightPanel.catalog.tools}
              />
            </Suspense>
          </div>
        )}
        {visibility.contextualSlot && (
          activeTab === 'reasoning' && observedRun ? (
            <Suspense fallback={<WorkspaceAreaLoading />}>
              <RunObservationWorkspace
                key={observedRun.id}
                run={observedRun}
                runNodes={runNodes}
                panel={rightPanelElement}
                onRecoverNode={(nodeId) => props.onRecoverRunNode(observedRun.id, nodeId)}
                permissions={permissions}
                execution={props.rightPanel.execution}
                tools={props.rightPanel.catalog.tools}
              />
            </Suspense>
          ) : (
            <div
              data-layout="contextual"
              data-page={runPage ? 'run' : destination.id === 'settings' ? 'settings' : undefined}
            >
              {rightPanelElement}
            </div>
          )
        )}
      </>
    )
  })()

  const workspaceMain = activeTab === 'home' ? main : (
    <WorkspaceArea
      resetKey={`${activeTab}:${canvas.workflowId}`}
      logTag={`workspace-main:${activeTab}`}
    >
      {main}
    </WorkspaceArea>
  )
  const workspacePanel = authoringMode ? (
    <WorkspaceArea
      resetKey={`panel:${activeTab}`}
      logTag={`workspace-panel:${activeTab}`}
    >
      {rightPanelElement}
    </WorkspaceArea>
  ) : null

  const workspace = (
    <Layout
      authoring={authoringMode}
      header={
        <>
          <div className="top-bar-left">
            <BrandMark size={32} />
            <nav className="top-bar-breadcrumb" aria-label={t('layout.workflowStatus')}>
              <span>{header.organizationLabel}</span>
              <ChevronRight size={12} aria-hidden="true" />
              {authoringMode ? (
                <input
                  className="top-bar-workflow-name"
                  value={header.workflowName}
                  onChange={(event) => props.onWorkflowNameChange(event.target.value)}
                  aria-label={t('sidebar.field.name')}
                  disabled={!canWriteWorkflows}
                  data-testid="top-bar-workflow-name"
                />
              ) : <b>{destinationLabel}</b>}
              {authoringMode && header.workflowVersion !== null && (
                <span data-testid="top-bar-workflow-version">v{header.workflowVersion}</span>
              )}
              {!authoringMode && activeTab !== 'home' && sectionLabel && sectionLabel !== destinationLabel && (
                <>
                  <ChevronRight size={12} aria-hidden="true" />
                  {runPage ? (
                    <button
                      type="button"
                      className="ui-text-button top-bar-breadcrumb__link"
                      data-testid="workspace-breadcrumb-section"
                      onClick={props.onCloseRun}
                    >
                      {sectionLabel}
                    </button>
                  ) : <b data-testid="workspace-breadcrumb-section">{sectionLabel}</b>}
                </>
              )}
              {runPage && (
                <>
                  <ChevronRight size={12} aria-hidden="true" />
                  <b aria-current="page" title={runPage.id} data-testid="workspace-breadcrumb-run">{runPage.id.slice(0, 8)}</b>
                </>
              )}
              {authoringMode && (
                <span className={`top-bar-env top-bar-env--${header.environment}`}>
                  {environmentLabel}
                </span>
              )}
            </nav>
          </div>
          {authoringMode && (
            <ErrorBoundary resetKey={activeTab} logTag="top-bar:sections" fallback={null}>
              <Suspense fallback={null}>
                <WorkspaceSectionNav activeTab={activeTab} permissions={permissions} onOpenTab={props.onOpenTab} />
              </Suspense>
            </ErrorBoundary>
          )}
          <div className="top-bar-right">
            <div className="top-bar-pill-group">
              {activeTab === 'inspector' && canWriteWorkflows && (
                <WorkflowReadinessBadge
                  onOpenProblems={() => document
                    .querySelector<HTMLButtonElement>('[data-shortcut="authoring-problems"]')
                    ?.click()}
                  onResult={props.onReadinessResult}
                />
              )}
              {authoringMode && permissions.includes('workflows.read') && (
                <WorkflowHealthBadge workflowId={header.workflowSaved ? header.workflowId : undefined} />
              )}
            </div>
            {canReadRecovery && (
              <button
                type="button"
                className={`top-bar-cta top-bar-cta--${header.recoveryPosture}`}
                onClick={() => (
                  header.recoveryPosture === 'clear'
                    ? props.onOpenTab('home')
                    : props.onOpenRecovery()
                )}
                aria-label={
                  header.recoveryPosture === 'blocked'
                    ? t('topbar.blockerAria', { count: header.recoveryBlockerCount })
                    : header.recoveryPosture === 'attention'
                      ? t('topbar.recoverAria', { count: header.openRecoveryCount })
                      : t('topbar.allClearAria')
                }
              >
                {header.recoveryPosture === 'clear' ? (
                  <>
                    <ShieldCheck size={13} aria-hidden="true" />
                    <span>{t('topbar.allClear')}</span>
                  </>
                ) : (
                  <>
                    <ShieldAlert size={13} aria-hidden="true" />
                    <span>
                      {header.recoveryPosture === 'blocked'
                        ? t('topbar.blocker', { count: header.recoveryBlockerCount })
                        : t('topbar.recover', { count: header.openRecoveryCount })}
                    </span>
                  </>
                )}
              </button>
            )}
            <button
              type="button"
              className="top-bar-cmdk"
              onClick={props.onOpenPalette}
              aria-label={t('topbar.cmdkAria')}
            >
              <Search size={13} aria-hidden="true" />
              <span>{t('topbar.cmdkLabel')}</span>
              <kbd>⌘K</kbd>
            </button>
            <UserMenu
              aiHealth={header.aiHealth}
              docsUrl={DOCS_URL}
              onOpenTab={props.onOpenTab}
              onOpenShortcuts={props.onOpenHelp}
            />
          </div>
        </>
      }
      sidebar={
        <BuilderSidebar
          activeTab={activeTab}
          aiHealth={header.aiHealth}
          streamStatus={header.streamStatus}
          workflowEnv={header.environment}
          workflowVersion={header.workflowVersion}
          workflowRunsCount={header.workflowRunsCount}
          permissions={permissions}
          onValidate={() => { void props.onValidate() }}
          onSave={() => { void props.onSave() }}
          onOpenTab={props.onOpenTab}
          onOpenHelp={props.onOpenHelp}
          onStart={() => { void props.onStart() }}
        />
      }
      main={workspaceMain}
      panel={workspacePanel}
      overlay={
        <Suspense fallback={null}>
          <BudgetBlockedBanner onOpenTab={props.onOpenTab} />
          {props.runInput && <RunInputDialog {...props.runInput} />}
          {props.palette.visible && <CommandPalette {...props.palette} />}
          {props.shortcutsOpen && (
            <ShortcutsModal
              open
              onClose={props.onCloseShortcuts}
              permissions={permissions}
            />
          )}
          {props.snippetMenuOpen && (
            <SnippetInsertMenu open onClose={props.onCloseSnippetMenu} />
          )}
        </Suspense>
      }
      statusBar={
        <>
          <div className="bottom-status-bar__group">
            <span className={`bottom-status-bar__item ${header.streamStatus === 'connected' ? 'bottom-status-bar__item--live' : ''}`}>
              <span className="bottom-status-bar__dot" />
              <span>{t(streamStatusLabelKey(header.streamStatus))}</span>
            </span>
            {canReadDlq && (
              <>
                <span className="bottom-status-bar__sep" aria-hidden="true">|</span>
                <span className="bottom-status-bar__item">
                  <Activity size={12} aria-hidden="true" />
                  <span>{t('statusBar.dlq', { dlq: header.openRecoveryCount })}</span>
                </span>
              </>
            )}
            {canReadRuns && (
              <>
                <span className="bottom-status-bar__sep" aria-hidden="true">|</span>
                <span className="bottom-status-bar__item">
                  <PlayCircle size={12} aria-hidden="true" />
                  <span>{t('statusBar.activeRuns', { count: header.activeRunCount })}</span>
                </span>
              </>
            )}
          </div>
          <div className="bottom-status-bar__group bottom-status-bar__group--right">
            {DOCS_URL && (
              <>
                <a
                  className="bottom-status-bar__item"
                  href={DOCS_URL}
                  target="_blank"
                  rel="noopener noreferrer"
                  data-testid="status-bar-docs"
                >
                  {t('statusBar.docs')}
                </a>
                <span className="bottom-status-bar__sep" aria-hidden="true">|</span>
              </>
            )}
            <span className="bottom-status-bar__item">
              {header.organizationLabel} · build <span>{readBuildId()}</span>
            </span>
            <span className="bottom-status-bar__sep" aria-hidden="true">|</span>
            <button
              type="button"
              className="bottom-status-bar__item bottom-status-bar__item--button"
              onClick={props.onOpenHelp}
              aria-label={t('statusBar.shortcuts')}
            >
              <kbd>?</kbd>
              <span>{t('statusBar.shortcuts')}</span>
            </button>
          </div>
        </>
      }
    />
  )

  return workspace
}

/** Keep a resting stream distinct from a real transport outage. */
export function streamStatusLabelKey(status: StreamStatus): string {
  switch (status) {
    case 'connected':
      return 'statusBar.operatorOnline'
    case 'connecting':
      return 'statusBar.operatorConnecting'
    case 'idle':
      return 'statusBar.operatorIdle'
    default:
      return 'statusBar.operatorOffline'
  }
}

// Memoized for the same reason as RightPanel: App re-renders on every store
// tick, and the workspace only needs the ticks that change its props.
export const AppWorkspace = memo(function AppWorkspace(props: AppWorkspaceProps) {
  return <WorkspaceContent {...props} />
})
