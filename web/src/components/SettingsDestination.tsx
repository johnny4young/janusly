/**
 * The Settings destination: one section bar and one set of attention signals
 * for the Settings tab and the pages with their own route.
 *
 * The open section is spelled in the route (`#/operations/<section>`) and
 * mirrored to localStorage so the operator lands where they left off. An
 * unknown or closed section falls back to the first one the viewer may open.
 */

import { createContext, useContext, useEffect, useMemo, useState, type ReactNode } from 'react'
import { api, contractApi, isForbiddenApiError } from '../api'
import { tRecoveryMetricRationale, useT } from '../i18n'
import type { Translate } from '../i18n/resources'
import { isGetRecoveryMetricsResponse } from '../lib/api-guards/operations/GetRecoveryMetrics'
import { MalformedResponseError } from '../lib/malformed-response'
import { PLATFORM_TAG, useInvalidationNonce } from '../lib/query-cache'
import {
  parseRecoveryMetrics,
  type RecoveryMetric,
  type RecoveryMetrics,
} from '../lib/recovery-metrics-model'
import { onRouteChange } from '../lib/route'
import {
  canOpenSettingsSection,
  canUseGate,
  firstOpenSettingsSection,
  type RoleRank,
  type SettingsAccess,
} from '../settings-sections'
import { useWorkflowStore } from '../store'
import type { ActiveTab } from '../types'
import { workspaceSectionForTab } from '../workspace-locations'
import {
  isOpsSection,
  loadStoredOpsSection,
  persistOpsSection,
  type OpsSection,
} from './operations-section-bus'
import {
  parseQueueHealthOverview,
  queueNeedsAttention,
  type QueueHealth,
  type QueueUnavailableReason,
} from './QueueLagChip'
import type { WorkerFleet } from './SettingsInfrastructureSection'
import { SettingsSectionBar, type SectionDots } from './SettingsSectionBar'

const SETTINGS_TAGS = [PLATFORM_TAG, 'health', 'org-config', 'runs'] as const

/** Public `/health` rate-limiter payload; truncated server-side so store
 *  error text and bucket keys never reach the public route. */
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

type QueueSignal = {
  workflow: QueueHealth | null
  maintenance: QueueHealth | null | undefined
  workflowUnavailableReason: QueueUnavailableReason
  maintenanceUnavailableReason: QueueUnavailableReason
}

type SettingsSignals = {
  /** The open section on the Settings tab; null on a page with its own route. */
  section: OpsSection | null
  /** `undefined` until the first read settles, so loading never reads as empty. */
  metrics: RecoveryMetrics | null | undefined
  metricsError: string | null
  rateLimiterHealth: RateLimiterHealth | null
  queueSignal: QueueSignal | undefined
  queueCheckedAt: number | null
  workerFleet: WorkerFleet | null
}

const SettingsSignalsContext = createContext<SettingsSignals | null>(null)

