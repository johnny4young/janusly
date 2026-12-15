import { fireEvent, render, renderHook, screen, waitFor, within } from '@testing-library/react'
import { act } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { api, ApiError } from '../api'
import { changeAppLanguage } from '../i18n'
import { MalformedResponseError } from '../lib/malformed-response'
import { useWorkflowStore } from '../store'
import { ADMIN_ACCESS } from '../test/admin-access'
import { OperationsPage as OperationsPageContent } from './OperationsPage'
import { SettingsDestination } from './SettingsDestination'
import { requestOperationsSection, useRouteOpsSection } from './operations-section-bus'

vi.mock('../api', async (importOriginal) => {
  // The real module keeps ApiError and its status helpers; only the transport is doubled.
  const actual = await importOriginal<typeof import('../api')>()
  const module = ({
  api: vi.fn(),
})
  return {
    ...actual,
    ...module,
    // Typed reads route through contractApi; delegate to the same mock so the
    // path-keyed expectations below keep working.
    contractApi: (_operation: string, path: string, _request: unknown, options?: RequestInit) =>
      options === undefined ? module.api(path) : module.api(path, options),
  }
})

// Each card under the sub-tabs self-fetches on mount. We stub the cards
// to (a) keep this test focused on the page shell, and (b) prove which
// sub-tab is mounted at any moment via a unique DOM marker per card.
vi.mock('./FailureClustersCard', () => ({
  FailureClustersCard: ({ canRecover, canStartRuns }: { canRecover?: boolean; canStartRuns?: boolean }) => (
    <section data-testid="stub-FailureClustersCard" data-can-recover={String(canRecover)} data-can-start-runs={String(canStartRuns)}>
      FailureClusters
    </section>
  ),
}))
vi.mock('./BudgetSettingsPanel', () => ({
  BudgetSettingsPanel: () => <section data-testid="stub-BudgetSettingsPanel">Budget</section>,
}))
vi.mock('./AiGuidanceSettingsPanel', () => ({
  AiGuidanceSettingsPanel: () => <section data-testid="stub-AiGuidanceSettingsPanel">Guidance</section>,
}))
vi.mock('./AuthPolicySettingsPanel', () => ({
  AuthPolicySettingsPanel: () => <section data-testid="stub-AuthPolicySettingsPanel">AuthPolicy</section>,
}))
vi.mock('./ScimDirectorySettingsPanel', () => ({
  ScimDirectorySettingsPanel: () => <section data-testid="stub-ScimDirectorySettingsPanel">Scim</section>,
}))
vi.mock('./PermissionGrantsPanel', () => ({
  PermissionGrantsPanel: () => <section data-testid="stub-PermissionGrantsPanel">Permissions</section>,
}))
vi.mock('./MemoryGovernancePanel', () => ({
  MemoryGovernancePanel: () => <section data-testid="stub-MemoryGovernancePanel">Memory</section>,
}))
vi.mock('./ContextCatalogPanel', () => ({
  ContextCatalogPanel: () => <section data-testid="stub-ContextCatalogPanel">ContextCatalog</section>,
}))
vi.mock('./AuditLogPanel', () => ({
  AuditLogPanel: () => <section data-testid="stub-AuditLogPanel">Audit</section>,
}))
vi.mock('./AlertPoliciesPanel', () => ({
  AlertPoliciesPanel: ({ canWrite }: { canWrite?: boolean }) => (
    <section data-testid="stub-AlertPoliciesPanel" data-can-write={String(canWrite)}>AlertPolicies</section>
  ),
}))
vi.mock('./RecentAlertsCard', () => ({
  RecentAlertsCard: () => <section data-testid="stub-RecentAlertsCard">RecentAlerts</section>,
}))
vi.mock('./McpConnectionsPanel', () => ({
  McpConnectionsPanel: () => <section data-testid="stub-McpConnectionsPanel">Mcp</section>,
}))
vi.mock('./SlackInteractionsPanel', () => ({
  SlackInteractionsPanel: () => <section data-testid="stub-SlackInteractionsPanel">SlackInteractions</section>,
}))
vi.mock('./OAuthConsentPanel', () => ({
  default: () => <section data-testid="stub-OAuthConsentPanel">OAuthConsent</section>,
}))
vi.mock('./AgentsAccessPanel', () => ({
  AgentsAccessPanel: ({ permissions }: { permissions: Record<string, boolean> }) => (
    <section data-testid="stub-AgentsAccessPanel" data-permissions={JSON.stringify(permissions)}>AgentsAccess</section>
  ),
}))

// The Settings tab as the shell mounts it: the page under the destination's bar and signals.
function OperationsPage(props: Parameters<typeof OperationsPageContent>[0]) {
  const access = {
    ...props,
    permissions: 'permissions' in props ? props.permissions : ADMIN_ACCESS.permissions,
    roleBase: props.roleBase ?? 'admin',
  }
  return (
    <SettingsDestination tab="operations" permissions={access.permissions} roleBase={access.roleBase}>
      <OperationsPageContent {...access} />
    </SettingsDestination>
  )
}

const initialState = useWorkflowStore.getState()
const STORAGE_KEY = 'janusly:operations:section'
const clearQueue = { waiting: 0, active: 1, oldestWaitingSeconds: null, warnSeconds: 60 }

const healthyMetrics = {
  windowDays: 30,
  terminalRuns: 12,
  successRate: { value: 95, display: '95.0%', severity: 'healthy', rationale: 'All good.' },
  verifiedRecovery: {
    value: 45_000,
    display: '45.0s',
    severity: 'healthy',
    rationale: 'Production median.',
    rationaleCode: 'verified_recovery.summary',
  },
  mttr: { value: 90_000, display: '1m 30s', severity: 'healthy', rationale: '' },
  p95Latency: { value: 4_000, display: '4.0s', severity: 'healthy', rationale: '' },
  approvalsPending: { value: 0, display: '0', severity: 'neutral', rationale: '' },
  replayRate: { value: 90, display: '90.0%', severity: 'healthy', rationale: '' },
  costThisWindow: {
    value: 0,
    display: '$0',
    severity: 'neutral',
    rationale: '',
    providers: [],
    cache: { inputTokens: 0, readTokens: 0, creationTokens: 0, readSharePercent: null },
  },
}

function stubApiByPath(handlers: Record<string, unknown>) {
  vi.mocked(api).mockImplementation(async (path: string) => {
    for (const key of Object.keys(handlers)) {
      if (path === key || path.startsWith(`${key}?`)) {
        const value = handlers[key]
        if (value instanceof Promise) return value
        return value as unknown
      }
    }
    if (path === '/system/queue') return clearQueue
    return null
  })
}

function barTabs(): HTMLElement[] {
  return within(screen.getByTestId('settings-section-bar')).getAllByRole('button')
}

function barSections(): Array<string | undefined> {
  return barTabs().map((tab) => tab.dataset.section)
}

