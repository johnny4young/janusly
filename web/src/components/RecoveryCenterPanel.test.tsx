import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { api } from '../api'
import { RecoveryCenterPanel } from './RecoveryCenterPanel'
import {
  consumeRecoveryAllClear,
  requestRecoveryAllClear,
} from './recovery-all-clear-bus'
import {
  buildGreeting,
  decodeOperatorBrief,
  humanizeAge,
  homeEvidenceStatus,
  readHealthScore,
  type RecoveryMetrics,
  presentOperatorBrief,
  readErrorSignature,
} from './recovery-center/recovery-center-model'
import { PLATFORM_TAG, invalidateTags } from '../lib/query-cache'

vi.mock('../api', async () => {
  const { contractApiOver } = await import('../test/contract-api-mock')
  const { recoveryHome } = await import('../test/recovery-home-fixture')
  const api = vi.fn()
  // Typed calls reach the same path-keyed mock; partial Home sections are completed to the manifest.
  return { api, contractApi: contractApiOver(api, { 'GET /recovery/home': recoveryHome }) }
})

const bumpPlatformVersion = vi.fn()
const addToast = vi.fn()
const dismissRecoveryIntroThisSession = vi.fn()
let activeOrgId: string | null = 'default'
let activeUserId: string | null = 'dev-user'

vi.mock('../store', () => ({
  useWorkflowStore: (
    selector: (state: {
      bumpPlatformVersion: () => void
      addToast: typeof addToast
      user: unknown
      orgId: string | null
      userId: string | null
      recoveryIntroDismissedThisSession: boolean
      dismissRecoveryIntroThisSession: typeof dismissRecoveryIntroThisSession
      nodes: unknown[]
    }) => unknown,
  ) => selector({
    bumpPlatformVersion,
    addToast,
    user: { email: 'jane@example.com' },
    orgId: activeOrgId,
    userId: activeUserId,
    recoveryIntroDismissedThisSession: false,
    dismissRecoveryIntroThisSession,
    nodes: [],
  }),
}))

const baseProps = {
  runs: [],
  runNodes: [],
  canReadRuns: true,
  deadLetters: [],
  onOpenTab: vi.fn(),
  onOpenRecoveryCase: vi.fn(),
  onOpenRun: vi.fn(),
  onOpenRecoveryQueue: vi.fn(),
  draftReview: { canReadMembers: false, onOpenWorkflow: vi.fn(), onOpenWorkflowVersion: vi.fn(async () => false) },
}

const baseMetrics = {
  successRate: { value: 87, display: '87%', severity: 'healthy', rationale: 'Workflow success rate' },
  verifiedRecovery: {
    value: 7 * 60_000,
    display: '7m',
    severity: 'warn',
    rationale: 'Verified recovery median',
    rationaleCode: 'verified_recovery.summary',
    rationaleMeta: { count: 3, p50: '7m', p90: '12m' },
    definitionVersion: '1',
    metric: 'time_to_verified_recovery',
    unit: 'milliseconds',
    sampleSize: 3,
    p50Ms: 7 * 60_000,
    p90Ms: 12 * 60_000,
  },
  mttr: { value: 12, display: '12m', severity: 'warn', rationale: 'Legacy mean time to recovery' },
  p95Latency: { value: 240, display: '240ms', severity: 'healthy', rationale: 'p95 latency' },
  approvalsPending: { value: 0, display: '0', severity: 'healthy', rationale: 'No human action waiting' },
  replayRate: { value: 78, display: '78%', severity: 'healthy', rationale: 'Replay success rate' },
  slaAttainment: { value: 92, display: '92.0%', severity: 'healthy', rationale: 'SLA attainment', rationaleCode: 'sla_attainment.summary', rationaleMeta: { metSla: 46, resolvedInWindow: 50 } },
  timeToFirstAction: { value: 480, display: '8m', severity: 'healthy', rationale: 'First action', rationaleCode: 'time_to_first_action.summary', rationaleMeta: { avg: '8m', p95: '15m', sampleSize: 4 } },
  recurrenceRate: { value: 90, display: '90.0%', severity: 'healthy', rationale: 'Fix durability', rationaleCode: 'recurrence.summary', rationaleMeta: { held: 9, resolved: 10, recurred: 1 } },
  windowDays: 30,
  terminalRuns: 87,
} satisfies RecoveryMetrics

const emptyMetrics = { ...baseMetrics, terminalRuns: 0,
  successRate: { ...baseMetrics.successRate, value: null, display: '—' } }

describe('Home evidence state', () => {
  it.each([
    [null, true, false, 'loading'],
    [null, false, true, 'unavailable'],
    [emptyMetrics, false, false, 'empty'],
    [baseMetrics, false, false, 'available'],
    [baseMetrics, true, false, 'stale'],
    [baseMetrics, false, true, 'stale'],
    [emptyMetrics, false, true, 'stale'],
    [{ ...baseMetrics, successRate: emptyMetrics.successRate }, false, false, 'unavailable'],
  ] as const)('classifies metrics=%j loading=%s unavailable=%s as %s', (metrics, loading, unavailable, status) => {
    expect(homeEvidenceStatus({ metrics, loading, unavailable })).toBe(status)
  })
  it('expires a retained metrics snapshot after five minutes without refreshing its age on impact polls', () => {
    expect(homeEvidenceStatus({ metrics: baseMetrics, loading: false, unavailable: false, ageMs: 299_999 })).toBe('available')
    expect(homeEvidenceStatus({ metrics: baseMetrics, loading: false, unavailable: false, ageMs: 300_000 })).toBe('stale')
  })
  it('does not score an empty sample even when the wire score is non-null', () => {
    expect(readHealthScore({ ...baseMetrics, terminalRuns: 0 })).toBeNull()
  })
})

const baseClusters = { clusters: [], totalSamples: 0, windowDays: 30 }
const baseValidation = {
  generatedAt: '2026-07-21T12:00:00.000Z',
  windowDays: 30,
  sampleLimit: 100,
  sampleCapped: false,
  totals: {
    drills: 1,
    completed: 1,
    recovered: 1,
    acceptedLoss: 0,
    awaitingAction: 0,
    replayInProgress: 0,
    measurementIncomplete: 0,
    missingEvidence: 0,
    completionRatePercent: 100,
    recoveryRatePercent: 100,
  },
  resolution: { operator: 0, automated: 1, unknown: 0, operatorInterventionRatePercent: 0 },
  timing: {
    medianElapsedMs: 60_000,
    p90ElapsedMs: 60_000,
    averageElapsedMs: 60_000,
    p95ElapsedMs: 60_000,
    sampleSize: 1,
  },
  byFailureMode: [],
}

const briefKeys = {
  run_approval: 'runApproval',
  semantic_case: 'semanticCase',
  failure_cluster: 'failureCluster',
  routine_triage: 'routineTriage',
} as const

function briefAction(args: {
  id: string
  kind: keyof typeof briefKeys
  priority?: number
  severity?: string
  params?: Record<string, unknown>
  target: { kind: string; id: string; destination: string; runId?: string; workflowId?: string }
}) {
  const prefix = `operations.brief.${briefKeys[args.kind]}`
  return {
    id: args.id,
    kind: args.kind,
    priority: args.priority ?? 1,
    severity: args.severity ?? 'high',
    titleKey: `${prefix}.title`, bodyKey: `${prefix}.body`, ctaKey: `${prefix}.cta`,
    params: args.params ?? {}, evidence: [], target: args.target,
    allowedActions: ['inspect'], createdAt: '2026-08-31T12:00:00Z',
  }
}

function operatorBrief(...actions: ReturnType<typeof briefAction>[]) {
  return {
    version: '1', generatedAt: '2026-08-31T12:00:00Z', actions, warnings: [],
  }
}

type ApiMockHandler = (
  path: string,
  options?: unknown,
) => Promise<unknown>

function mockRecoveryApi(handler: ApiMockHandler) {
  const settleValue = async (
    loader: () => Promise<unknown>,
  ): Promise<{ status: 'ok'; value: unknown } | { status: 'unavailable' }> => {
    try {
      return { status: 'ok', value: await loader() }
    } catch {
      return { status: 'unavailable' }
    }
  }
  const settle = (path: string, options?: unknown) =>
    settleValue(() => handler(path, options))
  const queue = async (options?: unknown) => {
    const counts = await handler('/dlq/counts', options) as { open?: unknown }
    const open = counts?.open
    if (typeof open !== 'number' || !Number.isInteger(open) || open < 0) {
      throw new Error('invalid queue counts')
    }
    const page = open > 0
      ? await handler('/dlq/queue?status=open&sort=oldest&limit=1', options) as { items?: unknown }
      : { items: [] }
    return {
      counts,
      oldestOpen: Array.isArray(page?.items) ? page.items[0] ?? null : null,
    }
  }

  vi.mocked(api).mockImplementation(async (path: string, options?: unknown) => {
    if (path !== '/recovery/home' && path !== '/recovery/home?scope=impact') {
      return handler(path, options)
    }
    const impact = {
      ledger: await settle('/recovery/ledger', options),
      wins: await settle('/recovery/my-wins?days=30', options),
      queue: await settleValue(() => queue(options)),
    }
    const sections = path.endsWith('scope=impact')
      ? impact
      : {
          metrics: await settle('/recovery/metrics', options),
          clusters: await settle('/dlq/clusters', options),
          heatmap: await settle('/recovery/heatmap?days=90', options),
          validation: await settle('/recovery/validation?windowDays=30', options),
          cases: await settle('/recovery/cases?limit=50', options),
          ...impact,
        }
    return {
      scope: path.endsWith('scope=impact') ? 'impact' : 'full',
      generatedAt: '2026-07-28T00:00:00.000Z',
      sections,
    }
  })
}

beforeEach(() => {
  consumeRecoveryAllClear()
  vi.mocked(api).mockReset()
  bumpPlatformVersion.mockReset()
  addToast.mockReset()
  dismissRecoveryIntroThisSession.mockReset()
  activeOrgId = 'default'
  activeUserId = 'dev-user'
  localStorage.removeItem('janusly:recovery:hideIntro')
  baseProps.onOpenTab = vi.fn()
  baseProps.onOpenRun = vi.fn()
  baseProps.onOpenRecoveryQueue = vi.fn()
})

// ─────────────────────────────────────────────────────────────────────────
// Operator Brief — the browser validates and localizes without re-ranking.
// ─────────────────────────────────────────────────────────────────────────

describe('Operator Brief projection', () => {
  const action = (overrides: Record<string, unknown> = {}) => ({
    id: 'case:1', kind: 'semantic_case', priority: 1, severity: 'critical',
    titleKey: 'operations.brief.semanticCase.title',
    bodyKey: 'operations.brief.semanticCase.body',
    ctaKey: 'operations.brief.semanticCase.cta',
    params: {}, evidence: [],
    target: { kind: 'recovery_case', id: 'case-1', destination: 'recoveryCase' },
    allowedActions: ['recovery.cases.inspect'],
    createdAt: '2026-08-31T12:00:00Z',
    ...overrides,
  })

  it('preserves exact server order and localizes machine keys', () => {
    const brief = decodeOperatorBrief({
      version: '1', generatedAt: '2026-08-31T12:00:00Z', warnings: [],
      actions: [
        action({ id: 'server-second', priority: 2, severity: 'medium' }),
        action({ id: 'server-first', priority: 1, severity: 'high' }),
      ],
    })
    const presented = presentOperatorBrief(brief)
    expect(presented.map((item) => item.id)).toEqual(['server-second', 'server-first'])
    expect(presented[0]).toMatchObject({
      title: 'Diagnose a business outcome incident',
      severity: 'cobalt',
      target: { id: 'case-1', destination: 'recoveryCase' },
    })
  })

  it('rejects oversized, unknown-key, and unsafe-destination envelopes', () => {
    const envelope = (actions: unknown[]) => ({
      version: '1', generatedAt: '2026-08-31T12:00:00Z', warnings: [], actions,
    })
    expect(decodeOperatorBrief(envelope([action(), action(), action(), action()]))).toBeNull()
    expect(decodeOperatorBrief(envelope([action({ titleKey: 'attacker.copy' })]))).toBeNull()
    expect(decodeOperatorBrief(envelope([action({
      target: { kind: 'secret', id: 'secret', destination: 'externalUrl' },
    })]))).toBeNull()
  })
})

