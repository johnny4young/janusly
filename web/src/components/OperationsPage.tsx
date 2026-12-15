/**
 * The Settings tab: an active-only content column under the destination's
 * section bar.
 *
 * Inactive sections do not render, so their self-fetching cards stay dormant.
 * `SettingsDestination` owns the bar, the open section and the shared signals.
 */

import { lazy, Suspense } from 'react'
import { canRecoverFailures, canUseGate, hasPermission, type RoleRank, type SettingsAccess } from '../settings-sections'
import { canOpenTab } from '../tab-permissions'
import type { ActiveTab, AiHealth } from '../types'
import { AiRuntimeStatusCard } from './AiRuntimeStatusCard'
import { useSettingsSignals } from './SettingsDestination'
import { SettingsInfrastructureSection } from './SettingsInfrastructureSection'
import { SettingsUsageSection } from './SettingsUsageSection'
import { useT } from '../i18n'
import './OperationsPage.css'
import { Button } from './ui/Button'

const FailureClustersCard = lazy(() => import('./FailureClustersCard').then(module => ({ default: module.FailureClustersCard })))
const BudgetSettingsPanel = lazy(() => import('./BudgetSettingsPanel').then(module => ({ default: module.BudgetSettingsPanel })))
const AiGuidanceSettingsPanel = lazy(() => import('./AiGuidanceSettingsPanel').then(module => ({ default: module.AiGuidanceSettingsPanel })))
const AuthPolicySettingsPanel = lazy(() => import('./AuthPolicySettingsPanel').then(module => ({ default: module.AuthPolicySettingsPanel })))
const ScimDirectorySettingsPanel = lazy(() => import('./ScimDirectorySettingsPanel').then(module => ({ default: module.ScimDirectorySettingsPanel })))
const AuditLogPanel = lazy(() => import('./AuditLogPanel').then(module => ({ default: module.AuditLogPanel })))
const OAuthConsentPanel = lazy(() => import('./OAuthConsentPanel'))
const PermissionGrantsPanel = lazy(() => import('./PermissionGrantsPanel').then(module => ({ default: module.PermissionGrantsPanel })))
const MemoryGovernancePanel = lazy(() => import('./MemoryGovernancePanel').then(module => ({ default: module.MemoryGovernancePanel })))
const ContextCatalogPanel = lazy(() => import('./ContextCatalogPanel').then(module => ({ default: module.ContextCatalogPanel })))
const AlertPoliciesPanel = lazy(() => import('./AlertPoliciesPanel').then(module => ({ default: module.AlertPoliciesPanel })))
const UpstreamHealthPanel = lazy(() => import('./UpstreamHealthPanel').then(module => ({ default: module.UpstreamHealthPanel })))
const RecentAlertsCard = lazy(() => import('./RecentAlertsCard').then(module => ({ default: module.RecentAlertsCard })))
const McpConnectionsPanel = lazy(() => import('./McpConnectionsPanel').then(module => ({ default: module.McpConnectionsPanel })))
const SlackInteractionsPanel = lazy(() => import('./SlackInteractionsPanel').then(module => ({ default: module.SlackInteractionsPanel })))
const ExternalRuntimePanel = lazy(() => import('./ExternalRuntimePanel').then(module => ({ default: module.ExternalRuntimePanel })))
const AgentsAccessPanel = lazy(() => import('./AgentsAccessPanel').then(module => ({ default: module.AgentsAccessPanel })))


export function OperationsPage({
  permissions,
  roleBase = null,
  aiHealth = null,
  onOpenTab = () => undefined,
}: {
  permissions?: readonly string[]
  roleBase?: RoleRank | null
  aiHealth?: AiHealth | null
  onOpenTab?: (tab: ActiveTab) => void
}) {
  const { t } = useT()
  const {
    section: effectiveSection,
    metrics,
    metricsError: error,
    rateLimiterHealth,
    queueSignal,
    queueCheckedAt,
    workerFleet,
  } = useSettingsSignals()
  // Unknown permissions open no section, so nothing below renders until the session loads.
  const access: SettingsAccess = { roleBase, permissions: permissions ?? [] }
  return (
    <div>
      <h2 className="we-sr-only">{t('operations.title')}</h2>
      <div className="we-operations-page__content" data-section={effectiveSection ?? undefined}>
        {/* The bar names the section on screen; heading navigation still lands on it. */}
        {effectiveSection && <h3 className="we-sr-only">{t(`operations.section.${effectiveSection}.label`)}</h3>}
        {error && (
          <section className="we-card">
            <p className="helper-text">{t('operations.metricsUnavailable', { detail: error })}</p>
          </section>
        )}
        <Suspense fallback={<p className="helper-text" role="status">{t('common.working')}</p>}>
          {effectiveSection === 'reliability' && <ReliabilitySection access={access} />}
          {effectiveSection === 'organization' && <OrganizationSection access={access} />}
          {effectiveSection === 'integrations' && (
            <ConnectionsSection access={access} onOpenTab={onOpenTab} />
          )}
          {effectiveSection === 'access' && <AccessSection access={access} onOpenTab={onOpenTab} />}
          {effectiveSection === 'agents' && <AgentsSection access={access} />}
          {effectiveSection === 'ai' && <AiSection access={access} aiHealth={aiHealth} />}
          {effectiveSection === 'usage' && (
            <SettingsUsageSection
              cost={metrics && metrics.costThisWindow}
              windowDays={metrics?.windowDays ?? 30}
              onOpenCostSteps={hasPermission(permissions, 'recovery.read') && hasPermission(permissions, 'runs.read')
                ? () => onOpenTab('reports')
                : undefined}
            />
          )}
          {effectiveSection === 'infrastructure' && (
            <SettingsInfrastructureSection
              rateLimiterHealth={rateLimiterHealth}
              queueHealth={queueSignal?.workflow}
              maintenanceQueueHealth={queueSignal?.maintenance}
              queueCheckedAt={queueCheckedAt}
              queueUnavailableReason={queueSignal?.workflowUnavailableReason}
              maintenanceQueueUnavailableReason={queueSignal?.maintenanceUnavailableReason}
              workerFleet={workerFleet}
            />
          )}
        </Suspense>
      </div>
    </div>
  )
}
function ReliabilitySection({ access }: { access: SettingsAccess }) {
  const { permissions } = access
  return (
    <>
      {hasPermission(permissions, 'alerts.read') && (
        <AlertPoliciesPanel canWrite={canUseGate(access, 'admin', 'alerts.write')} />
      )}
      {hasPermission(permissions, 'alerts.read') && <RecentAlertsCard />}
      {hasPermission(permissions, 'upstream.read') && (
        <UpstreamHealthPanel canWrite={canUseGate(access, 'admin', 'upstream.write')} />
      )}
      {hasPermission(permissions, 'dlq.read') && (
        <FailureClustersCard
          canRecover={canRecoverFailures(access)}
          canStartRuns={canUseGate(access, 'editor', 'runs.start')}
        />
      )}
    </>
  )
}