function currentSections(): Array<string | undefined> {
  return barTabs().filter((tab) => tab.getAttribute('aria-current') === 'page').map((tab) => tab.dataset.section)
}

function dottedSections(): Array<string | undefined> {
  return barTabs().filter((tab) => within(tab).queryByRole('img') !== null).map((tab) => tab.dataset.section)
}

function contentCards(container: HTMLElement): Element[] {
  return Array.from(container.querySelector('.we-operations-page__content')!.children).filter((child) => child.tagName !== 'H3')
}

async function openInfrastructureSettings(): Promise<void> {
  await screen.findByTestId('settings-section-infrastructure')
  fireEvent.click(screen.getByTestId('settings-section-infrastructure'))
}

describe('<OperationsPage />', () => {
  beforeEach(() => {
    window.history.replaceState(null, '', '/')
    vi.mocked(api).mockReset()
    useWorkflowStore.setState({ ...initialState, budgetBlocked: null }, true)
    try {
      window.localStorage.removeItem(STORAGE_KEY)
    } catch {
      // ignore
    }
  })

  afterEach(() => {
    vi.useRealTimers()
  })

  it('defaults to the first section in bar order when nothing is stored', async () => {
    stubApiByPath({
      '/recovery/metrics': healthyMetrics,
      '/health': { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] } },
    })

    render(<OperationsPage />)

    expect(await screen.findByTestId('stub-MemoryGovernancePanel')).toBeInTheDocument()
    expect(barSections()).toEqual([
      'organization', 'access', 'agents', 'integrations', 'ai', 'reliability', 'usage', 'infrastructure',
    ])
    expect(currentSections()).toEqual(['organization'])
    expect(screen.getByTestId('settings-section-organization')).toHaveTextContent('Organization')
    expect(screen.getByTestId('settings-section-integrations')).toHaveTextContent('Connections')
    expect(screen.getByTestId('settings-section-ai')).toHaveTextContent('AI configuration')
    // Panels of the other sections stay dormant until their section is opened.
    expect(screen.queryByTestId('stub-FailureClustersCard')).toBeNull()
    expect(screen.queryByTestId('stub-BudgetSettingsPanel')).toBeNull()
    expect(screen.queryByTestId('stub-AlertPoliciesPanel')).toBeNull()
    expect(screen.queryByTestId('stub-AuthPolicySettingsPanel')).toBeNull()
    await waitFor(() => expect(window.localStorage.getItem(STORAGE_KEY)).toBe('organization'))
  })

  it('defaults a narrower viewer to the first section they may open and lists only theirs', async () => {
    stubApiByPath({ '/health': { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] } } })

    render(<OperationsPage permissions={['mcp.connections.read', 'agents.read']} />)

    expect(await screen.findByTestId('stub-AgentsAccessPanel')).toBeInTheDocument()
    expect(barSections()).toEqual(['agents', 'integrations'])
    expect(currentSections()).toEqual(['agents'])
    expect(screen.queryByTestId('stub-McpConnectionsPanel')).toBeNull()
    expect(screen.queryByTestId('stub-MemoryGovernancePanel')).toBeNull()
  })

  it('renders no bar and no panel for a viewer with no settings permission', async () => {
    stubApiByPath({ '/health': { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] } } })

    render(<OperationsPage permissions={[]} />)

    await waitFor(() => expect(api).toHaveBeenCalledWith('/health'))
    expect(screen.queryByTestId('settings-section-bar')).toBeNull()
    expect(screen.queryByTestId(/^stub-/)).toBeNull()
    expect(window.localStorage.getItem(STORAGE_KEY)).toBeNull()
  })

  it('offers the section bar as the only navigation', async () => {
    stubApiByPath({
      '/recovery/metrics': healthyMetrics,
      '/health': { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] } },
    })

    render(<OperationsPage />)

    await screen.findByTestId('stub-MemoryGovernancePanel')
    expect(screen.getAllByRole('navigation')).toHaveLength(1)
    expect(screen.getByRole('navigation', { name: 'Settings sections' })).toBe(screen.getByTestId('settings-section-bar'))
    expect(screen.queryByTestId('operations-rail')).toBeNull()
    expect(screen.queryByTestId('settings-section-overview')).toBeNull()
    expect(screen.queryByText(/Find a setting/)).toBeNull()
    expect(screen.queryByText(/Workspace configuration/)).toBeNull()
    expect(screen.queryByLabelText('Search settings…')).toBeNull()
    // The open section keeps a heading for heading navigation, hidden because the bar shows its name.
    const headings = screen.getAllByRole('heading', { level: 3 })
    expect(headings.map((heading) => heading.textContent)).toEqual(['Organization'])
    expect(headings[0]).toHaveClass('we-sr-only')
    // The shell reads no per-area counts; only an opened section fetches its own data.
    const paths = vi.mocked(api).mock.calls.map(([path]) => path)
    for (const areaRead of ['/alerts/policies', '/dlq/clusters', '/org/roles', '/org/config', '/credentials', '/mcp/connections']) {
      expect(paths).not.toContain(areaRead)
    }
  })

  it('shows prompt-cache efficiency and per-provider cache tokens', async () => {
    stubApiByPath({
      '/recovery/metrics': {
        ...healthyMetrics,
        costThisWindow: {
          ...healthyMetrics.costThisWindow,
          providers: [
            {
              provider: 'Anthropic',
              model: 'claude-haiku-4-5',
              usd: 1.25,
              tokens: 20_000,
              inputTokens: 16_000,
              cachedInputTokens: 8_000,
              cacheCreationInputTokens: 2_000,
              calls: 4,
            },
            {
              provider: '__other__',
              model: '__other__',
              usd: 0.25,
              tokens: 100,
              inputTokens: 0,
              cachedInputTokens: 0,
              cacheCreationInputTokens: 0,
              calls: 3,
              aggregated: true,
            },
          ],
          cache: {
            inputTokens: 16_000,
            readTokens: 8_000,
            creationTokens: 2_000,
            readSharePercent: 50,
          },
        },
      },
      '/health': { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] } },
    })

    const onOpenTab = vi.fn()
    render(<OperationsPage onOpenTab={onOpenTab} />)
    await screen.findByTestId('settings-section-usage')
    fireEvent.click(screen.getByTestId('settings-section-usage'))

    const summary = await screen.findByLabelText('Prompt cache efficiency')
    expect(summary).toHaveTextContent('Input served from cache50%')
    expect(summary).toHaveTextContent('Cache-read tokens8,000')
    expect(summary).toHaveTextContent('Cache-created tokens2,000')
    expect(screen.getByRole('columnheader', { name: 'Cache read' })).toBeInTheDocument()
    expect(screen.getByRole('columnheader', { name: 'Cache created' })).toBeInTheDocument()
    const costTable = screen.getByTestId('settings-usage-cost-table')
    expect(costTable).toHaveAccessibleName('Cost breakdown table')
    expect(costTable).toHaveAttribute('tabindex', '0')
    expect(screen.getAllByText('8,000')).toHaveLength(2)
    const aggregateRow = screen.getByText('Other providers and models').closest('tr')
    expect(aggregateRow).not.toBeNull()
    expect(within(aggregateRow as HTMLElement).getByText('—')).toBeInTheDocument()

    fireEvent.click(screen.getByTestId('settings-usage-open-cost-steps'))
    expect(onOpenTab).toHaveBeenCalledWith('reports')

    await changeAppLanguage('es')
    expect(costTable).toHaveAccessibleName('Tabla de desglose de costo')
  })

  it.each([
    ['loading', () => new Promise(() => undefined), 'settings-usage-loading', 'Loading…'],
    ['forbidden', () => Promise.reject(new ApiError('Forbidden', { statusCode: 403 })), 'settings-usage-unavailable', "Couldn't load usage totals."],
    ['malformed', () => Promise.reject(new MalformedResponseError()), 'settings-usage-unavailable', "Couldn't load usage totals."],
  ])('never shows a %s usage read as no usage, and keeps the link to the steps', async (_state, read, testId, copy) => {
    await changeAppLanguage('en')
    vi.mocked(api).mockImplementation(async (path: string) => {
      if (path.startsWith('/recovery/metrics')) return read()
      if (path === '/system/queue') return clearQueue
      return null
    })
    render(<OperationsPage permissions={['dlq.read', 'recovery.read', 'runs.read']} />)
    fireEvent.click(await screen.findByTestId('settings-section-usage'))
    expect(await screen.findByTestId(testId)).toHaveTextContent(copy)
    expect(screen.queryByText('No AI usage in the last 30 days')).toBeNull()
    expect(screen.getByTestId('settings-usage-open-cost-steps')).toBeInTheDocument()
  })

  it('states an empty window with AI-only copy and keeps the link to the steps', async () => {
    stubApiByPath({
      '/recovery/metrics': { ...healthyMetrics, costThisWindow: { ...healthyMetrics.costThisWindow, providers: [] } },
      '/health': { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] } },
    })
    render(<OperationsPage permissions={['dlq.read', 'recovery.read', 'runs.read']} />)
    fireEvent.click(await screen.findByTestId('settings-section-usage'))
    expect(await screen.findByText('No AI usage in the last 30 days')).toBeInTheDocument()
    expect(screen.getByText(/Only AI calls are priced/)).toBeInTheDocument()
    expect(screen.getByTestId('settings-usage-open-cost-steps')).toBeInTheDocument()
    expect(screen.queryByTestId('settings-usage-unavailable')).toBeNull()
    await changeAppLanguage('es')
    expect(await screen.findByText('Sin uso de IA en los últimos 30 días')).toBeInTheDocument()
    await changeAppLanguage('en')
  })

  it('offers the cost steps only to an operator who can open Reports and its runs', async () => {
    stubApiByPath({
      '/recovery/metrics': {
        ...healthyMetrics,
        costThisWindow: {
          ...healthyMetrics.costThisWindow,
          providers: [{
            provider: 'Anthropic', model: 'haiku', usd: 1, tokens: 1, inputTokens: 1,
            cachedInputTokens: 0, cacheCreationInputTokens: 0, calls: 1,
          }],
        },
      },
      '/health': { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] } },
    })
    const { unmount } = render(<OperationsPage permissions={['dlq.read', 'recovery.read']} />)
    fireEvent.click(await screen.findByTestId('settings-section-usage'))
    await screen.findByTestId('settings-usage-cost-table')
    expect(screen.queryByTestId('settings-usage-open-cost-steps')).toBeNull()
    unmount()

    render(<OperationsPage permissions={['dlq.read', 'recovery.read', 'runs.read']} />)
    fireEvent.click(await screen.findByTestId('settings-section-usage'))
    expect(await screen.findByTestId('settings-usage-open-cost-steps')).toBeInTheDocument()
  })

  it('mounts only the active sub-tab cards when the operator clicks Reliability', async () => {
    stubApiByPath({
      '/recovery/metrics': healthyMetrics,
      '/health': { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] } },
    })

    render(<OperationsPage />)

    await screen.findByTestId('settings-section-reliability')
    fireEvent.click(screen.getByTestId('settings-section-reliability'))

    expect(await screen.findByTestId('stub-AlertPoliciesPanel')).toBeInTheDocument()
    expect(screen.getByTestId('stub-RecentAlertsCard')).toBeInTheDocument()
    expect(screen.getByTestId('stub-FailureClustersCard')).toBeInTheDocument()
    expect(screen.queryByTestId('stub-BudgetSettingsPanel')).toBeNull()
    expect(screen.queryByTestId('stub-AiGuidanceSettingsPanel')).toBeNull()
    // Access / Integrations cards are not mounted either.
    expect(screen.queryByTestId('stub-AuthPolicySettingsPanel')).toBeNull()
  })

  it('persists the selected section to localStorage on change', async () => {
    stubApiByPath({
      '/recovery/metrics': healthyMetrics,
      '/health': { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] } },
    })

    render(<OperationsPage />)

    await screen.findByTestId('settings-section-reliability')
    fireEvent.click(screen.getByTestId('settings-section-access'))

    await waitFor(() => {
      expect(window.localStorage.getItem(STORAGE_KEY)).toBe('access')
    })
  })

  it('hydrates from localStorage on mount', async () => {
    window.localStorage.setItem(STORAGE_KEY, 'integrations')
    stubApiByPath({
      '/recovery/metrics': healthyMetrics,
      '/health': { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] } },
    })

    render(<OperationsPage />)

    expect(await screen.findByTestId('stub-McpConnectionsPanel')).toBeInTheDocument()
    expect(await screen.findByTestId('stub-SlackInteractionsPanel')).toBeInTheDocument()
    expect(screen.getByTestId('settings-section-integrations')).toHaveAttribute('aria-current', 'page')
    // Reliability panels are NOT mounted because we hydrated to integrations.
    expect(screen.queryByTestId('stub-FailureClustersCard')).toBeNull()
  })

  it('honors external section requests while already mounted', async () => {
    stubApiByPath({
      '/recovery/metrics': healthyMetrics,
      '/health': { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] } },
    })

    render(<OperationsPage />)

    await screen.findByTestId('settings-section-reliability')
    act(() => requestOperationsSection('ai'))

    await screen.findByTestId('stub-BudgetSettingsPanel')
    expect(screen.getByTestId('stub-AiGuidanceSettingsPanel')).toBeInTheDocument()
    expect(screen.getByTestId('settings-section-ai')).toHaveAttribute('aria-current', 'page')
    expect(screen.queryByTestId('stub-FailureClustersCard')).toBeNull()
  })

  it.each(['bogus-tab', 'overview'])('falls back to the first section when localStorage holds %s', async (stored) => {
    window.localStorage.setItem(STORAGE_KEY, stored)
    stubApiByPath({
      '/recovery/metrics': healthyMetrics,
      '/health': { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] } },
    })

    render(<OperationsPage />)

    expect(await screen.findByTestId('stub-MemoryGovernancePanel')).toBeInTheDocument()
    expect(currentSections()).toEqual(['organization'])
    await waitFor(() => expect(window.localStorage.getItem(STORAGE_KEY)).toBe('organization'))
  })

  it('lights the Infrastructure dot when the rate-limiter is degraded', async () => {
    stubApiByPath({
      '/recovery/metrics': healthyMetrics,
      '/health': {
        ok: true,
        rateLimiter: {
          healthy: false,
          degradedBuckets: [
            { bucket: 'ai', errorCount: 4, firstObservedAt: 'x', lastObservedAt: 'x' },
          ],
        },
      },
    })

    render(<OperationsPage />)

    await screen.findByTestId('settings-section-reliability')
    await waitFor(() => {
      expect(screen.getByTestId('settings-section-dot-infrastructure')).toBeInTheDocument()
    })
    expect(screen.getByTestId('settings-section-dot-infrastructure')).toHaveAttribute('data-severity', 'warning')
    // Healthy metrics light nothing else; access/integrations have no page-level signal.
    expect(screen.queryByTestId('settings-section-dot-reliability')).toBeNull()
    expect(screen.queryByTestId('settings-section-dot-usage')).toBeNull()
    expect(screen.queryByTestId('settings-section-dot-access')).toBeNull()
    expect(screen.queryByTestId('settings-section-dot-integrations')).toBeNull()
  })

  it('shows admin queue pressure and lights Infrastructure only above the threshold', async () => {
    stubApiByPath({
      '/recovery/metrics': healthyMetrics,
      '/health': { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] }, queue: { degraded: true } },
      '/system/queue': { waiting: 3, active: 2, oldestWaitingSeconds: 91, warnSeconds: 60 },
      '/system/workers': { status: 'degraded', staleAfterSeconds: 60 },
    })

    render(<OperationsPage />)

    await openInfrastructureSettings()
    const stream = screen.getByText('Live run connection').closest('.we-infrastructure-card__queue')
    expect(stream).not.toBeNull()
    expect(within(stream as HTMLElement).getByText('None')).toBeInTheDocument()
    const chip = await screen.findByTestId('queue-lag-chip')
    expect(chip).toHaveAttribute('data-state', 'delayed')
    expect(chip).toHaveTextContent('Queue delayed')
    expect(chip).toHaveTextContent('Jobs are still processing')
    const fleet = screen.getByTestId('worker-fleet-row')
    expect(fleet).toHaveTextContent('Some execution workers have stopped reporting.')
    expect(fleet).not.toHaveTextContent(/live|stale|instance|commit/i)
    expect(screen.getByTestId('settings-section-dot-infrastructure')).toHaveAttribute('data-severity', 'warning')
  })

  it('shows maintenance pressure independently from a clear workflow queue', async () => {
    stubApiByPath({
      '/recovery/metrics': healthyMetrics,
      '/health': { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] }, queue: { degraded: true } },
      '/system/queue': {
        waiting: 0,
        active: 1,
        oldestWaitingSeconds: null,
        warnSeconds: 60,
        maintenance: {
          waiting: 2,
          active: 0,
          oldestWaitingSeconds: 301,
          warnSeconds: 300,
        },
      },
    })

    render(<OperationsPage />)

    await openInfrastructureSettings()
    expect(await screen.findByTestId('queue-lag-chip')).toHaveAttribute('data-state', 'clear')
    const maintenance = screen.getByTestId('maintenance-queue-lag-chip')
    expect(maintenance).toHaveAttribute('data-state', 'delayed')
    expect(maintenance).toHaveTextContent('Maintenance delayed')
    expect(screen.getByTestId('settings-section-dot-infrastructure')).toHaveAttribute('data-severity', 'warning')
  })

  it('attributes an explicit null maintenance snapshot to the queue store, not transport', async () => {
    stubApiByPath({
      '/recovery/metrics': healthyMetrics,
      '/health': { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] }, queue: null },
      '/system/queue': {
        waiting: 0,
        active: 1,
        oldestWaitingSeconds: null,
        warnSeconds: 60,
        maintenance: null,
      },
    })

    render(<OperationsPage />)

    await openInfrastructureSettings()
    const maintenance = await screen.findByTestId('maintenance-queue-lag-chip')
    expect(maintenance).toHaveTextContent('Maintenance status unavailable — the queue store could not be read')
    expect(maintenance).not.toHaveTextContent('request failed')
  })

  it('treats an unavailable admin queue snapshot as unknown, not empty', async () => {
    stubApiByPath({
      '/recovery/metrics': healthyMetrics,
      '/health': { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] }, queue: null },
      '/system/queue': null,
    })

    render(<OperationsPage />)

    await openInfrastructureSettings()
    const chip = await screen.findByTestId('queue-lag-chip')
    expect(chip).toHaveAttribute('data-state', 'unavailable')
    expect(chip).toHaveTextContent('Queue status unavailable — the queue store could not be read')
    expect(screen.getByTestId('settings-section-dot-infrastructure')).toHaveAttribute('data-severity', 'warning')
  })

  it('does not diagnose an initial queue request failure as a queue-store failure', async () => {
    vi.mocked(api).mockImplementation(async (path: string) => {
      if (path === '/recovery/metrics') return healthyMetrics
      if (path === '/health') return { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] } }
      if (path === '/system/queue') throw new Error('network offline')
      return null
    })

    render(<OperationsPage />)

    await openInfrastructureSettings()
    const chip = await screen.findByTestId('queue-lag-chip')
    expect(chip).toHaveTextContent('Queue status unavailable — request failed')
    expect(chip).not.toHaveTextContent('the queue store could not be read')
  })

  it('hides admin queue telemetry and stops denied polling after a 403', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    let queueCalls = 0
    vi.mocked(api).mockImplementation(async (path: string) => {
      if (path === '/recovery/metrics') return healthyMetrics
      if (path === '/health') return { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] } }
      if (path === '/system/queue') {
        queueCalls += 1
        throw Object.assign(new Error('forbidden'), { statusCode: 403 })
      }
      return null
    })

    render(<OperationsPage />)

    await openInfrastructureSettings()
    await waitFor(() => expect(queueCalls).toBe(1))
    expect(screen.queryByTestId('queue-lag-chip')).toBeNull()
    expect(screen.queryByTestId('settings-section-dot-infrastructure')).toBeNull()

    await act(async () => {
      vi.advanceTimersByTime(40_000)
      await Promise.resolve()
    })
    expect(queueCalls).toBe(1)
  })

  it('keeps the last rate-limiter snapshot visible when a later health poll fails', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    const healthResponses: Array<unknown> = [
      { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] } },
      new Error('health offline'),
    ]
    vi.mocked(api).mockImplementation(async (path: string) => {
      if (path === '/recovery/metrics') return healthyMetrics
      if (path === '/health') {
        const next = healthResponses.shift()
        if (next instanceof Error) throw next
        return next
      }
      return null
    })

    render(<OperationsPage />)

    await openInfrastructureSettings()
    const rateCard = screen.getByText('Rate limiter').closest('.we-infrastructure-card__queue')
    expect(rateCard).not.toBeNull()
    expect(within(rateCard as HTMLElement).getByText('Healthy')).toBeInTheDocument()

    await act(async () => {
      vi.advanceTimersByTime(20_000)
      await Promise.resolve()
    })

    expect(within(rateCard as HTMLElement).getByText('Healthy')).toBeInTheDocument()
  })

  it('escalates the AI dot to danger when a budget block is in store', async () => {
    useWorkflowStore.setState({
      ...initialState,
      budgetBlocked: { monthlyUsdSpent: 12, monthlyUsdLimit: 10, exceededAt: 'org', policy: 'block' },
    }, true)
    stubApiByPath({
      '/recovery/metrics': healthyMetrics,
      '/health': { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] } },
    })

    render(<OperationsPage />)

    await screen.findByTestId('settings-section-reliability')
    await waitFor(() => {
      expect(screen.getByTestId('settings-section-dot-ai')).toHaveAttribute('data-severity', 'danger')
    })
  })

  it('starts Access with the Team entry and opens the members page from it', async () => {
    const onOpenTab = vi.fn()
    stubApiByPath({
      '/recovery/metrics': healthyMetrics,
      '/health': { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] } },
    })

    const { container } = render(<OperationsPage onOpenTab={onOpenTab} />)

    fireEvent.click(await screen.findByTestId('settings-section-access'))
    await screen.findByTestId('stub-PermissionGrantsPanel')
    const entry = screen.getByTestId('settings-entry-members')
    expect(contentCards(container)[0]).toBe(entry)
    expect(entry).toHaveTextContent('Manage members, roles, and access')
    expect(onOpenTab).not.toHaveBeenCalled()

    fireEvent.click(within(entry).getByRole('button', { name: 'Open Team' }))
    expect(onOpenTab).toHaveBeenCalledTimes(1)
    expect(onOpenTab).toHaveBeenCalledWith('members')
  })

  it('hides the Team entry from a viewer who cannot read members', async () => {
    stubApiByPath({ '/health': { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] } } })

    render(<OperationsPage permissions={['org.config.write']} />)

    fireEvent.click(await screen.findByTestId('settings-section-access'))
    expect(await screen.findByTestId('stub-AuthPolicySettingsPanel')).toBeInTheDocument()
    expect(screen.queryByTestId('settings-entry-members')).toBeNull()
  })

  it('opens Connections with the credentials entry and closes it with the Tools entry', async () => {
    const onOpenTab = vi.fn()
    stubApiByPath({
      '/recovery/metrics': healthyMetrics,
      '/health': { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] } },
    })

    const { container } = render(<OperationsPage onOpenTab={onOpenTab} />)

    fireEvent.click(await screen.findByTestId('settings-section-integrations'))
    await screen.findByTestId('stub-McpConnectionsPanel')
    const credentials = screen.getByTestId('settings-entry-credentials')
    const tools = screen.getByTestId('settings-entry-marketplace')
    const cards = contentCards(container)
    expect(cards[0]).toBe(credentials)
    expect(cards[cards.length - 1]).toBe(tools)
    expect(cards.length).toBeGreaterThan(2)

    fireEvent.click(within(credentials).getByRole('button', { name: 'Open Connections' }))
    expect(onOpenTab).toHaveBeenLastCalledWith('credentials')
    fireEvent.click(within(tools).getByRole('button', { name: 'Open Tools' }))
    expect(onOpenTab).toHaveBeenLastCalledWith('marketplace')
    expect(onOpenTab).toHaveBeenCalledTimes(2)
  })

  it('offers each Connections entry only with its own permission', async () => {
    stubApiByPath({ '/health': { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] } } })

    const { rerender } = render(<OperationsPage permissions={['mcp.connections.read']} />)
    expect(await screen.findByTestId('stub-McpConnectionsPanel')).toBeInTheDocument()
    expect(screen.queryByTestId('settings-entry-credentials')).toBeNull()
    expect(screen.queryByTestId('settings-entry-marketplace')).toBeNull()

    rerender(<OperationsPage permissions={['mcp.connections.read', 'workflows.read']} />)
    expect(await screen.findByTestId('settings-entry-marketplace')).toBeInTheDocument()
    expect(screen.queryByTestId('settings-entry-credentials')).toBeNull()
  })

  it('keeps Tools reachable from Connections for a viewer who holds only workflows.read there', async () => {
    window.history.replaceState(null, '', '#/operations/integrations')
    stubApiByPath({ '/recovery/metrics': healthyMetrics, '/health': { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] } } })

    render(<OperationsPage permissions={['recovery.read', 'workflows.read']} />)

    expect(await screen.findByTestId('settings-entry-marketplace')).toBeInTheDocument()
    expect(currentSections()).toEqual(['integrations'])
    expect(contentCards(document.body).map((card) => card.getAttribute('data-testid'))).toEqual(['settings-entry-marketplace'])
  })

  it('separates organization policy from access and marks each opened section on the bar', async () => {
    stubApiByPath({
      '/recovery/metrics': healthyMetrics,
      '/health': { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] } },
    })

    render(<OperationsPage />)

    fireEvent.click(await screen.findByTestId('settings-section-organization'))
    expect(await screen.findByTestId('stub-MemoryGovernancePanel')).toBeInTheDocument()
    expect(screen.getByTestId('stub-ContextCatalogPanel')).toBeInTheDocument()
    expect(screen.getByTestId('stub-AuditLogPanel')).toBeInTheDocument()
    expect(screen.queryByTestId('stub-AuthPolicySettingsPanel')).toBeNull()
    expect(currentSections()).toEqual(['organization'])

    fireEvent.click(screen.getByTestId('settings-section-access'))
    expect(await screen.findByTestId('stub-AuthPolicySettingsPanel')).toBeInTheDocument()
    expect(screen.getByTestId('stub-ScimDirectorySettingsPanel')).toBeInTheDocument()
    expect(screen.getByTestId('stub-PermissionGrantsPanel')).toBeInTheDocument()
    expect(screen.queryByTestId('stub-AgentsAccessPanel')).toBeNull()
    expect(screen.queryByTestId('stub-MemoryGovernancePanel')).toBeNull()
    expect(screen.queryByTestId('stub-AuditLogPanel')).toBeNull()
    expect(currentSections()).toEqual(['access'])

    fireEvent.click(screen.getByTestId('settings-section-agents'))
    expect(await screen.findByTestId('stub-AgentsAccessPanel')).toBeInTheDocument()
    expect(screen.queryByTestId('stub-PermissionGrantsPanel')).toBeNull()
    expect(currentSections()).toEqual(['agents'])

    fireEvent.click(screen.getByTestId('settings-section-integrations'))
    expect(await screen.findByTestId('stub-McpConnectionsPanel')).toBeInTheDocument()
    expect(screen.queryByTestId('stub-AgentsAccessPanel')).toBeNull()
    expect(currentSections()).toEqual(['integrations'])

    fireEvent.click(screen.getByTestId('settings-section-ai'))
    expect(await screen.findByTestId('stub-BudgetSettingsPanel')).toBeInTheDocument()
    expect(screen.queryByTestId('stub-McpConnectionsPanel')).toBeNull()
    expect(currentSections()).toEqual(['ai'])
  })

  it('keeps an area visible when any contained capability is granted', async () => {
    stubApiByPath({
      '/recovery/metrics': healthyMetrics,
      '/health': { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] } },
    })

    render(<OperationsPage permissions={['recovery.read', 'mcp.connections.read']} />)

    expect(await screen.findByTestId('settings-section-integrations')).toBeInTheDocument()
    fireEvent.click(screen.getByTestId('settings-section-integrations'))
    expect(await screen.findByTestId('stub-McpConnectionsPanel')).toBeInTheDocument()
  })

  it('opens Agents & access for agent readers without the admin-only write keys', async () => {
    stubApiByPath({
      '/recovery/metrics': healthyMetrics,
      '/health': { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] } },
    })

    render(<OperationsPage permissions={['recovery.read', 'agents.read']} />)

    expect(screen.queryByTestId('settings-section-access')).toBeNull()
    fireEvent.click(await screen.findByTestId('settings-section-agents'))
    expect(JSON.parse((await screen.findByTestId('stub-AgentsAccessPanel')).dataset.permissions!)).toEqual({
      readClients: true, writeClients: false, readMembers: false, readKeys: false, readConnections: false,
    })
  })

  it('shows an OAuth consent request in Agents & access to an agent writer without Access', async () => {
    stubApiByPath({ '/health': { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] } } })
    window.history.replaceState(null, '', '/?oauth_request=r1#/operations/agents')
    try {
      render(<OperationsPage permissions={['agents.read', 'agents.write']} />)
      expect(await screen.findByTestId('stub-OAuthConsentPanel')).toBeInTheDocument()
      expect(JSON.parse(screen.getByTestId('stub-AgentsAccessPanel').dataset.permissions!)).toMatchObject({ readClients: true, writeClients: true })
    } finally {
      window.history.replaceState(null, '', '/')
    }
  })

  it('does not request recovery metrics for a settings-only permission scope', async () => {
    stubApiByPath({
      '/health': { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] } },
    })

    render(<OperationsPage permissions={['credentials.read']} />)

    expect(await screen.findByTestId('settings-section-integrations'))
      .toHaveAttribute('aria-current', 'page')
    expect(api).not.toHaveBeenCalledWith('/recovery/metrics')
    expect(screen.queryByText(/Recovery metrics are temporarily unavailable/)).toBeNull()
  })

  it('routes credential readers from Connections to the canonical inventory', async () => {
    const onOpenTab = vi.fn()
    stubApiByPath({
      '/recovery/metrics': healthyMetrics,
      '/health': { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] } },
    })

    render(
      <OperationsPage
        permissions={['recovery.read', 'credentials.read']}
        onOpenTab={onOpenTab}
      />,
    )

    fireEvent.click(await screen.findByTestId('settings-section-integrations'))
    fireEvent.click(await screen.findByRole('button', { name: 'Open Connections' }))
    expect(onOpenTab).toHaveBeenCalledWith('credentials')
  })

  it('keeps write-only connection and recovery-governance sections reachable', async () => {
    stubApiByPath({
      '/recovery/metrics': healthyMetrics,
      '/health': { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] } },
    })

    const { rerender } = render(
      <OperationsPage permissions={['recovery.read', 'credentials.write']} />,
    )

    fireEvent.click(await screen.findByTestId('settings-section-integrations'))
    expect(await screen.findByTestId('stub-SlackInteractionsPanel')).toBeInTheDocument()

    rerender(<OperationsPage permissions={['recovery.read']} />)
    fireEvent.click(await screen.findByTestId('settings-section-organization'))
    expect(await screen.findByTestId('stub-MemoryGovernancePanel')).toBeInTheDocument()
    expect(screen.queryByTestId('stub-ContextCatalogPanel')).toBeNull()
  })

  it('renders no settings panel while the session permissions are still unknown', async () => {
    stubApiByPath({ '/health': { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] } } })

    render(<OperationsPage permissions={undefined} />)

    await waitFor(() => expect(api).toHaveBeenCalledWith('/health'))
    await expect(screen.findByTestId('stub-MemoryGovernancePanel', {}, { timeout: 200 })).rejects.toThrow()
    expect(screen.queryByTestId('settings-section-bar')).toBeNull()
    expect(screen.queryByTestId(/^stub-/)).toBeNull()
    const paths = vi.mocked(api).mock.calls.map(([path]) => path)
    expect(paths).not.toContain('/recovery/metrics')
    expect(paths).not.toContain('/system/workers')
  })

  it('keeps admin-rank panels and writes closed for a role that inherits editor', async () => {
    stubApiByPath({ '/health': { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] } } })
    const permissions = [
      'recovery.read', 'workflows.read', 'org.config.write', 'alerts.read', 'alerts.write', 'dlq.read',
      'ai.write', 'recovery.write', 'workflows.write', 'dlq.replay', 'runs.start',
    ]

    const { rerender } = render(<OperationsPage permissions={permissions} roleBase="editor" />)

    expect(await screen.findByTestId('stub-ContextCatalogPanel')).toBeInTheDocument()
    expect(screen.queryByTestId('stub-AuditLogPanel')).toBeNull()
    fireEvent.click(screen.getByTestId('settings-section-reliability'))
    expect(await screen.findByTestId('stub-AlertPoliciesPanel')).toHaveAttribute('data-can-write', 'false')
    expect(screen.getByTestId('stub-FailureClustersCard')).toHaveAttribute('data-can-start-runs', 'true')
    expect(screen.getByTestId('stub-FailureClustersCard')).toHaveAttribute('data-can-recover', 'true')

    rerender(<OperationsPage permissions={permissions} roleBase="viewer" />)
    expect(screen.getByTestId('stub-FailureClustersCard')).toHaveAttribute('data-can-start-runs', 'false')
    expect(screen.getByTestId('stub-FailureClustersCard')).toHaveAttribute('data-can-recover', 'false')
  })

  it('opens no section whose only panels need a rank the role lacks', async () => {
    stubApiByPath({ '/health': { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] } } })

    render(<OperationsPage permissions={['org.config.write', 'org.permissions.write', 'credentials.write']} roleBase="editor" />)

    await waitFor(() => expect(api).toHaveBeenCalledWith('/health'))
    expect(screen.queryByTestId('settings-section-bar')).toBeNull()
    expect(screen.queryByTestId(/^stub-/)).toBeNull()
  })

  it('mounts ContextCatalogPanel for workflows.read viewers without org.config.write', async () => {
    stubApiByPath({
      '/health': { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] } },
    })

    render(<OperationsPage permissions={['workflows.read']} />)

    expect(await screen.findByTestId('stub-ContextCatalogPanel')).toBeInTheDocument()
    expect(currentSections()).toEqual(['organization'])
    expect(screen.queryByTestId('stub-AuditLogPanel')).toBeNull()
  })

  it('does not mount a persisted section after its permissions are removed', async () => {
    window.localStorage.setItem(STORAGE_KEY, 'integrations')
    stubApiByPath({
      '/recovery/metrics': healthyMetrics,
      '/health': { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] } },
    })

    render(<OperationsPage permissions={['recovery.read']} />)

    expect(await screen.findByTestId('stub-MemoryGovernancePanel')).toBeInTheDocument()
    expect(currentSections()).toEqual(['organization'])
    expect(screen.queryByTestId('settings-section-integrations')).toBeNull()
    expect(screen.queryByTestId('stub-McpConnectionsPanel')).toBeNull()
    expect(screen.queryByTestId('stub-SlackInteractionsPanel')).toBeNull()
    await waitFor(() => expect(window.localStorage.getItem(STORAGE_KEY)).toBe('organization'))
  })

  it('rejects inaccessible section requests without persisting them', async () => {
    stubApiByPath({
      '/recovery/metrics': healthyMetrics,
      '/health': { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] } },
    })

    render(<OperationsPage permissions={['recovery.read']} />)
    await screen.findByTestId('settings-section-organization')

    act(() => requestOperationsSection('integrations'))

    expect(currentSections()).toEqual(['organization'])
    expect(window.localStorage.getItem(STORAGE_KEY)).toBe('organization')
    expect(window.location.hash).toBe('#/operations/organization')
    expect(screen.queryByTestId('stub-McpConnectionsPanel')).toBeNull()
  })
})