// ─────────────────────────────────────────────────────────────────────────
// buildGreeting — time-of-day + posture
// ─────────────────────────────────────────────────────────────────────────

describe('buildGreeting', () => {
  const semanticClear = {
    semanticOutcomePosture: 'clear' as const,
    semanticCaseCount: 0,
  }

  it('says "Good morning" before noon', () => {
    const g = buildGreeting({ hour: 9, displayName: 'Jane', openFailures: 0, healthScore: 95, evidenceStatus: 'available', ...semanticClear })
    expect(g.salutation).toBe('Good morning, Jane.')
  })
  it('says "Good afternoon" 12-17', () => {
    const g = buildGreeting({ hour: 14, displayName: 'Jane', openFailures: 0, healthScore: 95, evidenceStatus: 'available', ...semanticClear })
    expect(g.salutation).toBe('Good afternoon, Jane.')
  })
  it('says "Good evening" after 18', () => {
    const g = buildGreeting({ hour: 20, displayName: 'Jane', openFailures: 0, healthScore: 95, evidenceStatus: 'available', ...semanticClear })
    expect(g.salutation).toBe('Good evening, Jane.')
  })
  it('drops the name filler when displayName is null', () => {
    // Operator with no resolvable name reads cleaner as "Good morning."
    // than "Good morning, there." — the former feels intentional, the
    // latter feels like a stale placeholder.
    const g = buildGreeting({ hour: 9, displayName: null, openFailures: 0, healthScore: null, evidenceStatus: 'empty', ...semanticClear })
    expect(g.salutation).toBe('Good morning.')
  })
  it('subline reflects open failures', () => {
    const g = buildGreeting({ hour: 9, displayName: 'J', openFailures: 3, healthScore: 80, evidenceStatus: 'available', ...semanticClear })
    expect(g.subline).toContain('3 run')
  })
  it('subline celebrates when health ≥ 80 and no signals', () => {
    const g = buildGreeting({ hour: 9, displayName: 'J', openFailures: 0, healthScore: 96, evidenceStatus: 'available', ...semanticClear })
    expect(g.subline).toContain('All clear')
  })
  it('does not describe a zero success score as stable after failures are closed', () => {
    const g = buildGreeting({ hour: 9, displayName: 'J', openFailures: 0, healthScore: 0, evidenceStatus: 'available', ...semanticClear })
    expect(g.subline).toContain('Review recent outcomes')
    expect(g.subline).not.toMatch(/Stable|All clear/)
  })
  it('prioritizes known semantic incidents over clean health signals', () => {
    const g = buildGreeting({
      hour: 9,
      displayName: 'J',
      openFailures: 0,
      healthScore: 96,
      evidenceStatus: 'available',
      semanticOutcomePosture: 'attention',
      semanticCaseCount: 2,
    })
    expect(g.subline).toContain('2 business outcome incidents need review')
  })
  it('does not claim a clean posture while semantic outcomes are unavailable', () => {
    const g = buildGreeting({
      hour: 9,
      displayName: 'J',
      openFailures: 0,
      healthScore: 96,
      evidenceStatus: 'available',
      semanticOutcomePosture: 'unavailable',
      semanticCaseCount: 0,
    })
    expect(g.subline).toContain('could not be confirmed')
    expect(g.subline).not.toContain('All clear')
  })
  it('does not manufacture a healthy history for an empty window', () => {
    const g = buildGreeting({ hour: 9, displayName: 'J', openFailures: 0, healthScore: null, evidenceStatus: 'empty', ...semanticClear })
    expect(g.subline).toContain('No completed runs')
    expect(g.subline).not.toMatch(/clean|All clear/)
  })
})

// ─────────────────────────────────────────────────────────────────────────
// Tiny helpers
// ─────────────────────────────────────────────────────────────────────────

describe('helpers', () => {
  it('humanizeAge formats recent time correctly', () => {
    const now = Date.parse('2026-05-13T12:00:00Z')
    expect(humanizeAge('2026-05-13T11:58:00Z', now)).toBe('2m ago')
    expect(humanizeAge('2026-05-13T10:00:00Z', now)).toBe('2h ago')
    expect(humanizeAge('2026-05-10T12:00:00Z', now)).toBe('3d ago')
    expect(humanizeAge(undefined, now)).toBe('')
  })
  it('readErrorSignature picks signature > message > error > Failed', () => {
    expect(readErrorSignature({ signature: 'sig' })).toBe('sig')
    expect(readErrorSignature({ message: 'msg' })).toBe('msg')
    expect(readErrorSignature({ error: 'err' })).toBe('err')
    expect(readErrorSignature(null)).toBe('Failed')
    expect(readErrorSignature({ something: 'else' })).toBe('Failed')
  })
})

// ─────────────────────────────────────────────────────────────────────────
// RecoveryCenterPanel render — empty + populated + CTA routing
// ─────────────────────────────────────────────────────────────────────────