/** The signals the destination already loaded, for the sections that show them. */
export function useSettingsSignals(): SettingsSignals {
  const signals = useContext(SettingsSignalsContext)
  if (!signals) throw new Error('useSettingsSignals needs <SettingsDestination>')
  return signals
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

/** The open section while the Settings tab is on screen; dormant on its other pages. */
function useOpenSection(open: boolean, access: SettingsAccess | undefined): OpsSection | null {
  const [section, setSection] = useState<OpsSection | null>(() => (open ? loadStoredOpsSection() : null))
  // Arriving from another Settings page: read the route and stored section afresh.
  const [wasOpen, setWasOpen] = useState(open)
  if (open !== wasOpen) {
    setWasOpen(open)
    if (open) setSection(loadStoredOpsSection())
  }
  const effectiveSection = section && canOpenSettingsSection(section, access)
    ? section
    : firstOpenSettingsSection(access)

  useEffect(() => {
    if (open && section !== effectiveSection) setSection(effectiveSection)
  }, [effectiveSection, open, section])

  // Persist on every section change. Tiny write — no debounce needed.
  useEffect(() => {
    if (open && effectiveSection) persistOpsSection(effectiveSection)
  }, [effectiveSection, open])

  // The URL owns the open pane: a typed link, Back and in-app requests all land
  // here. A hash naming no openable pane is rewritten to the one on screen.
  useEffect(() => {
    if (!open) return undefined
    return onRouteChange((route) => {
      if (route?.tab !== 'operations') return
      if (isOpsSection(route.opsSection) && canOpenSettingsSection(route.opsSection, access)) {
        setSection(route.opsSection)
        return
      }
      if (effectiveSection) persistOpsSection(effectiveSection)
    })
  }, [access, effectiveSection, open])

  return open ? effectiveSection : null
}

export function SettingsDestination({
  tab,
  permissions,
  roleBase = null,
  children,
}: {
  tab: ActiveTab
  permissions?: readonly string[]
  roleBase?: RoleRank | null
  children: ReactNode
}) {
  const { t } = useT()
  const platformVersion = useInvalidationNonce(SETTINGS_TAGS)
  const budgetBlocked = useWorkflowStore((state) => state.budgetBlocked)
  const [metrics, setMetrics] = useState<RecoveryMetrics | null | undefined>(undefined)
  const [metricsError, setMetricsError] = useState<string | null>(null)
  // Rate-limiter health is independent of metrics and degrades silently on
  // /health failure — operators still see the rest of the page.
  const [rateLimiterHealth, setRateLimiterHealth] = useState<RateLimiterHealth | null>(null)
  const [queueSignal, setQueueSignal] = useState<QueueSignal | undefined>(undefined)
  const [queueCheckedAt, setQueueCheckedAt] = useState<number | null>(null)
  const [workerFleet, setWorkerFleet] = useState<WorkerFleet | null>(null)
  const access = useMemo(() => permissions && { roleBase, permissions }, [permissions, roleBase])
  const section = useOpenSection(tab === 'operations', access)
  const canReadAdminHealth = canUseGate(access, 'admin', 'org.config.write')
  const canReadMetrics = canUseGate(access, 'viewer', 'dlq.read')

  useEffect(() => {
    let cancelled = false
    setMetricsError(null)
    if (!canReadMetrics) {
      setMetrics(null)
      return () => { cancelled = true }
    }
    contractApi('GET /recovery/metrics', '/recovery/metrics', undefined, { guard: isGetRecoveryMetricsResponse })
      .then((payload) => {
        if (cancelled) return
        // A payload we cannot read is the same as no metrics: the unavailable state.
        setMetrics(parseRecoveryMetrics(payload))
      })
      .catch((err) => {
        if (cancelled) return
        setMetrics(null)
        // An unreadable payload is the same as no metrics: the page's quiet unavailable state.
        if (err instanceof MalformedResponseError) return
        setMetricsError(err instanceof Error ? err.message : (t('operations.metricsUnavailable', { detail: '' })))
      })
    return () => { cancelled = true }
  }, [canReadMetrics, platformVersion, t])

  useEffect(() => {
    let cancelled = false
    let queueForbidden = false
    if (!canReadAdminHealth) {
      // Losing admin access (an organization switch) drops the last admin snapshot.
      setWorkerFleet(null)
      setQueueSignal(undefined)
      setQueueCheckedAt(null)
    }
    const loadHealth = () => {
      api('/health')
        .then((payload) => {
          if (cancelled) return
          const health = (payload as HealthPayload).rateLimiter
          setRateLimiterHealth(health ?? null)
        })
        .catch(() => {
          // Keep the last successful snapshot visible. The checked-at timestamp
          // freezing is the staleness signal when a later /health poll fails.
        })
      // Live queue numbers intentionally stay off unauthenticated `/health`.
      // Poll the admin projection on the same cadence and preserve the last
      // successful snapshot if a later request fails.
      if (queueForbidden || !canReadAdminHealth) return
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
    // Infrastructure health is independent of workflow saves: a fixed cadence
    // catches a queue-store degradation while idle without polling hidden tabs.
    const onVisibilityChange = () => {
      if (document.visibilityState === 'visible') loadHealth()
    }
    const id = window.setInterval(() => {
      if (document.visibilityState !== 'hidden') loadHealth()
    }, 20_000)
    document.addEventListener('visibilitychange', onVisibilityChange)
    return () => {
      cancelled = true
      window.clearInterval(id)
      document.removeEventListener('visibilitychange', onVisibilityChange)
    }
  }, [canReadAdminHealth])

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
  const infrastructureIssues = [
    rateLimiterHealth && !rateLimiterHealth.healthy
      ? t('operations.rateLimiter.degraded', { count: rateLimiterHealth.degradedBuckets.length })
      : null,
    queueIssue('operations.queueLag', queueSignal?.workflow, queueSignal?.workflowUnavailableReason, t),
    queueIssue('operations.maintenanceQueueLag', queueSignal?.maintenance, queueSignal?.maintenanceUnavailableReason, t),
  ].filter((issue) => issue !== null).join(' ')

  // Dots read destination-level signals only: reading a card's health here
  // would make it fetch while its section is closed.
  const dots: SectionDots = {
    reliability: reliabilityReason,
    usage: usageReason,
    infrastructure: infrastructureIssues,
    ai: budgetBlocked
      ? t('budgetBanner.exceeded', {
          scope: t(budgetBlocked.exceededAt === 'workflow' ? 'budgetBanner.scope.workflow' : 'budgetBanner.scope.org'),
        })
      : '',
  }

  const signals = useMemo<SettingsSignals>(
    () => ({ section, metrics, metricsError, rateLimiterHealth, queueSignal, queueCheckedAt, workerFleet }),
    [section, metrics, metricsError, rateLimiterHealth, queueSignal, queueCheckedAt, workerFleet],
  )
  const active = tab === 'operations' ? section : workspaceSectionForTab(tab)?.settingsSection ?? null

  return (
    <SettingsSignalsContext.Provider value={signals}>
      <SettingsSectionBar active={active} access={access} dots={dots} />
      {children}
    </SettingsSignalsContext.Provider>
  )
}