describe('<OperationsPage /> pane route', () => {
  const healthy = { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] } }

  beforeEach(() => {
    window.history.replaceState(null, '', '/#/operations/organization')
    window.localStorage.removeItem(STORAGE_KEY)
    vi.mocked(api).mockReset()
    useWorkflowStore.setState({ ...initialState, budgetBlocked: null }, true)
    stubApiByPath({ '/recovery/metrics': healthyMetrics, '/health': healthy })
  })

  afterEach(() => {
    vi.restoreAllMocks()
    window.history.replaceState(null, '', '/')
  })

  const goToHash = (hash: string) => act(() => {
    window.history.replaceState(null, '', hash)
    window.dispatchEvent(new HashChangeEvent('hashchange'))
  })

  it.each(['#/operations/overview', '#/operations/nonsense', '#/operations'])(
    'opens the first section for %s and rewrites the hash to it',
    async (hash) => {
      window.history.replaceState(null, '', `/${hash}`)

      render(<OperationsPage />)

      expect(await screen.findByTestId('stub-MemoryGovernancePanel')).toBeInTheDocument()
      expect(currentSections()).toEqual(['organization'])
      await waitFor(() => expect(window.location.hash).toBe('#/operations/organization'))
    },
  )

  it('rewrites a hash naming a closed section to the first one the viewer may open', async () => {
    window.history.replaceState(null, '', '/#/operations/organization')

    render(<OperationsPage permissions={['agents.read']} />)

    expect(await screen.findByTestId('stub-AgentsAccessPanel')).toBeInTheDocument()
    expect(currentSections()).toEqual(['agents'])
    await waitFor(() => expect(window.location.hash).toBe('#/operations/agents'))
  })

  it('follows a hash changed while the page is open', async () => {
    render(<OperationsPage />)
    await screen.findByTestId('settings-section-reliability')

    goToHash('#/operations/access')

    expect(screen.getByTestId('settings-section-access')).toHaveAttribute('aria-current', 'page')
    expect(screen.getByTestId('stub-PermissionGrantsPanel')).toBeInTheDocument()
  })

  it.each(['#/operations/nonsense', '#/operations/overview', '#/operations'])('rewrites %s to the open pane', async (hash) => {
    render(<OperationsPage />)
    fireEvent.click(await screen.findByTestId('settings-section-usage'))

    goToHash(hash)

    expect(window.location.hash).toBe('#/operations/usage')
    expect(screen.getByTestId('settings-section-usage')).toHaveAttribute('aria-current', 'page')
  })

  it('refuses a hash naming a pane the viewer cannot open', async () => {
    render(<OperationsPage permissions={['recovery.read']} />)
    await screen.findByTestId('settings-section-organization')

    goToHash('#/operations/integrations')

    expect(window.location.hash).toBe('#/operations/organization')
    expect(currentSections()).toEqual(['organization'])
    expect(screen.queryByTestId('stub-McpConnectionsPanel')).toBeNull()
  })

  it('gives a pane change its own history entry so Back returns to the previous pane', async () => {
    const push = vi.spyOn(window.history, 'pushState')
    render(<OperationsPage />)

    fireEvent.click(await screen.findByTestId('settings-section-reliability'))

    expect(window.location.hash).toBe('#/operations/reliability')
    expect(push).toHaveBeenCalledTimes(1)
  })

  it('exposes the routed pane to the shell breadcrumb', () => {
    const { result } = renderHook(() => useRouteOpsSection())
    expect(result.current).toBe('organization')

    goToHash('#/operations/access')
    expect(result.current).toBe('access')

    goToHash('#/operations/overview')
    expect(result.current).toBeNull()

    goToHash('#/operations/nonsense')
    expect(result.current).toBeNull()

    goToHash('#/operations')
    expect(result.current).toBeNull()

    goToHash('#/runs')
    expect(result.current).toBeNull()
  })
})