describe('<RecoveryCenterPanel /> — empty state', () => {
  it('loads the coordinated Home snapshot through one recovery request', async () => {
    let releaseHeatmap: ((value: unknown) => void) | undefined
    const pendingHeatmap = new Promise((resolve) => { releaseHeatmap = resolve })
    mockRecoveryApi(async (path: string) => {
      if (path === '/dlq/counts') return { open: 0 }
      if (path.startsWith('/dlq/queue?')) return { items: [] }
      if (path === '/recovery/cases?limit=50') return { cases: [] }
      if (path === '/operations/brief') return operatorBrief()
      if (path === '/recovery/metrics') return baseMetrics
      if (path === '/dlq/clusters') return baseClusters
      if (path === '/recovery/heatmap?days=90') return pendingHeatmap
      if (path === '/recovery/validation?windowDays=30') return baseValidation
      throw new Error(`unexpected fetch: ${path}`)
    })

    render(<RecoveryCenterPanel {...baseProps} />)

    expect(vi.mocked(api)).toHaveBeenCalledWith('/recovery/home', { signal: expect.any(AbortSignal) })
    expect(vi.mocked(api)).not.toHaveBeenCalledWith('/recovery/metrics')
    expect(screen.queryByTestId('home-contributor-success')).toBeNull()
    await act(async () => {
      releaseHeatmap?.({ days: [] })
      await pendingHeatmap
    })
    expect(await screen.findByTestId('home-contributor-success')).toHaveTextContent('87%')
    expect(vi.mocked(api)).not.toHaveBeenCalledWith('/recovery/calibration-status')
  })

  it('keeps Home usable and flags the gap when one section is unavailable', async () => {
    mockRecoveryApi(async (path: string) => {
      if (path.startsWith('/dlq/queue?')) return { items: [] }
      if (path === '/operations/brief') return operatorBrief()
      if (path === '/recovery/metrics') throw new Error('metrics section unavailable')
      if (path === '/dlq/clusters') return baseClusters
      if (path === '/recovery/heatmap?days=90') return { days: [] }
      if (path === '/recovery/validation?windowDays=30') return baseValidation
      if (path === '/recovery/cases?limit=50') return { cases: [] }
      if (path === '/recovery/ledger') return { totalRecovered: 0, downtimeEndedMs: 0, sinceIso: null }
      if (path === '/recovery/my-wins?days=30') return { recovered: 0, windowDays: 30 }
      if (path === '/dlq/counts') return { open: 0 }
      throw new Error(`unexpected fetch: ${path}`)
    })

    render(<RecoveryCenterPanel {...baseProps} />)

    expect(await screen.findByText(/Metrics unavailable/i)).toBeInTheDocument()
    expect(screen.getByTestId('home-decision-inbox')).toBeInTheDocument()
    expect(screen.getByTestId('home-operator-open')).toBeInTheDocument()
    expect(screen.queryByTestId('home-contributor-success')).toBeNull()
  })

  it('waits for terminal-run history before exposing the walkthrough dismissal', async () => {
    let releaseMetrics: ((value: unknown) => void) | undefined
    const pendingMetrics = new Promise((resolve) => { releaseMetrics = resolve })
    mockRecoveryApi(async (path: string) => {
      if (path === '/dlq/counts') return { open: 0 }
      if (path.startsWith('/dlq/queue?')) return { items: [] }
      if (path === '/recovery/cases?limit=50') return { cases: [] }
      if (path === '/operations/brief') return operatorBrief()
      if (path === '/recovery/metrics') return pendingMetrics
      if (path === '/dlq/clusters') return baseClusters
      if (path === '/recovery/heatmap?days=90') return { days: [] }
      if (path === '/billing/budget' || path.startsWith('/billing/budget?')) {
        return { allowed: true, monthlyUsdSpent: 0, monthlyUsdLimit: null, policy: 'warn' }
      }
      throw new Error(`unexpected fetch: ${path}`)
    })

    render(<RecoveryCenterPanel {...baseProps} />)
    expect(screen.queryByTestId('recovery-lab-entry')).not.toBeInTheDocument()

    releaseMetrics?.({ ...baseMetrics, terminalRuns: 0 })
    expect(await screen.findByTestId('recovery-lab-entry')).toBeInTheDocument()
  })

  it('does not render a previous organization snapshot during an org switch', async () => {
    let releaseFirstMetrics: ((value: unknown) => void) | undefined
    const firstMetrics = new Promise((resolve) => { releaseFirstMetrics = resolve })
    let metricsCalls = 0
    mockRecoveryApi(async (path: string) => {
      if (path === '/dlq/counts') return { open: 0 }
      if (path.startsWith('/dlq/queue?')) return { items: [] }
      if (path === '/recovery/cases?limit=50') return { cases: [] }
      if (path === '/operations/brief') return operatorBrief()
      if (path === '/recovery/metrics') {
        metricsCalls += 1
        if (metricsCalls === 1) return firstMetrics
        return { ...baseMetrics, successRate: { ...baseMetrics.successRate, display: '22%' } }
      }
      if (path === '/dlq/clusters') return baseClusters
      if (path === '/recovery/heatmap?days=90') return { days: [] }
      if (path === '/billing/budget' || path.startsWith('/billing/budget?')) {
        return { allowed: true, monthlyUsdSpent: 0, monthlyUsdLimit: null, policy: 'warn' }
      }
      throw new Error(`unexpected fetch: ${path}`)
    })

    const { rerender } = render(<RecoveryCenterPanel {...baseProps} />)
    await waitFor(() => expect(metricsCalls).toBe(1))
    activeOrgId = 'org-b'
    rerender(<RecoveryCenterPanel {...baseProps} />)
    await waitFor(() => {
      expect(metricsCalls).toBe(2)
      expect(screen.getByTestId('home-contributor-success')).toHaveTextContent('22%')
    })

    releaseFirstMetrics?.({ ...baseMetrics, successRate: { ...baseMetrics.successRate, display: '99%' } })
    await Promise.resolve()
    expect(screen.getByTestId('home-contributor-success')).not.toHaveTextContent('99%')
  })

  it('does not render a previous organization metrics error during an org switch', async () => {
    let releaseSecondMetrics: ((value: unknown) => void) | undefined
    const secondMetrics = new Promise((resolve) => { releaseSecondMetrics = resolve })
    let metricsCalls = 0
    mockRecoveryApi(async (path: string) => {
      if (path === '/dlq/counts') return { open: 0 }
      if (path.startsWith('/dlq/queue?')) return { items: [] }
      if (path === '/recovery/cases?limit=50') return { cases: [] }
      if (path === '/operations/brief') return operatorBrief()
      if (path === '/recovery/metrics') {
        metricsCalls += 1
        if (metricsCalls === 1) throw new Error('Org A metrics failed')
        return secondMetrics
      }
      if (path === '/dlq/clusters') return baseClusters
      if (path === '/recovery/heatmap?days=90') return { days: [] }
      if (path === '/billing/budget' || path.startsWith('/billing/budget?')) {
        return { allowed: true, monthlyUsdSpent: 0, monthlyUsdLimit: null, policy: 'warn' }
      }
      throw new Error(`unexpected fetch: ${path}`)
    })

    const { rerender } = render(<RecoveryCenterPanel {...baseProps} />)
    expect(await screen.findByText(/Metrics unavailable/i)).toBeInTheDocument()

    activeOrgId = 'org-b'
    rerender(<RecoveryCenterPanel {...baseProps} />)
    expect(screen.queryByText(/Metrics unavailable/i)).not.toBeInTheDocument()

    releaseSecondMetrics?.(baseMetrics)
    await waitFor(() => expect(metricsCalls).toBe(2))
  })

  it('keeps a fresh-workspace dismissal session-only', async () => {
    mockRecoveryApi(async (path: string) => {
      if (path === '/dlq/counts') return { open: 0 }
      if (path.startsWith('/dlq/queue?')) return { items: [] }
      if (path === '/recovery/cases?limit=50') return { cases: [] }
      if (path === '/operations/brief') return operatorBrief()
      if (path === '/recovery/metrics') return { ...baseMetrics, terminalRuns: 0 }
      if (path === '/dlq/clusters') return baseClusters
      if (path === '/recovery/heatmap?days=90') return { days: [] }
      if (path === '/billing/budget' || path.startsWith('/billing/budget?')) {
        return { allowed: true, monthlyUsdSpent: 0, monthlyUsdLimit: null, policy: 'warn' }
      }
      throw new Error(`unexpected fetch: ${path}`)
    })

    render(<RecoveryCenterPanel {...baseProps} />)
    fireEvent.click(await screen.findByTestId('recovery-lab-entry-dismiss'))

    expect(dismissRecoveryIntroThisSession).toHaveBeenCalledOnce()
    expect(localStorage.getItem('janusly:recovery:hideIntro')).toBeNull()
  })

  it('does not treat a filtered empty run list as a fresh workspace', async () => {
    mockRecoveryApi(async path => {
      if (path === '/dlq/counts') return { open: 0 }
      if (path.startsWith('/dlq/queue?')) return { items: [] }
      if (path === '/recovery/cases?limit=50') return { cases: [] }
      if (path === '/operations/brief') return operatorBrief()
      if (path === '/recovery/metrics') return baseMetrics
      if (path === '/dlq/clusters') return baseClusters
      throw new Error(`unexpected fetch: ${path}`)
    })
    render(<RecoveryCenterPanel {...baseProps} />)
    await waitFor(() => expect(screen.getByTestId('home-health-summary')).toHaveTextContent('On track'))
    expect(screen.queryByTestId('recovery-lab-entry')).not.toBeInTheDocument()
    expect(screen.getByTestId('home-decision-inbox')).toBeInTheDocument()
    expect(screen.getByTestId('recovery-center-greeting').closest('header')).not.toHaveTextContent('No completed runs')
  })

  it('renders the welcome hero when no runs / no DLQ / no waiting nodes', async () => {
    mockRecoveryApi(async (path: string) => {
      if (path === '/dlq/counts') return { open: 0 }
      if (path.startsWith('/dlq/queue?')) return { items: [] }
      if (path === '/recovery/cases?limit=50') return { cases: [] }
      if (path === '/operations/brief') return operatorBrief()
      if (path === '/recovery/metrics') return emptyMetrics
      if (path === '/dlq/clusters') return baseClusters
      if (path === '/billing/budget' || path.startsWith('/billing/budget?')) {
        return { allowed: true, monthlyUsdSpent: 0, monthlyUsdLimit: null, policy: 'warn', warningPercent: 80, warningThresholdCrossed: false, exceededAt: null, resolvedScope: null }
      }
      throw new Error(`unexpected fetch: ${path}`)
    })

    render(<RecoveryCenterPanel {...baseProps} />)

    await waitFor(() => {
      expect(screen.getByTestId('recovery-lab-entry')).toBeInTheDocument()
    })
    expect(screen.getByText('Create your first recovery evidence.')).toBeInTheDocument()
    expect(screen.getByText(/no incidents or sample activity/i)).toBeInTheDocument()
    expect(screen.queryByText(/0x9af2|stripe\.charge|412ms|92 AI/)).toBeNull()
    expect(screen.getByTestId('recovery-center-empty-cta-studio')).toBeInTheDocument()
    expect(screen.getByTestId('recovery-center-empty-cta-recipes')).toBeInTheDocument()
  })

  it('shows the inbox instead of the first-run intro when decisions wait without any run', async () => {
    mockRecoveryApi(async (path: string) => {
      if (path === '/dlq/counts') return { open: 0 }
      if (path.startsWith('/dlq/queue?')) return { items: [] }
      if (path === '/recovery/cases?limit=50') return { cases: [] }
      if (path === '/operations/brief') return operatorBrief()
      if (path === '/recovery/metrics') return emptyMetrics
      if (path === '/dlq/clusters') return baseClusters
      if (path === '/billing/budget' || path.startsWith('/billing/budget?')) {
        return { allowed: true, monthlyUsdSpent: 0, monthlyUsdLimit: null, policy: 'warn', warningPercent: 80, warningThresholdCrossed: false, exceededAt: null, resolvedScope: null }
      }
      throw new Error(`unexpected fetch: ${path}`)
    })
    const draft = {
      kind: 'publish_request', id: 'pr-1', workflowId: 'wf-1', reasons: ['writes'], requestedBy: 'agent:a1', title: 'Churn digest',
      workflowName: 'Churn digest', requester: { kind: 'agent', id: 'agent:a1', name: 'ops-claude' },
      since: new Date().toISOString(), expiresAt: new Date(Date.now() + 3_600_000).toISOString(), onTimeout: 'expire',
    }
    render(<RecoveryCenterPanel {...baseProps} needsYou={{ status: 'ready', inbox: { items: [draft], decidedToday: { since: '', byYou: 0, byOthers: 0 } } as never }} />)
    expect(await screen.findByTestId('home-inbox-row-publish_request:pr-1')).toBeInTheDocument()
    await waitFor(() => expect(screen.getByTestId('home-health-summary')).toHaveTextContent('Needs attention'))
    expect(screen.queryByTestId('recovery-lab-entry')).toBeNull()
  })

  it('opens AI Studio when the empty-state Studio CTA is clicked', async () => {
    mockRecoveryApi(async (path: string) => {
      if (path === '/dlq/counts') return { open: 0 }
      if (path.startsWith('/dlq/queue?')) return { items: [] }
      if (path === '/recovery/cases?limit=50') return { cases: [] }
      if (path === '/operations/brief') return operatorBrief()
      if (path === '/recovery/metrics') return emptyMetrics
      if (path === '/dlq/clusters') return baseClusters
      if (path === '/billing/budget' || path.startsWith('/billing/budget?')) {
        return { allowed: true, monthlyUsdSpent: 0, monthlyUsdLimit: null, policy: 'warn', warningPercent: 80, warningThresholdCrossed: false, exceededAt: null, resolvedScope: null }
      }
      throw new Error(`unexpected fetch: ${path}`)
    })

    render(<RecoveryCenterPanel {...baseProps} />)
    await waitFor(() => expect(screen.getByTestId('recovery-lab-entry')).toBeInTheDocument())

    fireEvent.click(screen.getByTestId('recovery-center-empty-cta-studio'))
    expect(baseProps.onOpenTab).toHaveBeenCalledWith('ai-studio')
  })

  it('opens Recipes when the empty-state Recipes CTA is clicked', async () => {
    mockRecoveryApi(async (path: string) => {
      if (path === '/dlq/counts') return { open: 0 }
      if (path.startsWith('/dlq/queue?')) return { items: [] }
      if (path === '/recovery/cases?limit=50') return { cases: [] }
      if (path === '/operations/brief') return operatorBrief()
      if (path === '/recovery/metrics') return emptyMetrics
      if (path === '/dlq/clusters') return baseClusters
      if (path === '/billing/budget' || path.startsWith('/billing/budget?')) {
        return { allowed: true, monthlyUsdSpent: 0, monthlyUsdLimit: null, policy: 'warn', warningPercent: 80, warningThresholdCrossed: false, exceededAt: null, resolvedScope: null }
      }
      throw new Error(`unexpected fetch: ${path}`)
    })

    render(<RecoveryCenterPanel {...baseProps} />)
    await waitFor(() => expect(screen.getByTestId('recovery-lab-entry')).toBeInTheDocument())

    fireEvent.click(screen.getByTestId('recovery-center-empty-cta-recipes'))
    expect(baseProps.onOpenTab).toHaveBeenCalledWith('templates')
  })
})

describe('<RecoveryCenterPanel /> — recovery impact', () => {
  function mockImpactReads(options: { ledgerFails?: boolean; winsFails?: boolean } = {}) {
    mockRecoveryApi(async (path: string) => {
      if (path === '/recovery/cases?limit=50') return { cases: [] }
      if (path === '/operations/brief') return operatorBrief()
      if (path === '/recovery/metrics') return baseMetrics
      if (path === '/dlq/clusters') return baseClusters
      if (path === '/recovery/heatmap?days=90') return { days: [] }
      if (path === '/recovery/ledger') {
        if (options.ledgerFails) throw new Error('ledger unavailable')
        return { totalRecovered: 12, downtimeEndedMs: 11_700_000, sinceIso: '2026-01-01T00:00:00.000Z' }
      }
      if (path === '/recovery/my-wins?days=30') {
        if (options.winsFails) throw new Error('wins unavailable')
        return { recovered: 3, windowDays: 30 }
      }
      if (path === '/dlq/counts') return { open: 0 }
      if (path.startsWith('/dlq/queue?')) return { items: [] }
      if (path === '/recovery/calibration-status') {
        return { enabled: false, windowDays: 30, minimumSampleSize: 20, calibrations: [] }
      }
      if (path === '/onboarding') return { status: 'completed' }
      if (path === '/billing/budget' || path.startsWith('/billing/budget?')) {
        return { allowed: true, monthlyUsdSpent: 0, monthlyUsdLimit: null, policy: 'warn' }
      }
      throw new Error(`unexpected fetch: ${path}`)
    })
  }

  it('renders the authenticated operator wins', async () => {
    mockImpactReads()
    render(<RecoveryCenterPanel {...baseProps} />)

    expect(await screen.findByTestId('recovery-center-personal-wins')).toHaveTextContent(
      'You recovered 3 failures in the last 30 days',
    )
  })

  it('keeps personal wins visible when the lifetime ledger fails independently', async () => {
    mockImpactReads({ ledgerFails: true })
    render(<RecoveryCenterPanel {...baseProps} />)

    expect(await screen.findByTestId('recovery-center-personal-wins')).toBeInTheDocument()
  })

  function editHomeEnvelope(edit: (payload: { sections: Record<string, unknown> }) => unknown) {
    const read = vi.mocked(api).getMockImplementation()!
    vi.mocked(api).mockImplementation(async (path, options) => {
      const payload = await read(path, options)
      return path === '/recovery/home' ? edit(payload as { sections: Record<string, unknown> }) : payload
    })
  }

  it('degrades only the section whose value fails its generated guard', async () => {
    mockImpactReads()
    editHomeEnvelope(payload => ({
      ...payload,
      sections: { ...payload.sections, ledger: { status: 'ok', value: { totalRecovered: 'twelve' } } },
    }))
    render(<RecoveryCenterPanel {...baseProps} />)

    expect(await screen.findByTestId('recovery-center-personal-wins')).toHaveTextContent(
      'You recovered 3 failures in the last 30 days',
    )
    expect(screen.getByTestId('home-contributor-success')).toBeInTheDocument()
    expect(screen.queryByText(/Metrics unavailable/i)).not.toBeInTheDocument()
  })

  it('ignores a section key the manifest does not name', async () => {
    mockImpactReads()
    editHomeEnvelope(payload => ({
      ...payload,
      sections: { ...payload.sections, forecast: { status: 'ok', value: { anything: true } } },
    }))
    render(<RecoveryCenterPanel {...baseProps} />)

    expect(await screen.findByTestId('recovery-center-personal-wins')).toBeInTheDocument()
    expect(screen.queryByText(/Metrics unavailable/i)).not.toBeInTheDocument()
  })

  it('reports a malformed Home envelope with the Home copy', async () => {
    mockImpactReads()
    editHomeEnvelope(payload => ({ ...payload, sections: [] }))
    render(<RecoveryCenterPanel {...baseProps} />)

    expect(await screen.findByText(/Metrics unavailable — the recovery Home response was invalid/i)).toBeInTheDocument()
  })

  it('never accepts a late personal-wins snapshot from the previous user', async () => {
    let releaseFirstWins: ((value: unknown) => void) | undefined
    const firstWins = new Promise((resolve) => { releaseFirstWins = resolve })
    let winsCalls = 0
    mockRecoveryApi(async (path: string) => {
      if (path === '/recovery/cases?limit=50') return { cases: [] }
      if (path === '/operations/brief') return operatorBrief()
      if (path === '/recovery/metrics') return baseMetrics
      if (path === '/dlq/clusters') return baseClusters
      if (path === '/recovery/heatmap?days=90') return { days: [] }
      if (path === '/recovery/ledger') return { totalRecovered: 0, downtimeEndedMs: 0, sinceIso: null }
      if (path === '/recovery/my-wins?days=30') {
        winsCalls += 1
        return winsCalls === 1 ? firstWins : { recovered: 4, windowDays: 30 }
      }
      if (path === '/dlq/counts') return { open: 0 }
      if (path.startsWith('/dlq/queue?')) return { items: [] }
      if (path === '/recovery/calibration-status') return { enabled: false, calibrations: [] }
      if (path === '/onboarding') return { status: 'completed' }
      if (path === '/billing/budget' || path.startsWith('/billing/budget?')) return { allowed: true }
      throw new Error(`unexpected fetch: ${path}`)
    })

    const { rerender } = render(<RecoveryCenterPanel {...baseProps} />)
    await waitFor(() => expect(winsCalls).toBe(1))
    activeUserId = 'user-b'
    rerender(<RecoveryCenterPanel {...baseProps} />)

    await waitFor(() => {
      expect(winsCalls).toBe(2)
      expect(screen.getByTestId('recovery-center-personal-wins')).toHaveTextContent(
        'You recovered 4 failures in the last 30 days',
      )
    })
    releaseFirstWins?.({ recovered: 99, windowDays: 30 })
    await Promise.resolve()
    expect(screen.getByTestId('recovery-center-personal-wins')).not.toHaveTextContent('99')
  })
})

