/**
 * Settings shell: one section bar above an active-only content column.
 *
 * Inactive sections do not render, so their self-fetching cards stay dormant.
 *
 * The active section is spelled in the route (`#/operations/<section>`) and
 * mirrored to localStorage under `janusly:operations:section` so the operator
 * lands where they left off. An unknown or closed section falls back to the
 * first one the viewer may open.
 *
 * Wired into `RightPanel.tsx` for the `'operations'` tab — this shell owns
 * the mounted settings experience.
 */

import { lazy, Suspense, useEffect, useState } from 'react'
import { api, contractApi, isForbiddenApiError } from '../api'
import { onRouteChange } from '../lib/route'
import { canOpenSettingsSection, firstOpenSettingsSection } from '../settings-sections'
import { canOpenTab } from '../tab-permissions'
import { useWorkflowStore } from '../store'
import type { ActiveTab, AiHealth } from '../types'
import {
  parseQueueHealthOverview,
  queueNeedsAttention,
  type QueueHealth,
  type QueueUnavailableReason,
} from './QueueLagChip'
import { AiRuntimeStatusCard } from './AiRuntimeStatusCard'
import { SettingsInfrastructureSection, type WorkerFleet } from './SettingsInfrastructureSection'
import { SettingsSectionBar, type SectionDots } from './SettingsSectionBar'
import { SettingsUsageSection } from './SettingsUsageSection'
import {
  parseRecoveryMetrics,
  type RecoveryMetric,
  type RecoveryMetrics,
} from '../lib/recovery-metrics-model'
import {
  isOpsSection as isSection,
  loadStoredOpsSection as loadStoredSection,
  persistOpsSection as persistSection,
  type OpsSection,
} from './operations-section-bus'
import { tRecoveryMetricRationale, useT } from '../i18n'
import type { Translate } from '../i18n/resources'
import './OperationsPage.css'
import { PLATFORM_TAG, useInvalidationNonce } from '../lib/query-cache'
import { Button } from './ui/Button'
import { isGetRecoveryMetricsResponse } from '../lib/api-guards/operations/GetRecoveryMetrics'
import { MalformedResponseError } from '../lib/malformed-response'

const OPERATIONS_TAGS = [PLATFORM_TAG, 'health', 'org-config', 'runs'] as const

const FailureClustersCard = lazy(() => import('./FailureClustersCard').then(module => ({ default: module.FailureClustersCard })))
const BudgetSettingsPanel = lazy(() => import('./BudgetSettingsPanel').then(module => ({ default: module.BudgetSettingsPanel })))
const AiGuidanceSettingsPanel = lazy(() => import('./AiGuidanceSettingsPanel').then(module => ({ default: module.AiGuidanceSettingsPanel })))
const AuthPolicySettingsPanel = lazy(() => import('./AuthPolicySettingsPanel').then(module => ({ default: module.AuthPolicySettingsPanel })))
const ScimDirectorySettingsPanel = lazy(() => import('./ScimDirectorySettingsPanel').then(module => ({ default: module.ScimDirectorySettingsPanel })))
const AuditLogPanel = lazy(() => import('./AuditLogPanel').then(module => ({ default: module.AuditLogPanel })))
const OAuthConsentPanel = lazy(() => import('./OAuthConsentPanel'))
const PermissionGrantsPanel = lazy(() => import('./PermissionGrantsPanel').then(module => ({ default: module.PermissionGrantsPanel })))
const MemoryGovernancePanel = lazy(() => import('./MemoryGovernancePanel').then(module => ({ default: module.MemoryGovernancePanel })))
const AlertPoliciesPanel = lazy(() => import('./AlertPoliciesPanel').then(module => ({ default: module.AlertPoliciesPanel })))
const UpstreamHealthPanel = lazy(() => import('./UpstreamHealthPanel').then(module => ({ default: module.UpstreamHealthPanel })))
const RecentAlertsCard = lazy(() => import('./RecentAlertsCard').then(module => ({ default: module.RecentAlertsCard })))
const McpConnectionsPanel = lazy(() => import('./McpConnectionsPanel').then(module => ({ default: module.McpConnectionsPanel })))
const SlackInteractionsPanel = lazy(() => import('./SlackInteractionsPanel').then(module => ({ default: module.SlackInteractionsPanel })))
const ExternalRuntimePanel = lazy(() => import('./ExternalRuntimePanel').then(module => ({ default: module.ExternalRuntimePanel })))
const AgentsAccessPanel = lazy(() => import('./AgentsAccessPanel').then(module => ({ default: module.AgentsAccessPanel })))

/** Public ``/health`` rate-limiter payload — matches
 *  the public rate-limiter health response from ``internal/ratelimit``
 *  byte-for-byte. Truncated server-side so internal store error text +
 *  bucket keys never reach the public route. */