describe('<OperationsPage /> attention dot reasons', () => {
  const healthy = { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] } }

  beforeEach(() => {
    window.history.replaceState(null, '', '/')
    window.localStorage.removeItem(STORAGE_KEY)
    vi.mocked(api).mockReset()
    useWorkflowStore.setState({ ...initialState, budgetBlocked: null }, true)
  })

  const expectReason = async (section: string, reason: string | RegExp) => {
    await waitFor(() => expect(screen.getByTestId(`settings-section-dot-${section}`)).toHaveAccessibleName(reason))
    expect(screen.getByTestId(`settings-section-${section}`).title).toMatch(reason)
  }

  it('keeps the dots while their section is not the open one and lights none when all is well', async () => {
    stubApiByPath({ '/recovery/metrics': healthyMetrics, '/health': healthy })
    const { unmount } = render(<OperationsPage />)
    await screen.findByTestId('stub-MemoryGovernancePanel')
    await waitFor(() => expect(api).toHaveBeenCalledWith('/system/queue'))
    expect(dottedSections()).toEqual([])
    unmount()

    stubApiByPath({
      '/recovery/metrics': {
        ...healthyMetrics,
        successRate: { ...healthyMetrics.successRate, severity: 'unhealthy' },
        costThisWindow: { ...healthyMetrics.costThisWindow, severity: 'unhealthy' },
      },
      '/health': healthy,
      '/system/queue': null,
    })
    render(<OperationsPage />)
    await waitFor(() => expect(dottedSections()).toEqual(['reliability', 'usage', 'infrastructure']))
    fireEvent.click(screen.getByTestId('settings-section-usage'))
    expect(currentSections()).toEqual(['usage'])
    expect(dottedSections()).toEqual(['reliability', 'usage', 'infrastructure'])
  })

  it('raises no dot for an empty workspace whatever its zero bands say', async () => {
    stubApiByPath({
      '/recovery/metrics': {
        ...healthyMetrics,
        terminalRuns: 0,
        successRate: { ...healthyMetrics.successRate, severity: 'unhealthy' },
        costThisWindow: { ...healthyMetrics.costThisWindow, severity: 'unhealthy' },
      },
      '/health': healthy,
    })

    render(<OperationsPage />)

    await screen.findByTestId('stub-MemoryGovernancePanel')
    await waitFor(() => expect(api).toHaveBeenCalledWith('/system/queue'))
    expect(dottedSections()).toEqual([])
  })

  it('explains the Reliability dot with the unhealthy metric', async () => {
    stubApiByPath({
      '/recovery/metrics': {
        ...healthyMetrics,
        successRate: {
          value: 71.4,
          display: '71.4%',
          severity: 'unhealthy',
          rationale: 'fallback',
          rationaleCode: 'success_rate.summary',
          rationaleMeta: { succeeded: 5, terminal: 7 },
        },
      },
      '/health': healthy,
    })

    render(<OperationsPage />)

    const reason = '71.4% — 5 of 7 terminal runs succeeded.'
    await expectReason('reliability', reason)
    expect(screen.getByTestId('settings-section-dot-reliability')).toHaveAttribute('data-severity', 'warning')
    expect(dottedSections()).toEqual(['reliability'])
    expect(screen.getByTestId('settings-section-usage')).not.toHaveAttribute('title')
  })

  it('explains the Usage dot with the unhealthy cost', async () => {
    stubApiByPath({
      '/recovery/metrics': {
        ...healthyMetrics,
        costThisWindow: { ...healthyMetrics.costThisWindow, value: 900, display: '$900', severity: 'unhealthy', rationale: 'Over budget.' },
      },
      '/health': healthy,
    })

    render(<OperationsPage />)

    await expectReason('usage', '$900 — Over budget.')
    expect(screen.getByTestId('settings-section-dot-usage')).toHaveAttribute('data-severity', 'warning')
    expect(dottedSections()).toEqual(['usage'])
  })

  it('explains the AI dot with the blocked budget scope', async () => {
    useWorkflowStore.setState({
      budgetBlocked: { exceededAt: 'workflow' } as never,
    })
    stubApiByPath({ '/recovery/metrics': healthyMetrics, '/health': healthy })

    render(<OperationsPage />)

    await expectReason('ai', /workflow budget exceeded/)
    expect(screen.getByTestId('settings-section-dot-ai')).toHaveAttribute('data-severity', 'danger')
    expect(dottedSections()).toEqual(['ai'])
  })

  it('explains the Infrastructure dot for each issue', async () => {
    stubApiByPath({
      '/recovery/metrics': healthyMetrics,
      '/health': {
        ok: true,
        rateLimiter: {
          healthy: false,
          degradedBuckets: [{ bucket: 'ai', errorCount: 4, firstObservedAt: 'x', lastObservedAt: 'x' }],
        },
      },
      '/system/queue': {
        waiting: 9,
        active: 0,
        oldestWaitingSeconds: 300,
        warnSeconds: 60,
        maintenance: { waiting: 1, active: 1, oldestWaitingSeconds: 300, warnSeconds: 60 },
      },
    })

    render(<OperationsPage />)

    await expectReason('infrastructure', /Rate limiter degraded — 1 bucket failing open/)
    await expectReason('infrastructure', /Workflow queue delayed; work is waiting for a worker/)
    await expectReason('infrastructure', /Maintenance queue delayed; maintenance workers are still processing/)
    expect(screen.getByTestId('settings-section-dot-infrastructure')).toHaveAttribute('data-severity', 'warning')
    expect(dottedSections()).toEqual(['infrastructure'])
  })

  it('names an unreadable queue instead of calling it clear', async () => {
    vi.mocked(api).mockImplementation(async (path: string) => {
      if (path === '/recovery/metrics') return healthyMetrics
      if (path === '/health') return healthy
      if (path === '/system/queue') throw new Error('offline')
      return null
    })

    render(<OperationsPage />)

    await expectReason('infrastructure', /Queue status unavailable — request failed/)
    expect(screen.getByTestId('settings-section-dot-infrastructure')).not.toHaveAccessibleName(/clear/i)
  })
})