describe('<RecoveryCenterPanel /> — populated state', () => {
  const populatedRuns = [{ id: 'run-1', status: 'failed' }, { id: 'run-2', status: 'succeeded' }]
  const populatedDlq = [
    { id: 'dlq-1', runId: 'run-1', nodeId: 'http-call', attempt: 2, status: 'open' as const, workflowJson: { name: 'Invoice flow' }, nodeJson: {}, errorJson: { signature: 'HTTP 401 on http node' }, createdAt: new Date(Date.now() - 5 * 60 * 1000).toISOString() },
    { id: 'dlq-2', runId: 'run-3', nodeId: 'ai-node', attempt: 1, status: 'open' as const, workflowJson: { name: 'Daily summary' }, nodeJson: {}, errorJson: { signature: 'AI provider quota' }, createdAt: new Date(Date.now() - 30 * 60 * 1000).toISOString() },
  ]
  const populatedNodes = [{ nodeId: 'human-approve', status: 'waiting', stateJson: { waiting: { kind: 'approval', title: 'Approve invoice' } } }]
  const populatedClusters = {
    clusters: [
      { signature: 'Missing secret: GITHUB_TOKEN', category: 'secret_missing' as const, frequency: 3, suggestedOwner: 'ops' as const, lastSeen: new Date().toISOString(), recurredAfterRecovery: true },
    ],
    totalSamples: 5,
    windowDays: 30,
  }

  it('keeps priority work above the fold and leaves trends to Reports', async () => {
    mockRecoveryApi(async (path: string) => {
      if (path === '/dlq/counts') return { open: 0 }
      if (path.startsWith('/dlq/queue?')) return { items: [] }
      if (path === '/recovery/cases?limit=50') return { cases: [] }
      if (path === '/operations/brief') return operatorBrief(
        briefAction({
          id: 'resolve_approvals', kind: 'run_approval', priority: 1,
          target: { kind: 'run_node', id: 'human-approve', runId: 'run-1', destination: 'runs' },
        }),
        briefAction({
          id: 'recover_cluster', kind: 'failure_cluster', priority: 2, severity: 'medium',
          params: { category: 'secret_missing', count: 3 }, target: { kind: 'failure_cluster', id: 'cluster-1', destination: 'recover' },
        }),
      )
      if (path === '/recovery/metrics') return baseMetrics
      if (path === '/dlq/clusters') return populatedClusters
      if (path === '/billing/budget' || path.startsWith('/billing/budget?')) {
        return { allowed: true, monthlyUsdSpent: 0, monthlyUsdLimit: null, policy: 'warn', warningPercent: 80, warningThresholdCrossed: false, exceededAt: null, resolvedScope: null }
      }
      throw new Error(`unexpected fetch: ${path}`)
    })

    render(<RecoveryCenterPanel
      {...baseProps}
      runs={populatedRuns as never}
      runNodes={populatedNodes as never}
      deadLetters={populatedDlq as never}
    />)

    expect(await screen.findByTestId('home-priority-inbox')).toBeInTheDocument()
    // The inbox shell exists before its asynchronously fetched actions.
    expect(await screen.findByTestId('recovery-center-action-resolve_approvals')).toBeInTheDocument()
    expect(await screen.findByTestId('recovery-center-action-recover_cluster')).toBeInTheDocument()
    expect(screen.getByTestId('recovery-center-action-recover_cluster')).toHaveTextContent('Open recovery queue')
    expect(screen.getByTestId('home-decision-inbox')).toBeInTheDocument()
    expect(screen.getByTestId('home-operator-open')).toBeInTheDocument()
    for (const trend of [
      'recovery-center-metric-verified-recovery', 'recovery-center-metric-sla', 'recovery-heatmap',
      'recovery-center-tile-clusters', 'recovery-center-tile-calibration', 'recovery-validation-section',
    ]) expect(screen.queryByTestId(trend)).toBeNull()
    expect(vi.mocked(api)).not.toHaveBeenCalledWith('/recovery/calibration-status')
  })

  it('opens the exact oldest visible failure from the priority inbox', async () => {
    mockRecoveryApi(async (path: string) => {
      if (path === '/dlq/counts') return { open: 0 }
      if (path.startsWith('/dlq/queue?')) return { items: [] }
      if (path === '/recovery/cases?limit=50') return { cases: [] }
      if (path === '/operations/brief') return operatorBrief(briefAction({
        id: 'triage_failures', kind: 'routine_triage',
        target: { kind: 'dead_letter', id: 'dlq-1', runId: 'run-1', destination: 'recover' },
      }))
      if (path === '/recovery/metrics') return baseMetrics
      if (path === '/dlq/clusters') return baseClusters
      if (path === '/billing/budget' || path.startsWith('/billing/budget?')) {
        return { allowed: true, monthlyUsdSpent: 0, monthlyUsdLimit: null, policy: 'warn', warningPercent: 80, warningThresholdCrossed: false, exceededAt: null, resolvedScope: null }
      }
      throw new Error(`unexpected fetch: ${path}`)
    })
    render(<RecoveryCenterPanel
      {...baseProps}
      runs={populatedRuns as never}
      runNodes={populatedNodes as never}
      deadLetters={populatedDlq as never}
    />)
    const cta = await screen.findByTestId('recovery-center-action-cta-triage_failures')
    fireEvent.click(cta)
    expect(baseProps.onOpenRecoveryQueue).toHaveBeenCalledWith('dlq-1')
  })

  it('investigates a failure from What needs you in a side panel and returns focus on close', async () => {
    mockRecoveryApi(async (path: string) => {
      if (path === '/dlq/counts') return { open: 0 }
      if (path.startsWith('/dlq/queue?')) return { items: [] }
      if (path === '/recovery/cases?limit=50') return { cases: [] }
      if (path === '/operations/brief') return operatorBrief(
        briefAction({
          id: 'resolve_approvals', kind: 'run_approval',
          target: { kind: 'run_node', id: 'human-approve', runId: 'run-1', destination: 'runs' },
        }),
        briefAction({
          id: 'recover_cluster', kind: 'failure_cluster', priority: 2, severity: 'medium',
          params: { category: 'network_timeout', count: 2 },
          target: { kind: 'failure_cluster', id: 'cluster-1', runId: 'run-1', destination: 'recover' },
        }),
      )
      if (path === '/v1/runs/run-1/investigation') return {
        runId: 'run-1', nodeId: 'fetch', workflowName: '', signature: 'Network timeout on http node', category: 'network_timeout',
        hypotheses: [{ id: 'network', verdict: 'validated', reason: 'network_failed',
          params: { signature: 'Network timeout on http node', count: 1, runs: 1 }, evidence: [] }],
        conclusion: 'network', action: null, generatedAt: '2026-11-06T12:00:00Z',
      }
      if (path === '/recovery/metrics') return baseMetrics
      if (path === '/dlq/clusters') return populatedClusters
      if (path === '/billing/budget' || path.startsWith('/billing/budget?')) {
        return { allowed: true, monthlyUsdSpent: 0, monthlyUsdLimit: null, policy: 'warn', warningPercent: 80, warningThresholdCrossed: false, exceededAt: null, resolvedScope: null }
      }
      throw new Error(`unexpected fetch: ${path}`)
    })
    const { rerender } = render(<RecoveryCenterPanel
      {...baseProps}
      runs={populatedRuns as never}
      runNodes={populatedNodes as never}
      deadLetters={populatedDlq as never}
    />)
    const investigate = await screen.findByTestId('recovery-center-action-investigate-recover_cluster')
    expect(investigate).toHaveAccessibleName('Investigate Recover 2 related failures')
    expect(screen.queryByTestId('recovery-center-action-investigate-resolve_approvals')).toBeNull()

    investigate.focus()
    fireEvent.click(investigate)
    expect(await screen.findByTestId('home-investigation-panel')).toHaveAccessibleName('Recover 2 related failures')
    expect(await screen.findByTestId('home-investigation-step-network')).toHaveTextContent('Validated')
    expect(screen.getByText('Why does fetch fail?')).toBeInTheDocument()
    expect(baseProps.onOpenRecoveryQueue).not.toHaveBeenCalled()

    fireEvent.click(screen.getByTestId('home-investigation-close'))
    expect(screen.queryByTestId('home-investigation-panel')).toBeNull()
    expect(investigate).toHaveFocus()

    fireEvent.click(investigate)
    expect(await screen.findByTestId('home-investigation-panel')).toBeInTheDocument()
    fireEvent.click(screen.getByTestId('home-operator-open'))
    expect(await screen.findByTestId('home-operator-panel')).toBeInTheDocument()
    activeOrgId = 'org-b'
    rerender(<RecoveryCenterPanel
      {...baseProps}
      runs={populatedRuns as never}
      runNodes={populatedNodes as never}
      deadLetters={populatedDlq as never}
    />)
    expect(screen.queryByTestId('home-investigation-panel')).toBeNull()
    expect(screen.queryByTestId('home-operator-panel')).toBeNull()
  })

  it('routes clustered recovery work to the recovery queue', async () => {
    mockRecoveryApi(async (path: string) => {
      if (path === '/dlq/counts') return { open: 0 }
      if (path.startsWith('/dlq/queue?')) return { items: [] }
      if (path === '/recovery/cases?limit=50') return { cases: [] }
      if (path === '/operations/brief') return operatorBrief(briefAction({
        id: 'recover_cluster', kind: 'failure_cluster', severity: 'medium', params: { category: 'secret_missing', count: 3 },
        target: { kind: 'failure_cluster', id: 'cluster-1', destination: 'recover' },
      }))
      if (path === '/recovery/metrics') return baseMetrics
      if (path === '/dlq/clusters') return populatedClusters
      if (path === '/billing/budget' || path.startsWith('/billing/budget?')) {
        return { allowed: true, monthlyUsdSpent: 0, monthlyUsdLimit: null, policy: 'warn', warningPercent: 80, warningThresholdCrossed: false, exceededAt: null, resolvedScope: null }
      }
      throw new Error(`unexpected fetch: ${path}`)
    })
    render(<RecoveryCenterPanel
      {...baseProps}
      runs={populatedRuns as never}
      runNodes={populatedNodes as never}
      deadLetters={populatedDlq as never}
    />)
    fireEvent.click(await screen.findByTestId('recovery-center-action-cta-recover_cluster'))
    // The recovery queue is where a cluster can actually be acted on; the
    // Settings copy of the card is read-only. Handing over the first open
    // dead letter lands the operator on the row, not just the destination.
    expect(baseProps.onOpenRecoveryQueue).toHaveBeenCalled()
    expect(baseProps.onOpenTab).not.toHaveBeenCalledWith('operations')
  })

  describe('decision inbox', () => {
    const now = Date.now()
    const inbox = {
      decidedToday: { since: new Date(now - 3_600_000).toISOString(), byYou: 2, byOthers: 1 },
      items: [
        {
          kind: 'tool_approval', id: 'ta-1', runId: 'run-1', nodeId: 'refund', workflowId: 'wf-1', tool: 'http.request',
          title: 'Refund $49.00', workflowName: 'Customer refunds', requester: { kind: 'agent', id: 'agent:a1', name: 'triage-agent' },
          since: new Date(now - 60_000).toISOString(), expiresAt: new Date(now + 18 * 60_000).toISOString(), onTimeout: 'auto_reject',
        },
        {
          kind: 'recovery_patch', id: 'case-1', runId: 'run-2', nodeId: 'post', workflowId: 'wf-2', title: 'Post the invoice',
          workflowName: 'Invoice sync', requester: { kind: 'agent', id: 'agent:a2', name: 'ops-claude' },
          since: new Date(now - 7_200_000).toISOString(), expiresAt: null, onTimeout: null,
        },
      ],
    } as const
    const reads = () => mockRecoveryApi(async (path: string) => {
      if (path === '/dlq/counts') return { open: 0 }
      if (path.startsWith('/dlq/queue?')) return { items: [] }
      if (path === '/recovery/cases?limit=50') return { cases: [] }
      if (path === '/operations/brief') return operatorBrief(
        briefAction({
          id: 'resolve_approvals', kind: 'run_approval', priority: 1,
          target: { kind: 'run_node', id: 'refund', runId: 'run-1', destination: 'runs' },
        }),
        briefAction({ id: 'review_case', kind: 'semantic_case', priority: 2, target: { kind: 'recovery_case', id: 'case-1', destination: 'recoveryCase' } }),
        // A step the viewer may watch but not decide never reaches their inbox, so it stays here.
        briefAction({
          id: 'resolve_other', kind: 'run_approval', priority: 2,
          target: { kind: 'run_node', id: 'sign', runId: 'run-9', destination: 'runs' },
        }),
      )
      if (path === '/recovery/metrics') return baseMetrics
      if (path === '/dlq/clusters') return baseClusters
      // The detail's own read; failing it leaves the way to the run.
      if (path.startsWith('/v1/needs-you/tool-approvals/')) throw new Error('offline')
      throw new Error(`unexpected fetch: ${path}`)
    })

    it('leads with the count, keeps only ranked work the inbox does not list, and opens the selected decision', async () => {
      reads()
      render(<RecoveryCenterPanel {...baseProps} needsYou={{ status: 'ready', inbox: inbox as never }} />)
      expect(screen.getByTestId('home-hero-count')).toHaveTextContent('2')
      expect(screen.getByTestId('home-hero-expiring')).toHaveTextContent('1 approval expires in under 30 minutes.')
      expect(await screen.findByTestId('recovery-center-action-resolve_other')).toBeInTheDocument()
      expect(screen.queryByTestId('recovery-center-action-resolve_approvals')).toBeNull()
      expect(screen.queryByTestId('recovery-center-action-review_case')).toBeNull()

      expect(await screen.findByTestId('home-detail-question')).toHaveTextContent('Approve Refund $49.00?')
      fireEvent.click(screen.getByTestId('home-detail-open'))
      expect(baseProps.onOpenRun).toHaveBeenCalledWith('run-1', 'runs')

      fireEvent.click(screen.getByTestId('home-inbox-row-recovery_patch:case-1'))
      expect(await screen.findByTestId('home-detail-question')).toHaveTextContent('Post the invoice')
      fireEvent.click(screen.getByTestId('home-detail-open'))
      expect(baseProps.onOpenRecoveryCase).toHaveBeenCalledWith('case-1')
    })

    it('keeps the decision on screen when a later read adds a sooner one', async () => {
      reads()
      const patchOnly = { ...inbox, items: [inbox.items[1]] }
      const { rerender } = render(<RecoveryCenterPanel {...baseProps} needsYou={{ status: 'ready', inbox: patchOnly as never }} />)
      expect(await screen.findByTestId('home-detail-question')).toHaveTextContent('Post the invoice')

      rerender(<RecoveryCenterPanel {...baseProps} needsYou={{ status: 'ready', inbox: inbox as never }} />)
      expect(await screen.findByTestId('home-detail-question')).toHaveTextContent('Post the invoice')
      expect(screen.getByTestId('home-decision-detail')).toHaveAttribute('data-decision-key', 'recovery_patch:case-1')
    })

    it('routes the health contributors to where each signal is acted on', async () => {
      reads()
      render(<RecoveryCenterPanel {...baseProps} deadLetters={populatedDlq as never} needsYou={{ status: 'ready', inbox: inbox as never }} />)
      fireEvent.click(await screen.findByTestId('home-contributor-failures'))
      expect(baseProps.onOpenRecoveryQueue).toHaveBeenCalledOnce()
      fireEvent.click(await screen.findByTestId('home-contributor-success'))
      expect(baseProps.onOpenTab).toHaveBeenLastCalledWith('runs')
    })
  })

  describe('AI budget banner', () => {
    const budgetReads = (budget: unknown) => mockRecoveryApi(async (path: string) => {
      if (path === '/dlq/counts') return { open: 0 }
      if (path.startsWith('/dlq/queue?')) return { items: [] }
      if (path === '/recovery/cases?limit=50') return { cases: [] }
      if (path === '/operations/brief') return operatorBrief()
      if (path === '/recovery/metrics') return baseMetrics
      if (path === '/dlq/clusters') return baseClusters
      if (path === '/billing/budget') return budget
      throw new Error(`unexpected fetch: ${path}`)
    })

    it('stays hidden below the warning threshold', async () => {
      budgetReads({ monthlyUsdSpent: 5, monthlyUsdLimit: 10, warningPercent: 80, warningThresholdCrossed: false })
      render(<RecoveryCenterPanel {...baseProps} />)
      await waitFor(() => expect(vi.mocked(api)).toHaveBeenCalledWith('/billing/budget'))
      await screen.findByTestId('home-contributor-success')
      expect(screen.queryByTestId('home-budget-banner')).toBeNull()
    })

    it('appears at the threshold and opens the budget settings', async () => {
      budgetReads({ monthlyUsdSpent: 8.5, monthlyUsdLimit: 10, warningPercent: 80, warningThresholdCrossed: true })
      render(<RecoveryCenterPanel {...baseProps} />)
      const banner = await screen.findByTestId('home-budget-banner')
      expect(banner).toHaveTextContent('85% used · $8.50 / $10.00')
      expect(banner.querySelector('.ui-status-summary--warning')).not.toBeNull()
      fireEvent.click(screen.getByTestId('home-budget-banner-open-settings'))
      expect(baseProps.onOpenTab).toHaveBeenCalledWith('operations')
    })

    it('escalates once the limit is reached', async () => {
      budgetReads({ monthlyUsdSpent: 12, monthlyUsdLimit: 10, warningPercent: 80, warningThresholdCrossed: true })
      render(<RecoveryCenterPanel {...baseProps} />)
      const banner = await screen.findByTestId('home-budget-banner')
      expect(banner.querySelector('.ui-status-summary--danger')).not.toBeNull()
    })

    it('does not show the previous organization\'s banner after a switch', async () => {
      budgetReads({ monthlyUsdSpent: 9, monthlyUsdLimit: 10, warningPercent: 80, warningThresholdCrossed: true })
      const { rerender } = render(<RecoveryCenterPanel {...baseProps} />)
      await screen.findByTestId('home-budget-banner')
      activeOrgId = 'org-b'
      budgetReads({ monthlyUsdSpent: 0, monthlyUsdLimit: 10, warningPercent: 80, warningThresholdCrossed: false })
      rerender(<RecoveryCenterPanel {...baseProps} />)
      expect(screen.queryByTestId('home-budget-banner')).toBeNull()
    })
  })

  it('leads with approval work and opens the exact waiting run', async () => {
    const waitingRun = {
      id: 'run-waiting',
      status: 'waiting',
      hasWaitingNodes: true,
      workflowName: 'Approval workflow',
      createdAt: '2026-07-28T13:00:00.000Z',
    }
    mockRecoveryApi(async (path: string) => {
      if (path === '/dlq/counts') return { open: 0 }
      if (path.startsWith('/dlq/queue?')) return { items: [] }
      if (path === '/recovery/cases?limit=50') return { cases: [] }
      if (path === '/operations/brief') return operatorBrief(briefAction({
        id: 'resolve_approvals', kind: 'run_approval',
        target: { kind: 'run_node', id: 'human-approve', runId: 'run-waiting', destination: 'runs' },
      }))
      if (path === '/recovery/metrics') return baseMetrics
      if (path === '/dlq/clusters') return populatedClusters
      if (path === '/billing/budget' || path.startsWith('/billing/budget?')) {
        return { allowed: true, monthlyUsdSpent: 0, monthlyUsdLimit: null, policy: 'warn', warningPercent: 80, warningThresholdCrossed: false, exceededAt: null, resolvedScope: null }
      }
      throw new Error(`unexpected fetch: ${path}`)
    })
    render(<RecoveryCenterPanel
      {...baseProps}
      runs={[...populatedRuns, waitingRun] as never}
      runNodes={populatedNodes as never}
      deadLetters={populatedDlq as never}
    />)
    await waitFor(() => expect(screen.getByTestId('recovery-center-action-resolve_approvals')).toBeInTheDocument())
    fireEvent.click(screen.getByTestId('recovery-center-action-cta-resolve_approvals'))
    expect(baseProps.onOpenRun).toHaveBeenCalledWith('run-waiting', 'runs')
  })

  it('renders the Recovery Center-greeting header with the user display name', async () => {
    mockRecoveryApi(async (path: string) => {
      if (path === '/dlq/counts') return { open: 0 }
      if (path.startsWith('/dlq/queue?')) return { items: [] }
      if (path === '/recovery/cases?limit=50') return { cases: [] }
      if (path === '/operations/brief') return operatorBrief()
      if (path === '/recovery/metrics') return baseMetrics
      if (path === '/dlq/clusters') return populatedClusters
      if (path === '/billing/budget' || path.startsWith('/billing/budget?')) {
        return { allowed: true, monthlyUsdSpent: 0, monthlyUsdLimit: null, policy: 'warn', warningPercent: 80, warningThresholdCrossed: false, exceededAt: null, resolvedScope: null }
      }
      throw new Error(`unexpected fetch: ${path}`)
    })
    render(<RecoveryCenterPanel
      {...baseProps}
      runs={populatedRuns as never}
      runNodes={populatedNodes as never}
      deadLetters={populatedDlq as never}
    />)
    await waitFor(() => {
      // With open failures the hero leads with the action title and demotes
      // the personalized greeting to the subline — assert the name still
      // renders somewhere in the hero, not specifically in the h1.
      const hero = screen.getByTestId('recovery-center-greeting').closest('header')
      expect(hero?.textContent).toMatch(/jane/i)
    })
  })

  it('surfaces the longest open downtime and a real clean streak', async () => {
    const dayMs = 86_400_000
    const todayMs = Date.now()
    const recoveryDays = [2, 1, 0].map((daysAgo) => ({
      day: new Date(todayMs - daysAgo * dayMs).toISOString().slice(0, 10),
      failures: 1,
      recovered: 1,
      mttrSeconds: 0,
    }))
    mockRecoveryApi(async (path: string) => {
      if (path === '/dlq/counts') return { open: 0 }
      if (path.startsWith('/dlq/queue?')) return { items: [] }
      if (path === '/recovery/cases?limit=50') return { cases: [] }
      if (path === '/operations/brief') return operatorBrief()
      if (path === '/recovery/metrics') return baseMetrics
      if (path === '/dlq/clusters') return baseClusters
      if (path === '/recovery/heatmap?days=90') {
        return { days: recoveryDays }
      }
      if (path === '/billing/budget' || path.startsWith('/billing/budget?')) {
        return { allowed: true, monthlyUsdSpent: 0, monthlyUsdLimit: null, policy: 'warn' }
      }
      throw new Error(`unexpected fetch: ${path}`)
    })
    const oldFailure = {
      ...populatedDlq[0],
      createdAt: new Date(Date.now() - 5 * 60 * 60 * 1000).toISOString(),
    }

    render(<RecoveryCenterPanel {...baseProps} deadLetters={[oldFailure] as never} />)

    const downtime = await screen.findByTestId('recovery-center-longest-downtime')
    expect(downtime).toHaveTextContent(/5h/)
    expect(downtime).toHaveAttribute('data-severity', 'danger')
    expect(await screen.findByTestId('recovery-center-clean-streak')).toHaveTextContent('3-day clean streak')
  })

  it('uses the org-wide count and oldest queue row instead of the capped bootstrap page', async () => {
    const { workflowJson: _workflow, nodeJson: _node, ...summary } = populatedDlq[0]!
    const oldest = { ...summary, createdAt: new Date(Date.now() - 5 * 60 * 60 * 1000).toISOString() }
    mockRecoveryApi(async (path: string) => {
      if (path === '/recovery/cases?limit=50') return { cases: [] }
      if (path === '/operations/brief') return operatorBrief(briefAction({
        id: 'triage_failures', kind: 'routine_triage',
        target: { kind: 'dead_letter', id: oldest.id, runId: oldest.runId, destination: 'recover' },
      }))
      if (path === '/recovery/metrics') return baseMetrics
      if (path === '/dlq/clusters') return baseClusters
      if (path === '/recovery/heatmap?days=90') return { days: [] }
      if (path === '/dlq/counts') return { total: 150, open: 1, replayed: 149, resolved: 0 }
      if (path === '/dlq/queue?status=open&sort=oldest&limit=1') {
        return { items: [oldest], nextCursor: null, hasMore: false }
      }
      if (path === '/billing/budget' || path.startsWith('/billing/budget?')) {
        return { allowed: true, monthlyUsdSpent: 0, monthlyUsdLimit: null, policy: 'warn' }
      }
      throw new Error(`unexpected fetch: ${path}`)
    })

    render(<RecoveryCenterPanel {...baseProps} deadLetters={[]} />)

    await waitFor(() => {
      expect(screen.getByTestId('recovery-center-action-triage_failures'))
        .toHaveTextContent('Triage an open failure')
    })
    const downtime = await screen.findByTestId('recovery-center-longest-downtime')
    expect(downtime).toHaveTextContent(/5h/)
    expect(downtime).toHaveAttribute('data-severity', 'danger')
  })

  it('does not invent a clean streak for a workspace without heatmap activity', async () => {
    mockRecoveryApi(async (path: string) => {
      if (path === '/dlq/counts') return { open: 0 }
      if (path.startsWith('/dlq/queue?')) return { items: [] }
      if (path === '/recovery/cases?limit=50') return { cases: [] }
      if (path === '/operations/brief') return operatorBrief()
      if (path === '/recovery/metrics') return baseMetrics
      if (path === '/dlq/clusters') return baseClusters
      if (path === '/recovery/heatmap?days=90') return { days: [] }
      if (path === '/billing/budget' || path.startsWith('/billing/budget?')) {
        return { allowed: true, monthlyUsdSpent: 0, monthlyUsdLimit: null, policy: 'warn' }
      }
      throw new Error(`unexpected fetch: ${path}`)
    })

    render(<RecoveryCenterPanel {...baseProps} />)

    await waitFor(() => expect(screen.getByTestId('home-health-summary')).toHaveTextContent('On track'))
    expect(screen.queryByTestId('recovery-center-clean-streak')).toBeNull()
  })
})