type RateLimiterHealth = {
  healthy: boolean
  degradedBuckets: Array<{
    bucket: string
    errorCount: number
    firstObservedAt: string
    lastObservedAt: string
  }>
}

type HealthPayload = {
  ok: boolean
  rateLimiter?: RateLimiterHealth
}


type QueueSignalState = {
  workflow: QueueHealth | null
  maintenance: QueueHealth | null | undefined
  workflowUnavailableReason: QueueUnavailableReason
  maintenanceUnavailableReason: QueueUnavailableReason
}

function unhealthyReason(metrics: readonly RecoveryMetric[]): string {
  return metrics
    .filter((metric) => metric.severity === 'unhealthy')
    .map((metric) => [metric.display, tRecoveryMetricRationale(metric)].filter(Boolean).join(' — '))
    .join(' ')
}

function queueIssue(
  prefix: 'operations.queueLag' | 'operations.maintenanceQueueLag',
  health: QueueHealth | null | undefined,
  unavailableReason: QueueUnavailableReason | undefined,
  t: Translate,
): string | null {
  if (health === undefined || !queueNeedsAttention(health)) return null
  if (health === null) return t(`${prefix}.${unavailableReason === 'transport' ? 'unavailableTransport' : 'unavailableStore'}`)
  return t(`${prefix}.${health.active > 0 ? 'delayedActiveStatus' : 'delayedIdleStatus'}`)
}

function hasPermission(permissions: readonly string[] | undefined, permission: string): boolean {
  return permissions === undefined || permissions.includes(permission)
}