describe('<OperationsPage /> survives payloads the contract did not promise', () => {
  beforeEach(() => {
    window.history.replaceState(null, '', '/')
    window.localStorage.removeItem(STORAGE_KEY)
    vi.mocked(api).mockReset()
    useWorkflowStore.setState({ ...initialState, budgetBlocked: null }, true)
  })

  // Every one of these used to throw inside the Operations panel:
  // `metrics?.costThisWindow.severity` stops at `metrics`, not at the missing
  // `costThisWindow`, and `.some((m) => m.severity)` walked undefined metrics.
  for (const [label, payload] of [
    ['empty object', {}],
    ['metric objects missing', { windowDays: 30, terminalRuns: 10 }],
    ['metric fields null', { successRate: null, mttr: null, p95Latency: null, replayRate: null, costThisWindow: null }],
    ['array instead of object', []],
    ['string body', 'garbage'],
  ] as const) {
    it(`renders the bar and the default section with ${label}`, async () => {
      stubApiByPath({
        '/recovery/metrics': payload,
        '/health': { ok: true, rateLimiter: { healthy: true, degradedBuckets: [] } },
      })
      render(<OperationsPage />)
      expect(await screen.findByTestId('stub-MemoryGovernancePanel')).toBeInTheDocument()
      expect(barSections()).toHaveLength(8)
      expect(currentSections()).toEqual(['organization'])
      expect(screen.queryByTestId('settings-section-dot-reliability')).toBeNull()
      expect(screen.queryByTestId('settings-section-dot-usage')).toBeNull()

      // Usage reads the same payload: it states the gap instead of throwing.
      fireEvent.click(screen.getByTestId('settings-section-usage'))
      expect(currentSections()).toEqual(['usage'])
      expect(screen.queryByTestId('stub-MemoryGovernancePanel')).toBeNull()
    })
  }
})