describe('<RecoveryCenterPanel /> — semantic outcome incidents', () => {
  it('surfaces semantic work as a priority and opens the exact case', async () => {
    mockRecoveryApi(async (path: string) => {
      if (path === '/operations/brief') return operatorBrief(briefAction({
        id: 'recovery-case:case-1', kind: 'semantic_case', severity: 'critical',
        target: { kind: 'recovery_case', id: 'case-1', runId: 'run-1', destination: 'recoveryCase' },
      }))
      if (path === '/recovery/metrics') return baseMetrics
      if (path === '/dlq/clusters') return baseClusters
      if (path === '/recovery/heatmap?days=90') return { days: [] }
      if (path === '/recovery/validation?windowDays=30') return baseValidation
      if (path === '/recovery/cases?limit=50') {
        return {
          cases: [
            {
              id: 'case-1',
              runId: 'run-1',
              workflowId: 'workflow-1',
              source: 'semantic_violation',
              detectorId: 'ai-mode',
              detectorKind: 'expression',
              action: 'quarantine',
              message: 'AI output is required',
              state: 'contained',
              createdAt: '2026-07-27T12:00:00.000Z',
            },
            {
              id: 'case-2',
              runId: 'run-2',
              workflowId: 'workflow-2',
              source: 'semantic_violation',
              detectorId: 'review-note',
              detectorKind: 'schema',
              action: 'observe',
              message: 'Review note is missing',
              state: 'detected',
              createdAt: '2026-07-27T11:00:00.000Z',
            },
          ],
        }
      }
      if (path === '/recovery/ledger') return null
      if (path === '/recovery/my-wins?days=30') return { recovered: 0, windowDays: 30 }
      if (path.startsWith('/dlq/counts')) return { open: 0 }
      if (path.startsWith('/dlq/queue')) return { items: [] }
      if (path === '/billing/budget' || path.startsWith('/billing/budget?')) {
        return { allowed: true, monthlyUsdSpent: 0, monthlyUsdLimit: null, policy: 'warn' }
      }
      if (path === '/recovery/calibration-status') {
        return { enabled: true, windowDays: 30, minimumSampleSize: 20, calibrations: [] }
      }
      throw new Error(`unexpected fetch: ${path}`)
    })

    render(<RecoveryCenterPanel {...baseProps} />)

    const action = await screen.findByTestId('recovery-center-action-recovery-case:case-1')
    expect(action).toHaveTextContent('Diagnose a business outcome incident')
    expect(screen.getByText('A declared workflow outcome did not hold. Review bounded evidence and recovery candidates.')).toBeVisible()
    expect(screen.getByTestId('recovery-center-greeting').closest('header'))
      .not.toHaveAttribute('data-all-clear')
    fireEvent.click(screen.getByTestId('recovery-center-action-cta-recovery-case:case-1'))
    expect(baseProps.onOpenRecoveryCase).toHaveBeenCalledWith('case-1')
    expect(api).not.toHaveBeenCalledWith(
      expect.stringContaining('/resolve'),
      expect.anything(),
    )
  })

  it.each([
    ['request failure', () => { throw new Error('semantic projection unavailable') }],
    ['section that fails its generated guard', () => ({ cases: [{ id: 'case-1' }] })],
  ])('does not present an all-clear state after a semantic %s', async (_label, semanticResponse) => {
    mockRecoveryApi(async (path: string) => {
      if (path === '/operations/brief') return operatorBrief()
      if (path === '/recovery/cases?limit=50') return semanticResponse()
      if (path === '/recovery/metrics') return baseMetrics
      if (path === '/dlq/clusters') return baseClusters
      if (path === '/recovery/heatmap?days=90') return { days: [] }
      if (path === '/recovery/validation?windowDays=30') return baseValidation
      if (path === '/recovery/ledger') return null
      if (path === '/recovery/my-wins?days=30') return { recovered: 0, windowDays: 30 }
      if (path.startsWith('/dlq/counts')) return { open: 0 }
      if (path.startsWith('/dlq/queue')) return { items: [] }
      if (path === '/billing/budget' || path.startsWith('/billing/budget?')) {
        return { allowed: true, monthlyUsdSpent: 0, monthlyUsdLimit: null, policy: 'warn' }
      }
      if (path === '/recovery/calibration-status') {
        return { enabled: true, windowDays: 30, minimumSampleSize: 20, calibrations: [] }
      }
      return null
    })

    render(<RecoveryCenterPanel {...baseProps} />)

    expect(
      await screen.findByText(/Current health could not be confirmed/i),
    ).toBeVisible()
    expect(screen.getByTestId('home-health-summary')).toHaveTextContent('Status is incomplete')
    expect(screen.getByTestId('recovery-center-greeting').closest('header'))
      .not.toHaveAttribute('data-all-clear')
    expect(screen.queryByTestId('recovery-center-action-review_semantic_cases')).toBeNull()
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }))
    expect(bumpPlatformVersion).toHaveBeenCalledTimes(1)
  })
})