export function OperationsPage({
  permissions,
  aiHealth = null,
  onOpenTab = () => undefined,
}: {
  permissions?: readonly string[]
  aiHealth?: AiHealth | null
  onOpenTab?: (tab: ActiveTab) => void
}) {
  const { t } = useT()
  const platformVersion = useInvalidationNonce(OPERATIONS_TAGS)
  const budgetBlocked = useWorkflowStore((state) => state.budgetBlocked)
  // `undefined` until the first read settles, so loading never reads as empty.
  const [metrics, setMetrics] = useState<RecoveryMetrics | null | undefined>(undefined)
  const [error, setError] = useState<string | null>(null)
  // Rate-limiter health is independent of metrics and degrades silently on
  // /health failure — operators still see the rest of the page.
  const [rateLimiterHealth, setRateLimiterHealth] = useState<RateLimiterHealth | null>(null)
  const [queueSignal, setQueueSignal] = useState<QueueSignalState | undefined>(undefined)
  const [queueCheckedAt, setQueueCheckedAt] = useState<number | null>(null)
  const [workerFleet, setWorkerFleet] = useState<WorkerFleet | null>(null)
  const [section, setSection] = useState<OpsSection | null>(() => loadStoredSection())
  const effectiveSection = section && canOpenSettingsSection(section, permissions)
    ? section
    : firstOpenSettingsSection(permissions)

  useEffect(() => {
    if (section !== effectiveSection) setSection(effectiveSection)
  }, [effectiveSection, section])

  // Persist on every section change. Tiny write — no debounce needed.
  useEffect(() => {
    if (effectiveSection) persistSection(effectiveSection)
  }, [effectiveSection])

  // The URL owns the open pane: a typed link, Back and in-app requests all land
  // here. A hash naming no openable pane is rewritten to the one on screen.
  useEffect(() => onRouteChange((route) => {
    if (route?.tab !== 'operations') return
    if (isSection(route.opsSection) && canOpenSettingsSection(route.opsSection, permissions)) {
      setSection(route.opsSection)
      return
    }
    if (effectiveSection) persistSection(effectiveSection)
  }), [effectiveSection, permissions])

  useEffect(() => {
    let cancelled = false
    setError(null)
    if (!hasPermission(permissions, 'recovery.read')) {
      setMetrics(null)
      return () => { cancelled = true }
    }
    contractApi('GET /recovery/metrics', '/recovery/metrics', undefined, { guard: isGetRecoveryMetricsResponse })
      .then((payload) => {
        if (cancelled) return
        // A payload we cannot read is the same as no metrics: the page
        // already renders the unavailable state for `null`, and never again
        // dereferences `costThisWindow` on a shape the contract did not send.
        setMetrics(parseRecoveryMetrics(payload))
      })
      .catch((err) => {
        if (cancelled) return
        setMetrics(null)
        // An unreadable payload is the same as no metrics: the page's quiet unavailable state.
        if (err instanceof MalformedResponseError) return
        setError(err instanceof Error ? err.message : (t('operations.metricsUnavailable', { detail: '' })))
      })
    return () => { cancelled = true }
  }, [permissions, platformVersion, t])

  useEffect(() => {
    let cancelled = false
    let queueForbidden = false
    const loadHealth = () => {
      api('/health')
        .then((payload) => {
          if (cancelled) return
          const health = (payload as HealthPayload).rateLimiter
          setRateLimiterHealth(health ?? null)
        })
        .catch(() => {
          if (cancelled) return
          // Keep the last successful snapshot visible. The checked-at timestamp
          // freezing is the staleness signal when a later /health poll fails.
        })
      // Live queue numbers intentionally stay off unauthenticated `/health`.
      // Poll the admin projection on the same cadence and preserve the last
      // successful snapshot if a later request fails.
      if (queueForbidden || !hasPermission(permissions, 'org.config.write')) return
      api('/system/workers')
        .then((payload) => {
          if (cancelled) return
          const body = payload as { status?: 'healthy' | 'degraded' | 'unhealthy' } | null
          if (!body || !['healthy', 'degraded', 'unhealthy'].includes(body.status ?? '')) {
            setWorkerFleet(null)
            return
          }
          setWorkerFleet({ status: body.status! })
        })
        .catch(() => {
          // Same posture as the queue chips: keep the last good snapshot.
        })
      api('/system/queue')
        .then((payload) => {
          if (cancelled) return
          const health = parseQueueHealthOverview(payload)
          setQueueSignal({
            workflow: health.workflow,
            maintenance: health.maintenance,
            // The request resolved: a missing projection here is the queue
            // store's absence (or a shape we could not read), never transport.
            // Transport is what the catch branch below reports.
            workflowUnavailableReason: 'store',
            maintenanceUnavailableReason: 'store',
          })
          setQueueCheckedAt(Date.now())
        })
        .catch((error) => {
          if (cancelled) return
          if (isForbiddenApiError(error)) {
            queueForbidden = true
            setQueueSignal(undefined)
            setQueueCheckedAt(null)
            return
          }
          setQueueSignal(current => current ?? {
            workflow: null,
            maintenance: null,
            workflowUnavailableReason: 'transport',
            maintenanceUnavailableReason: 'transport',
          })
        })
    }
    loadHealth()
    // Infrastructure health is independent of workflow saves — poll both
    // projections on a fixed cadence instead of refiring on every
    // platformVersion bump. A save no longer refetches it, and a queue-store
    // degradation is still caught within the interval even while idle.
    const id = window.setInterval(loadHealth, 20_000)
    return () => { cancelled = true; window.clearInterval(id) }
  }, [permissions])

  // Empty workspaces have no operational signal, so server-side zero bands do
  // not raise attention dots until a run reaches a terminal state.
  const operational = metrics && metrics.terminalRuns > 0 ? metrics : null
  const reliabilityReason = operational
    ? unhealthyReason([
        operational.successRate,
        operational.verifiedRecovery ?? operational.mttr,
        operational.p95Latency,
        operational.replayRate,
      ])
    : ''
  const usageReason = operational ? unhealthyReason([operational.costThisWindow]) : ''
  const queueHealth = queueSignal?.workflow
  const maintenanceQueueHealth = queueSignal?.maintenance

  const infrastructureIssues = [
    rateLimiterHealth && !rateLimiterHealth.healthy
      ? t('operations.rateLimiter.degraded', { count: rateLimiterHealth.degradedBuckets.length })
      : null,
    queueIssue('operations.queueLag', queueHealth, queueSignal?.workflowUnavailableReason, t),
    queueIssue('operations.maintenanceQueueLag', maintenanceQueueHealth, queueSignal?.maintenanceUnavailableReason, t),
  ].filter((issue) => issue !== null).join(' ')

  // Dot-badge derivation is intentionally limited to page-level signals.
  // Reading child-card health here would force those cards to fetch while
  // inactive, which would break the lazy-mount traffic reduction.
  const dotReasons: SectionDots = {
    reliability: reliabilityReason,
    usage: usageReason,
    infrastructure: infrastructureIssues,
    ai: budgetBlocked
      ? t('budgetBanner.exceeded', {
          scope: t(budgetBlocked.exceededAt === 'workflow' ? 'budgetBanner.scope.workflow' : 'budgetBanner.scope.org'),
        })
      : '',
  }
  return (
    <div>
      <h2 className="we-sr-only">{t('operations.title')}</h2>
      <SettingsSectionBar active={effectiveSection} permissions={permissions} dots={dotReasons} />
      <div className="we-operations-page__content" data-section={effectiveSection ?? undefined}>
        {/* The bar names the section on screen; heading navigation still lands on it. */}
        {effectiveSection && <h3 className="we-sr-only">{t(`operations.section.${effectiveSection}.label`)}</h3>}
        {error && (
          <section className="we-card">
            <p className="helper-text">{t('operations.metricsUnavailable', { detail: error })}</p>
          </section>
        )}
        <Suspense fallback={<p className="helper-text" role="status">{t('common.working')}</p>}>
          {effectiveSection === 'reliability' && <ReliabilitySection permissions={permissions} />}
          {effectiveSection === 'organization' && <OrganizationSection permissions={permissions} />}
          {effectiveSection === 'integrations' && (
            <ConnectionsSection permissions={permissions} onOpenTab={onOpenTab} />
          )}
          {effectiveSection === 'access' && <AccessSection permissions={permissions} onOpenTab={onOpenTab} />}
          {effectiveSection === 'agents' && <AgentsSection permissions={permissions} />}
          {effectiveSection === 'ai' && <AiSection permissions={permissions} aiHealth={aiHealth} />}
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
              queueHealth={queueHealth}
              maintenanceQueueHealth={maintenanceQueueHealth}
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
function ReliabilitySection({ permissions }: { permissions?: readonly string[] }) {
  return (
    <>
      {hasPermission(permissions, 'alerts.read') && (
        <AlertPoliciesPanel canWrite={hasPermission(permissions, 'alerts.write')} />
      )}
      {hasPermission(permissions, 'alerts.read') && <RecentAlertsCard />}
      {hasPermission(permissions, 'upstream.read') && (
        <UpstreamHealthPanel canWrite={hasPermission(permissions, 'upstream.write')} />
      )}
      {hasPermission(permissions, 'dlq.read') && <FailureClustersCard canStartRuns={hasPermission(permissions, 'runs.start')} />}
    </>
  )
}

/** A settings page with its own route, opened from the section it belongs to. */
function PageEntry({ tab, permissions, onOpenTab }: {
  tab: 'credentials' | 'members' | 'marketplace'
  permissions?: readonly string[]
  onOpenTab: (tab: ActiveTab) => void
}) {
  const { t } = useT()
  if (permissions && !canOpenTab(tab, permissions)) return null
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

function AccessSection({ permissions, onOpenTab }: { permissions?: readonly string[]; onOpenTab: (tab: ActiveTab) => void }) {
  return (
    <>
      <PageEntry tab="members" permissions={permissions} onOpenTab={onOpenTab} />
      {hasPermission(permissions, 'org.config.write') && <AuthPolicySettingsPanel />}
      {hasPermission(permissions, 'members.read') && (
        <ScimDirectorySettingsPanel
          canConfigureDirectory={hasPermission(permissions, 'org.config.write')}
          canSetRoles={hasPermission(permissions, 'members.role_set')}
        />
      )}
      {hasPermission(permissions, 'members.read') && (
        <PermissionGrantsPanel canWrite={hasPermission(permissions, 'org.permissions.write')} />
      )}
    </>
  )
}

function AgentsSection({ permissions }: { permissions?: readonly string[] }) {
  return (
    <>
      {location.search.includes('oauth_request') && <OAuthConsentPanel />}
      <AgentsAccessPanel
        permissions={{
          readClients: hasPermission(permissions, 'agents.read'),
          writeClients: hasPermission(permissions, 'agents.write'),
          readMembers: hasPermission(permissions, 'members.read'),
          readKeys: hasPermission(permissions, 'org.config.write'),
          readConnections: hasPermission(permissions, 'mcp.connections.read'),
        }}
      />
    </>
  )
}

function OrganizationSection({ permissions }: { permissions?: readonly string[] }) {
  return (
    <>
      {hasPermission(permissions, 'recovery.read') && <MemoryGovernancePanel />}
      {hasPermission(permissions, 'org.config.write') && <AuditLogPanel />}
    </>
  )
}

function ConnectionsSection({
  permissions,
  onOpenTab,
}: {
  permissions?: readonly string[]
  onOpenTab: (tab: ActiveTab) => void
}) {
  return (
    <>
      <PageEntry tab="credentials" permissions={permissions} onOpenTab={onOpenTab} />
      {hasPermission(permissions, 'external-runtimes.read') && (
        <ExternalRuntimePanel canWrite={hasPermission(permissions, 'external-runtimes.write')} />
      )}
      {hasPermission(permissions, 'credentials.write') && <SlackInteractionsPanel />}
      {hasPermission(permissions, 'mcp.connections.read') && (
        <McpConnectionsPanel canWrite={hasPermission(permissions, 'mcp.connections.write')} />
      )}
      <PageEntry tab="marketplace" permissions={permissions} onOpenTab={onOpenTab} />
    </>
  )
}

function AiSection({
  permissions,
  aiHealth,
}: {
  permissions?: readonly string[]
  aiHealth: AiHealth | null
}) {
  return (
    <>
      <AiRuntimeStatusCard health={aiHealth} />
      {hasPermission(permissions, 'org.config.write') && <BudgetSettingsPanel />}
      {hasPermission(permissions, 'org.config.write') && <AiGuidanceSettingsPanel />}
    </>
  )
}