/** A settings page with its own route, opened from the section it belongs to. */
function PageEntry({ tab, permissions, onOpenTab }: {
  tab: 'credentials' | 'members' | 'marketplace'
  permissions: readonly string[]
  onOpenTab: (tab: ActiveTab) => void
}) {
  const { t } = useT()
  if (!canOpenTab(tab, permissions)) return null
  return (
    <section className="we-card" data-testid={`settings-entry-${tab}`}>
      <div className="we-card__header">
        <p className="helper-text">{t(`workspace.section.${tab}.helper`)}</p>
        <Button size="sm" onClick={() => onOpenTab(tab)}>
          {t('palette.group.open')} {t(`workspace.section.${tab}.label`)}
        </Button>
      </div>
    </section>
  )
}

function AccessSection({ access, onOpenTab }: { access: SettingsAccess; onOpenTab: (tab: ActiveTab) => void }) {
  const { permissions } = access
  return (
    <>
      <PageEntry tab="members" permissions={permissions} onOpenTab={onOpenTab} />
      {canUseGate(access, 'admin', 'org.config.write') && <AuthPolicySettingsPanel />}
      {hasPermission(permissions, 'members.read') && (
        <ScimDirectorySettingsPanel
          canConfigureDirectory={canUseGate(access, 'admin', 'org.config.write')}
          canSetRoles={canUseGate(access, 'admin', 'members.role_set')}
        />
      )}
      {hasPermission(permissions, 'members.read') && (
        <PermissionGrantsPanel canWrite={canUseGate(access, 'admin', 'org.permissions.write')} />
      )}
    </>
  )
}

function AgentsSection({ access }: { access: SettingsAccess }) {
  const { permissions } = access
  return (
    <>
      {location.search.includes('oauth_request') && <OAuthConsentPanel />}
      <AgentsAccessPanel
        permissions={{
          readClients: hasPermission(permissions, 'agents.read'),
          writeClients: canUseGate(access, 'editor', 'agents.write'),
          readMembers: hasPermission(permissions, 'members.read'),
          readKeys: canUseGate(access, 'admin', 'org.config.write'),
          readConnections: hasPermission(permissions, 'mcp.connections.read'),
        }}
      />
    </>
  )
}

function OrganizationSection({ access }: { access: SettingsAccess }) {
  const { permissions } = access
  return (
    <>
      {hasPermission(permissions, 'recovery.read') && <MemoryGovernancePanel />}
      {hasPermission(permissions, 'workflows.read') && <ContextCatalogPanel />}
      {canUseGate(access, 'admin', 'org.config.write') && <AuditLogPanel />}
    </>
  )
}

function ConnectionsSection({
  access,
  onOpenTab,
}: {
  access: SettingsAccess
  onOpenTab: (tab: ActiveTab) => void
}) {
  const { permissions } = access
  return (
    <>
      <PageEntry tab="credentials" permissions={permissions} onOpenTab={onOpenTab} />
      {hasPermission(permissions, 'external-runtimes.read') && (
        <ExternalRuntimePanel canWrite={canUseGate(access, 'admin', 'external-runtimes.write')} />
      )}
      {canUseGate(access, 'admin', 'credentials.write') && <SlackInteractionsPanel />}
      {hasPermission(permissions, 'mcp.connections.read') && (
        <McpConnectionsPanel canWrite={canUseGate(access, 'admin', 'mcp.connections.write')} />
      )}
      <PageEntry tab="marketplace" permissions={permissions} onOpenTab={onOpenTab} />
    </>
  )
}

function AiSection({
  access,
  aiHealth,
}: {
  access: SettingsAccess
  aiHealth: AiHealth | null
}) {
  return (
    <>
      <AiRuntimeStatusCard health={aiHealth} />
      {canUseGate(access, 'admin', 'org.config.write') && <BudgetSettingsPanel />}
      {canUseGate(access, 'admin', 'org.config.write') && <AiGuidanceSettingsPanel />}
    </>
  )
}