describe('<RecoveryCenterPanel /> — all-clear moment', () => {
  let recoveryLedger = { totalRecovered: 0, downtimeEndedMs: 0, sinceIso: null as string | null }

  function mockAllClearApis(metrics: RecoveryMetrics = baseMetrics, openCount = () => 0) {
    mockRecoveryApi(async (path: string) => {
      if (path === '/dlq/counts') return { open: openCount() }
      if (path.startsWith('/dlq/queue?')) return { items: [] }
      if (path === '/operations/brief') return operatorBrief()
      if (path === '/recovery/metrics') return { ...metrics, downtimeEndedMs: 7_200_000 }
      if (path === '/dlq/clusters') return baseClusters
      if (path === '/recovery/heatmap?days=90') return { days: [] }
      if (path === '/recovery/cases?limit=50') return { cases: [] }
      if (path === '/recovery/ledger') return recoveryLedger
      if (path === '/recovery/my-wins?days=30') return { recovered: 0, windowDays: 30 }
      if (path === '/billing/budget' || path.startsWith('/billing/budget?')) {
        return { allowed: true, monthlyUsdSpent: 0, monthlyUsdLimit: null, policy: 'warn' }
      }
      throw new Error(`unexpected fetch: ${path}`)
    })
  }

  it('does not celebrate an in-place queue transition without terminal impact evidence', async () => {
    recoveryLedger = { totalRecovered: 0, downtimeEndedMs: 0, sinceIso: null }
    mockAllClearApis()
    const failure = {
      id: 'dlq-last', runId: 'run-last', nodeId: 'charge', attempt: 1, status: 'open' as const,
      workflowJson: {}, nodeJson: {}, errorJson: {}, createdAt: new Date().toISOString(),
    }
    const { rerender } = render(<RecoveryCenterPanel {...baseProps} deadLetters={[failure] as never} />)
    await screen.findByTestId('recovery-center-longest-downtime')

    await act(async () => {
      rerender(<RecoveryCenterPanel {...baseProps} deadLetters={[]} />)
    })

    expect(screen.getByTestId('recovery-center-greeting')).not.toHaveTextContent(/^All clear$/)
    expect(screen.queryByTestId('recovery-center-all-clear-summary')).toBeNull()
    expect(screen.queryByTestId('celebration-burst')).toBeNull()
  })

  it('celebrates an in-place terminal ledger increase once the queue is empty', async () => {
    recoveryLedger = { totalRecovered: 0, downtimeEndedMs: 0, sinceIso: null }
    mockAllClearApis()
    const { rerender } = render(<RecoveryCenterPanel {...baseProps} deadLetters={[]} />)
    await waitFor(() => expect(screen.getByTestId('home-health-summary')).toHaveTextContent('On track'))
    await waitFor(() => expect(vi.mocked(api)).toHaveBeenCalledWith('/recovery/home', { signal: expect.any(AbortSignal) }))

    recoveryLedger = {
      totalRecovered: 1,
      downtimeEndedMs: 7_200_000,
      sinceIso: '2026-07-13T12:00:00.000Z',
    }
    act(() => invalidateTags([PLATFORM_TAG]))
    rerender(<RecoveryCenterPanel {...baseProps} deadLetters={[]} />)

    await waitFor(() => expect(screen.getByTestId('recovery-center-greeting')).toHaveTextContent(/^All clear$/))
    expect(screen.getByTestId('recovery-center-all-clear-summary')).toHaveTextContent('2h of downtime ended')
    expect(screen.getByTestId('celebration-burst')).toBeInTheDocument()
  })

  it('detects terminal impact for a background run without a platform-version bump', async () => {
    vi.useFakeTimers()
    recoveryLedger = { totalRecovered: 0, downtimeEndedMs: 0, sinceIso: null }
    mockAllClearApis()
    const view = render(<RecoveryCenterPanel {...baseProps} deadLetters={[]} />)

    try {
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0)
      })
      expect(vi.mocked(api)).toHaveBeenCalledWith('/recovery/home', { signal: expect.any(AbortSignal) })

      recoveryLedger = {
        totalRecovered: 1,
        downtimeEndedMs: 120_000,
        sinceIso: '2026-07-13T12:00:00.000Z',
      }
      await act(async () => {
        await vi.advanceTimersByTimeAsync(60_000)
      })

      expect(screen.getByTestId('recovery-center-greeting')).toHaveTextContent(/^All clear$/)
      expect(screen.getByTestId('recovery-center-all-clear-summary')).toHaveTextContent('2m of downtime ended')
    } finally {
      view.unmount()
      vi.useRealTimers()
    }
  })

  it('pauses fallback reads while hidden and refreshes immediately on return', async () => {
    vi.useFakeTimers()
    const hidden = vi.spyOn(document, 'hidden', 'get').mockReturnValue(true)
    recoveryLedger = { totalRecovered: 0, downtimeEndedMs: 0, sinceIso: null }
    mockAllClearApis()
    const view = render(<RecoveryCenterPanel {...baseProps} deadLetters={[]} />)

    try {
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0)
      })
      const impactCalls = () => vi.mocked(api).mock.calls
        .filter(([path]) => path === '/recovery/home' || path === '/recovery/home?scope=impact')
        .length
      expect(impactCalls()).toBe(1)

      await act(async () => {
        await vi.advanceTimersByTimeAsync(120_000)
      })
      expect(impactCalls()).toBe(1)

      hidden.mockReturnValue(false)
      await act(async () => {
        document.dispatchEvent(new Event('visibilitychange'))
        await vi.advanceTimersByTimeAsync(0)
      })
      expect(impactCalls()).toBe(2)
    } finally {
      view.unmount()
      hidden.mockRestore()
      vi.useRealTimers()
    }
  })

  it('retires a preloaded open row when a later count verifies background recovery', async () => {
    vi.useFakeTimers()
    recoveryLedger = { totalRecovered: 0, downtimeEndedMs: 0, sinceIso: null }
    let openCount = 1
    const failure = {
      id: 'dlq-preloaded', runId: 'run-preloaded', nodeId: 'charge', attempt: 1, status: 'open' as const,
      workflowJson: {}, nodeJson: {}, errorJson: {}, createdAt: new Date().toISOString(),
    }
    const deadLetters = [failure] as never
    mockRecoveryApi(async (path: string) => {
      if (path === '/operations/brief') return operatorBrief()
      if (path === '/recovery/metrics') return { ...baseMetrics, downtimeEndedMs: 120_000 }
      if (path === '/dlq/clusters') return baseClusters
      if (path === '/recovery/heatmap?days=90') return { days: [] }
      if (path === '/recovery/cases?limit=50') return { cases: [] }
      if (path === '/recovery/ledger') return recoveryLedger
      if (path === '/recovery/my-wins?days=30') return { recovered: recoveryLedger.totalRecovered, windowDays: 30 }
      if (path === '/dlq/counts') return { open: openCount }
      if (path === '/dlq/queue?status=open&sort=oldest&limit=1') return { items: [failure] }
      if (path === '/billing/budget' || path.startsWith('/billing/budget?')) {
        return { allowed: true, monthlyUsdSpent: 0, monthlyUsdLimit: null, policy: 'warn' }
      }
      throw new Error(`unexpected fetch: ${path}`)
    })
    const view = render(<RecoveryCenterPanel {...baseProps} deadLetters={deadLetters} />)

    try {
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0)
      })
      expect(vi.mocked(api)).toHaveBeenCalledWith('/recovery/home', { signal: expect.any(AbortSignal) })

      recoveryLedger = {
        totalRecovered: 1,
        downtimeEndedMs: 120_000,
        sinceIso: '2026-07-13T12:00:00.000Z',
      }
      openCount = 0
      await act(async () => {
        await vi.advanceTimersByTimeAsync(10_000)
      })

      expect(screen.getByTestId('recovery-center-greeting')).toHaveTextContent(/^All clear$/)
      expect(screen.getByTestId('recovery-center-all-clear-summary')).toHaveTextContent('2m of downtime ended')
    } finally {
      view.unmount()
      vi.useRealTimers()
    }
  })

  it('buffers terminal evidence when the ledger settles before the queue-empty snapshot', async () => {
    recoveryLedger = { totalRecovered: 0, downtimeEndedMs: 0, sinceIso: null }
    let openCount = 1
    mockAllClearApis(baseMetrics, () => openCount)
    const failure = {
      id: 'dlq-last', runId: 'run-last', nodeId: 'charge', attempt: 1, status: 'open' as const,
      workflowJson: {}, nodeJson: {}, errorJson: {}, createdAt: new Date().toISOString(),
    }
    const { rerender } = render(<RecoveryCenterPanel {...baseProps} deadLetters={[failure] as never} />)
    await screen.findByTestId('recovery-center-longest-downtime')

    recoveryLedger = {
      totalRecovered: 1,
      downtimeEndedMs: 90_000,
      sinceIso: '2026-07-13T12:00:00.000Z',
    }
    act(() => invalidateTags([PLATFORM_TAG]))
    rerender(<RecoveryCenterPanel {...baseProps} deadLetters={[failure] as never} />)
    await waitFor(
      () => expect(screen.getByTestId('home-health-summary')).toHaveTextContent('Needs attention'),
      { timeout: 5_000 },
    )
    expect(screen.getByTestId('recovery-center-greeting')).not.toHaveTextContent(/^All clear$/)

    openCount = 0
    act(() => invalidateTags([PLATFORM_TAG]))
    rerender(<RecoveryCenterPanel {...baseProps} deadLetters={[]} />)
    await waitFor(
      () => expect(screen.getByTestId('recovery-center-greeting')).toHaveTextContent(/^All clear$/),
      { timeout: 5_000 },
    )
    expect(screen.getByTestId('recovery-center-all-clear-summary')).toHaveTextContent('1m of downtime ended')
  })

  it('never celebrates an initially empty workspace', async () => {
    recoveryLedger = { totalRecovered: 0, downtimeEndedMs: 0, sinceIso: null }
    mockAllClearApis(emptyMetrics)

    render(<RecoveryCenterPanel {...baseProps} deadLetters={[]} />)

    await waitFor(() => expect(screen.getByTestId('home-health-summary')).toHaveTextContent('No evidence yet'))
    expect(screen.getByTestId('recovery-center-greeting')).not.toHaveTextContent(/^All clear$/)
    expect(screen.queryByTestId('celebration-burst')).toBeNull()
  })

  it('consumes the transient Runs-to-Home handoff once and prefers its downtime', async () => {
    recoveryLedger = { totalRecovered: 0, downtimeEndedMs: 0, sinceIso: null }
    mockAllClearApis()
    requestRecoveryAllClear({ downtimeMs: 3_660_000 })

    const { unmount } = render(<RecoveryCenterPanel {...baseProps} deadLetters={[]} />)

    await waitFor(() => expect(screen.getByTestId('recovery-center-greeting')).toHaveTextContent(/^All clear$/))
    expect(screen.getByTestId('recovery-center-all-clear-summary')).toHaveTextContent('1h 1m of downtime ended')
    unmount()

    render(<RecoveryCenterPanel {...baseProps} deadLetters={[]} />)
    await waitFor(() => expect(screen.getByTestId('home-health-summary')).toHaveTextContent('On track'))
    expect(screen.getByTestId('recovery-center-greeting')).not.toHaveTextContent(/^All clear$/)
  })
})

