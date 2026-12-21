import { lazy, memo, Suspense, type ReactNode } from 'react'
import type {
  Connection,
  EdgeMouseHandler,
  NodeMouseHandler,
  OnEdgesChange,
  OnNodesChange,
} from '@xyflow/react'
import { ChevronRight, Inbox, Search } from 'lucide-react'
import { Layout } from './Layout'
import { BrandMark } from './components/BrandMark'
import { BudgetBlockedBanner } from './components/BudgetBlockedBanner'
import { BuilderTopBar } from './components/BuilderTopBar'
import { ErrorBoundary } from './components/ErrorBoundary'
import { useRouteOpsSection } from './components/operations-section-bus'
import { PanelErrorFallback } from './components/PanelErrorFallback'
import { ShellSidebar } from './components/ShellSidebar'
import { UserMenu, type OperatorStatus } from './components/UserMenu'
import { WorkspaceArea, WorkspaceAreaLoading } from './components/WorkspaceArea'
import { SIDEBAR_RAIL_QUERY, useMediaQuery } from './hooks/useMediaQuery'
import { needsYouCount as countOf, useNeedsYou } from './hooks/useNeedsYou'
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
import { canOpenTab } from './tab-permissions'
import { useT } from './i18n'
import type { StreamStatus } from './lib/stream-status'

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
const RunInputDialog = lazy(() => import('./components/RunInputDialog').then((module) => ({
  default: module.RunInputDialog,
})))
const CommandPalette = lazy(() => import('./components/CommandPalette').then((module) => ({
  default: module.CommandPalette,
})))
const SnippetInsertMenu = lazy(() => import('./components/SnippetInsertMenu').then((module) => ({
  default: module.SnippetInsertMenu,
})))
const HomeWorkingNow = lazy(() => import('./components/recovery-center/HomeWorkingNow').then((module) => ({
  default: module.HomeWorkingNow,
})))
const ShortcutsModal = lazy(() => import('./components/ShortcutsModal').then((module) => ({
  default: module.ShortcutsModal,
})))

type WorkspaceEnvironment = 'sandbox' | 'production'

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
  aiHealth: AiHealth | null
  streamStatus: StreamStatus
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
  // The count leads to Home, so only a viewer who can open Home reads it; the Builder shows no count.
  const needsYou = useNeedsYou(!authoringMode && canOpenTab('home', permissions))
  const needsYouCount = countOf(needsYou)
  // The rail has no room for Working now, so it is not mounted (nor read) there.
  const sidebarRail = useMediaQuery(SIDEBAR_RAIL_QUERY)
  const operator: OperatorStatus = {
    stream: header.streamStatus,
    dlq: permissions.includes('dlq.read') ? header.openRecoveryCount : null,
    activeRuns: permissions.includes('runs.read') ? header.activeRunCount : null,
  }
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
            <RecoveryCenterPanel {...home} needsYou={needsYou} />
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
      header={authoringMode ? (
        <BuilderTopBar
          activeTab={activeTab}
          permissions={permissions}
          workflowName={header.workflowName}
          workflowId={header.workflowId}
          workflowSaved={header.workflowSaved}
          workflowVersion={header.workflowVersion}
          environment={header.environment}
          aiHealth={header.aiHealth}
          docsUrl={DOCS_URL}
          operator={operator}
          onWorkflowNameChange={props.onWorkflowNameChange}
          onValidate={props.onValidate}
          onSave={props.onSave}
          onStart={props.onStart}
          onOpenTab={props.onOpenTab}
          onOpenHelp={props.onOpenHelp}
          onReadinessResult={props.onReadinessResult}
        />
      ) : (
        <>
          <div className="top-bar-left">
            <BrandMark size={30} />
            <nav className="top-bar-breadcrumb" aria-label={t('layout.workflowStatus')}>
              {activeTab === 'home' && (
                <>
                  <span>{header.organizationLabel}</span>
                  <ChevronRight size={12} aria-hidden="true" />
                </>
              )}
              {activeTab === 'home' || !sectionLabel || sectionLabel === destinationLabel
                ? <b aria-current={runPage ? undefined : 'page'}>{destinationLabel}</b>
                : <span>{destinationLabel}</span>}
              {activeTab !== 'home' && sectionLabel && sectionLabel !== destinationLabel && (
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
                  ) : <b aria-current="page" data-testid="workspace-breadcrumb-section">{sectionLabel}</b>}
                </>
              )}
              {runPage && (
                <>
                  <ChevronRight size={12} aria-hidden="true" />
                  <b aria-current="page" title={runPage.id} data-testid="workspace-breadcrumb-run">{runPage.id.slice(0, 8)}</b>
                </>
              )}
            </nav>
          </div>
          <div className="top-bar-right">
            {/* Home leads with the same count, so the chip only shows elsewhere. */}
            {activeTab !== 'home' && needsYouCount !== null && needsYouCount > 0 && (
              <button
                type="button"
                className="top-bar-needs-you"
                onClick={() => props.onOpenTab('home')}
                aria-label={t('topbar.needsYouAria', { count: needsYouCount })}
                data-testid="top-bar-needs-you"
              >
                {/* Narrow bars show the icon and count instead of the words. */}
                <Inbox size={13} aria-hidden="true" className="top-bar-needs-you__icon" />
                <span className="top-bar-needs-you__count" aria-hidden="true">{needsYouCount}</span>
                <span className="top-bar-needs-you__label">{t('topbar.needsYou', { count: needsYouCount })}</span>
              </button>
            )}
            <button
              type="button"
              className="top-bar-cmdk"
              onClick={props.onOpenPalette}
              aria-label={t('topbar.cmdkAria')}
              title={t('topbar.cmdkLabel')}
            >
              <Search size={13} aria-hidden="true" />
              <span>{t('topbar.cmdkLabel')}</span>
              <kbd data-shortcut="⌘K" aria-hidden="true" />
            </button>
            <UserMenu
              aiHealth={header.aiHealth}
              docsUrl={DOCS_URL}
              operator={operator}
              onOpenTab={props.onOpenTab}
              onOpenShortcuts={props.onOpenHelp}
            />
          </div>
        </>
      )}
      sidebar={authoringMode ? null : (
        <ShellSidebar
          activeTab={activeTab}
          permissions={permissions}
          needsYouCount={needsYouCount}
          onOpenTab={props.onOpenTab}
          footer={activeTab === 'home' && !sidebarRail ? (
            <Suspense fallback={null}>
              <HomeWorkingNow
                canReadAgents={permissions.includes('agents.read')}
                activeRunCount={permissions.includes('runs.read') ? header.activeRunCount : null}
                onOpenAgents={() => props.onOpenTab('multiAgent')}
                onOpenRuns={() => props.onOpenTab('runs')}
              />
            </Suspense>
          ) : null}
        />
      )}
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
    />
  )

  return workspace
}

// Memoized for the same reason as RightPanel: App re-renders on every store
// tick, and the workspace only needs the ticks that change its props.
export const AppWorkspace = memo(function AppWorkspace(props: AppWorkspaceProps) {
  return <WorkspaceContent {...props} />
})