describe('Home partial dependencies', () => {
  function healthyRead(path: string): unknown {
    if (path === '/operations/brief') return operatorBrief()
    if (path === '/recovery/metrics') return baseMetrics
    if (path === '/recovery/cases?limit=50') return { cases: [] }
    if (path === '/dlq/clusters') return baseClusters
    if (path === '/dlq/counts') return { open: 0 }
    if (path.startsWith('/dlq/queue?')) return { items: [] }
    throw new Error(`unexpected fetch: ${path}`)
  }

  it('owns the brief request and never renders late priorities from the previous user', async () => {
    let finishOld: (value: unknown) => void = () => { throw new Error('not requested') }
    const old = new Promise(resolve => { finishOld = resolve })
    let briefCalls = 0
    mockRecoveryApi(async path => {
      if (path === '/operations/brief') { briefCalls++; if (briefCalls === 1) return old }
      return healthyRead(path)
    })
    const view = render(<RecoveryCenterPanel {...baseProps} />)
    await waitFor(() => expect(briefCalls).toBe(1))
    const first = vi.mocked(api).mock.calls.find(([path]) => path === '/operations/brief')?.[1]?.signal
    expect(first).toBeInstanceOf(AbortSignal)
    activeUserId = 'another-user'
    view.rerender(<RecoveryCenterPanel {...baseProps} />)
    await waitFor(() => expect(briefCalls).toBe(2))
    await waitFor(() => expect(screen.getByTestId('home-health-summary')).toHaveTextContent('On track'))
    expect(first?.aborted).toBe(true)
    await act(async () => finishOld(operatorBrief(briefAction({ id: 'previous-user-action', kind: 'routine_triage',
      target: { kind: 'dead_letter', id: 'old-dlq', destination: 'recover' } }))))
    expect(screen.queryByTestId('recovery-center-action-previous-user-action')).not.toBeInTheDocument()
    const second = vi.mocked(api).mock.calls.filter(([path]) => path === '/operations/brief')[1][1]?.signal
    view.unmount()
    expect(second?.aborted).toBe(true)
  })

  it('does not replace a newer impact queue with a delayed full snapshot', async () => {
    vi.useFakeTimers()
    let finishMetrics: (value: unknown) => void = () => { throw new Error('not requested') }
    const pending = new Promise(resolve => { finishMetrics = resolve })
    let queueReads = 0
    mockRecoveryApi(async path => {
      if (path === '/recovery/metrics') return pending
      if (path === '/dlq/counts') return { open: queueReads++ === 0 ? 0 : 2 }
      return healthyRead(path)
    })
    const view = render(<RecoveryCenterPanel {...baseProps} />)
    try {
      await act(async () => { await vi.advanceTimersByTimeAsync(0) })
      expect(queueReads).toBe(1)
      await act(async () => { await vi.advanceTimersByTimeAsync(60_000) })
      expect(queueReads).toBe(2)
      await act(async () => finishMetrics(baseMetrics))
      expect(screen.getByTestId('home-health-summary')).toHaveTextContent('Needs attention')
      expect(screen.getByTestId('recovery-center-greeting').closest('header')).toHaveTextContent('2 runs')
    } finally { view.unmount(); vi.useRealTimers() }
  })

  it('retains newer impact evidence when an older full request rejects', async () => {
    vi.useFakeTimers()
    let rejectFull: (reason: Error) => void = () => { throw new Error('not requested') }
    const pending = new Promise((_, reject) => { rejectFull = reject })
    mockRecoveryApi(async path => {
      if (path === '/dlq/counts') return { open: 2 }
      if (path.startsWith('/dlq/queue?')) return { items: [] }
      return healthyRead(path)
    })
    const read = vi.mocked(api).getMockImplementation()!
    vi.mocked(api).mockImplementation((path, options) => path === '/recovery/home' ? pending : read(path, options))
    const view = render(<RecoveryCenterPanel {...baseProps} />)
    try {
      await act(async () => { await vi.advanceTimersByTimeAsync(60_000) })
      expect(screen.getByTestId('home-contributor-failures')).toHaveTextContent(/2$/)
      await act(async () => rejectFull(new Error('old full request failed')))
      expect(screen.getByTestId('home-contributor-failures')).toHaveTextContent(/2$/)
      expect(screen.getByTestId('home-health-summary')).toHaveTextContent('Status is incomplete')
    } finally { view.unmount(); vi.useRealTimers() }
  })

  it('marks a failed impact poll incomplete rather than keeping a healthy zero queue', async () => {
    vi.useFakeTimers()
    let queueReads = 0
    mockRecoveryApi(async path => {
      if (path === '/dlq/counts' && queueReads++ > 0) throw new Error('queue offline')
      return healthyRead(path)
    })
    const view = render(<RecoveryCenterPanel {...baseProps} />)
    try {
      await act(async () => { await vi.advanceTimersByTimeAsync(0) })
      expect(screen.getByTestId('home-health-summary')).toHaveTextContent('On track')
      await act(async () => { await vi.advanceTimersByTimeAsync(60_000) })
      expect(screen.getByTestId('home-health-summary')).toHaveTextContent('Status is incomplete')
    } finally { view.unmount(); vi.useRealTimers() }
  })

  it.each(['brief failure', 'brief warning', 'queue failure', 'queue malformed'] as const)(
    'withholds healthy posture and celebration after %s despite a valid healthy sample', async failure => {
      mockRecoveryApi(async path => {
        if (path === '/operations/brief') {
          if (failure === 'brief failure') throw new Error('brief offline')
          return { ...operatorBrief(), warnings: failure === 'brief warning' ? ['runs_unavailable'] : [] }
        }
        if (path === '/recovery/metrics') return baseMetrics
        if (path === '/recovery/cases?limit=50') return { cases: [] }
        if (path === '/dlq/clusters') return baseClusters
        if (path === '/dlq/counts') {
          if (failure === 'queue failure') throw new Error('queue offline')
          return { open: failure === 'queue malformed' ? 'invalid' : 0 }
        }
        if (path.startsWith('/dlq/queue?')) return { items: [] }
        throw new Error(`unexpected fetch: ${path}`)
      })
      requestRecoveryAllClear({ downtimeMs: 60_000 })
      render(<RecoveryCenterPanel {...baseProps} />)
      await waitFor(() => expect(screen.getByTestId('home-health-summary')).toHaveTextContent('Status is incomplete'))
      expect(screen.queryByLabelText('Health score 87 of 100')).not.toBeInTheDocument()
      expect(screen.queryByTestId('recovery-center-all-clear-summary')).not.toBeInTheDocument()
      expect(screen.queryByTestId('recovery-lab-entry')).not.toBeInTheDocument()
      expect(screen.getByRole('button', { name: 'Retry' })).toBeInTheDocument()
    },
  )
})

describe('<RecoveryCenterPanel /> — degraded metrics endpoint', () => {
  it('owns a new cancellable full-snapshot request on retry and aborts it on unmount', async () => {
    mockRecoveryApi(async path => {
      if (path === '/dlq/counts') return { open: 0 }
      if (path.startsWith('/dlq/queue?')) return { items: [] }
      if (path === '/recovery/cases?limit=50') return { cases: [] }
      if (path === '/operations/brief') return operatorBrief()
      if (path === '/recovery/metrics') return baseMetrics
      if (path === '/dlq/clusters') return baseClusters
      throw new Error(`unexpected fetch: ${path}`)
    })
    const view = render(<RecoveryCenterPanel {...baseProps} />)
    await waitFor(() => expect(screen.getByTestId('home-health-summary')).toHaveTextContent('On track'))
    const fullCalls = () => vi.mocked(api).mock.calls.filter(([path]) => path === '/recovery/home')
    const first = fullCalls()[0][1]?.signal
    expect(first).toBeInstanceOf(AbortSignal)
    act(() => invalidateTags([PLATFORM_TAG]))
    await waitFor(() => expect(fullCalls()).toHaveLength(2))
    const second = fullCalls()[1][1]?.signal
    expect(second).toBeInstanceOf(AbortSignal)
    expect(second).not.toBe(first)
    expect(first?.aborted).toBe(true)
    view.unmount()
    expect(second?.aborted).toBe(true)
  })

  it('marks the mounted full metrics sample stale while impact polling continues', async () => {
    vi.useFakeTimers()
    let metricsReads = 0
    let releaseRefresh: (() => void) | null = null
    mockRecoveryApi(async path => {
      if (path === '/recovery/cases?limit=50') return { cases: [] }
      if (path === '/operations/brief') return operatorBrief()
      if (path === '/recovery/metrics') {
        metricsReads++
        if (metricsReads > 1) await new Promise<void>(resolve => { releaseRefresh = resolve })
        return baseMetrics
      }
      if (path === '/dlq/clusters') return baseClusters
      if (path === '/recovery/ledger') return { totalRecovered: 0, downtimeEndedMs: 0, sinceIso: null }
      if (path === '/recovery/my-wins?days=30') return { recovered: 0, windowDays: 30 }
      if (path === '/dlq/counts') return { open: 0 }
      if (path.startsWith('/dlq/queue?')) return { items: [] }
      throw new Error(`unexpected fetch: ${path}`)
    })
    const fullReads = () => vi.mocked(api).mock.calls.filter(([path]) => path === '/recovery/home').length
    const view = render(<RecoveryCenterPanel {...baseProps} />)
    try {
      await act(async () => { await vi.advanceTimersByTimeAsync(0) })
      expect(screen.getByTestId('home-health-summary')).toHaveTextContent('On track')
      expect(fullReads()).toBe(1)
      await act(async () => { await vi.advanceTimersByTimeAsync(300_000) })
      expect(vi.mocked(api)).toHaveBeenCalledWith('/recovery/home?scope=impact', { signal: expect.any(AbortSignal) })
      expect(screen.getByTestId('home-health-summary')).toHaveTextContent('Previous data')
      expect(screen.queryByLabelText('Health score 87 of 100')).not.toBeInTheDocument()
      expect(fullReads()).toBe(2)
      await act(async () => {
        releaseRefresh?.()
        await vi.advanceTimersByTimeAsync(0)
      })
      expect(screen.getByTestId('home-health-summary')).toHaveTextContent('On track')
      expect(fullReads()).toBe(2)
    } finally { view.unmount(); vi.useRealTimers() }
  })

  it('refreshes an aged metrics sample only once when the refresh fails', async () => {
    vi.useFakeTimers()
    let metricsReads = 0
    mockRecoveryApi(async path => {
      if (path === '/recovery/cases?limit=50') return { cases: [] }
      if (path === '/operations/brief') return operatorBrief()
      if (path === '/recovery/metrics') {
        metricsReads++
        if (metricsReads > 1) throw new Error('offline')
        return baseMetrics
      }
      if (path === '/dlq/clusters') return baseClusters
      if (path === '/recovery/ledger') return { totalRecovered: 0, downtimeEndedMs: 0, sinceIso: null }
      if (path === '/recovery/my-wins?days=30') return { recovered: 0, windowDays: 30 }
      if (path === '/dlq/counts') return { open: 0 }
      if (path.startsWith('/dlq/queue?')) return { items: [] }
      throw new Error(`unexpected fetch: ${path}`)
    })
    const fullReads = () => vi.mocked(api).mock.calls.filter(([path]) => path === '/recovery/home').length
    const view = render(<RecoveryCenterPanel {...baseProps} />)
    try {
      await act(async () => { await vi.advanceTimersByTimeAsync(0) })
      await act(async () => { await vi.advanceTimersByTimeAsync(300_000) })
      expect(fullReads()).toBe(2)
      await act(async () => { await vi.advanceTimersByTimeAsync(900_000) })
      expect(fullReads()).toBe(2)
      expect(screen.getByTestId('home-health-summary')).toHaveTextContent('Previous data')
      expect(screen.getByRole('button', { name: 'Retry' })).toBeInTheDocument()
    } finally { view.unmount(); vi.useRealTimers() }
  })

  it('labels a retained metrics snapshot as stale after refresh fails, then recovers', async () => {
    let failed = false
    let calls = 0
    mockRecoveryApi(async path => {
      if (path === '/dlq/counts') return { open: 0 }
      if (path.startsWith('/dlq/queue?')) return { items: [] }
      if (path === '/recovery/cases?limit=50') return { cases: [] }
      if (path === '/operations/brief') return operatorBrief()
      if (path === '/recovery/metrics') { calls++; if (failed) throw new Error('offline'); return baseMetrics }
      if (path === '/dlq/clusters') return baseClusters
      throw new Error(`unexpected fetch: ${path}`)
    })
    render(<RecoveryCenterPanel {...baseProps} />)
    await waitFor(() => expect(screen.getByTestId('home-health-summary')).toHaveTextContent('On track'))
    failed = true
    act(() => invalidateTags([PLATFORM_TAG]))
    await waitFor(() => expect(calls).toBe(2))
    await waitFor(() => expect(screen.getByTestId('home-health-summary')).toHaveTextContent('Previous data'))
    expect(screen.getByTestId('recovery-center-greeting').closest('header')).toHaveTextContent('current health has not been confirmed')
    expect(screen.queryByLabelText('Health score 87 of 100')).not.toBeInTheDocument()
    expect(screen.queryByTestId('recovery-lab-entry')).not.toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }))
    expect(bumpPlatformVersion).toHaveBeenCalled()
    failed = false
    act(() => invalidateTags([PLATFORM_TAG]))
    await waitFor(() => expect(screen.getByTestId('home-health-summary')).toHaveTextContent('On track'))
  })

  it('surfaces a soft warning when /recovery/metrics fails but still renders tiles', async () => {
    mockRecoveryApi(async (path: string) => {
      if (path === '/dlq/counts') return { open: 0 }
      if (path.startsWith('/dlq/queue?')) return { items: [] }
      if (path === '/recovery/cases?limit=50') return { cases: [] }
      if (path === '/operations/brief') return operatorBrief(briefAction({
        id: 'triage_failures', kind: 'routine_triage',
        target: { kind: 'dead_letter', id: 'dlq-x', runId: 'r1', destination: 'recover' },
      }))
      if (path === '/recovery/metrics') throw new Error('Recovery metrics unavailable')
      if (path === '/dlq/clusters') return baseClusters
      // The Budget tile (5th tile) reads /billing/budget on the same
      // tick; stub a no-budget envelope so the test doesn't trip on an
      // unmatched fetch.
      if (path === '/billing/budget' || path.startsWith('/billing/budget?')) {
        return { allowed: true, monthlyUsdSpent: 0, monthlyUsdLimit: null, policy: 'warn', warningPercent: 80, warningThresholdCrossed: false, exceededAt: null, resolvedScope: null }
      }
      throw new Error(`unexpected fetch: ${path}`)
    })

    render(<RecoveryCenterPanel
      {...baseProps}
      runs={[{ id: 'r1', status: 'failed' }] as never}
      runNodes={[]}
      deadLetters={[{ id: 'dlq-x', runId: 'r1', nodeId: 'http', attempt: 1, status: 'open', workflowJson: { name: 'Demo' }, nodeJson: {}, errorJson: { signature: 'HTTP 401' }, createdAt: new Date().toISOString() }] as never}
    />)

    await waitFor(() => {
      // Targeted match — the empty-budget tile also exposes role="status"
      // text now that the budget tile is in the grid, so we filter by the
      // unique "Metrics unavailable" copy instead of role-only.
      const statuses = screen.getAllByRole('status')
      const banner = statuses.find((node) => /Metrics unavailable/i.test(node.textContent ?? ''))
      expect(banner).toBeDefined()
      expect(banner).toHaveTextContent(/Metrics unavailable/i)
    })
    // The summary also waits for the independent brief/cases/queue reads;
    // the metrics warning alone does not mean those reads have settled.
    await waitFor(() => expect(screen.getByTestId('home-health-summary')).toHaveTextContent('Status is incomplete'))
    expect(screen.getByTestId('recovery-center-action-triage_failures')).toBeInTheDocument()
  })
})
