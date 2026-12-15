import { render, screen, waitFor, within } from '@testing-library/react'
import { act } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { api } from '../api'
import { initI18n } from '../i18n'
import { useWorkflowStore } from '../store'
import { ADMIN_ACCESS } from '../test/admin-access'
import { OperationsPage } from './OperationsPage'
import { SettingsDestination, useSettingsSignals } from './SettingsDestination'

vi.mock('../api', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../api')>()
  const transport = vi.fn()
  return {
    ...actual,
    api: transport,
    contractApi: (_operation: string, path: string) => transport(path),
  }
})

const initialState = useWorkflowStore.getState()
const ADMIN = ADMIN_ACCESS
const STORAGE_KEY = 'janusly:operations:section'
const metric = { value: 1, display: '1', severity: 'healthy', rationale: '' }
const metrics = {
  windowDays: 30,
  terminalRuns: 7,
  successRate: metric,
  mttr: metric,
  p95Latency: metric,
  approvalsPending: metric,
  replayRate: metric,
  costThisWindow: {
    ...metric,
    providers: [],
    cache: { inputTokens: 0, readTokens: 0, creationTokens: 0, readSharePercent: null },
  },
}
const degraded = {
  ok: true,
  rateLimiter: {
    healthy: false,
    degradedBuckets: [{ bucket: 'ai', errorCount: 4, firstObservedAt: 'x', lastObservedAt: 'x' }],
  },
}

function stubApi(handlers: Record<string, unknown>) {
  vi.mocked(api).mockImplementation(async (path: string) => {
    if (path in handlers) return handlers[path]
    if (path === '/system/queue') return { waiting: 0, active: 1, oldestWaitingSeconds: null, warnSeconds: 60 }
    return null
  })
}

function requests(path: string): number {
  return vi.mocked(api).mock.calls.filter(([requested]) => requested === path).length
}

function dotted(): Array<string | undefined> {
  return within(screen.getByTestId('settings-section-bar')).getAllByRole('img')
    .map((dot) => dot.closest('button')?.dataset.section)
}

beforeEach(() => {
  initI18n('en')
  window.history.replaceState(null, '', '/#/members')
  window.localStorage.removeItem(STORAGE_KEY)
  vi.mocked(api).mockReset()
  useWorkflowStore.setState({ ...initialState, budgetBlocked: null }, true)
})

afterEach(() => {
  vi.useRealTimers()
  window.history.replaceState(null, '', '/')
})

describe('<SettingsDestination />', () => {
  it('shows the attention dots on a page with its own route, its section filled', async () => {
    useWorkflowStore.setState({
      ...initialState,
      budgetBlocked: { monthlyUsdSpent: 12, monthlyUsdLimit: 10, exceededAt: 'org', policy: 'block' },
    }, true)
    stubApi({
      '/recovery/metrics': { ...metrics, successRate: { ...metric, display: '71.4%', severity: 'unhealthy' } },
      '/health': degraded,
    })

    render(<SettingsDestination tab="members" {...ADMIN}><p data-testid="page" /></SettingsDestination>)

    await waitFor(() => expect(dotted()).toEqual(['ai', 'reliability', 'infrastructure']))
    expect(screen.getByTestId('settings-section-dot-reliability')).toHaveAccessibleName(/71\.4%/)
    expect(screen.getByTestId('settings-section-access')).toHaveAttribute('aria-current', 'page')
    expect(screen.getAllByTestId('settings-section-bar')).toHaveLength(1)
    expect(screen.getByTestId('page')).toBeInTheDocument()
  })

  it('leaves the stored section and the route alone on a page with its own route', async () => {
    stubApi({ '/recovery/metrics': metrics })

    render(<SettingsDestination tab="credentials" {...ADMIN}><p /></SettingsDestination>)

    await waitFor(() => expect(requests('/recovery/metrics')).toBe(1))
    expect(screen.getByTestId('settings-section-integrations')).toHaveAttribute('aria-current', 'page')
    expect(window.localStorage.getItem(STORAGE_KEY)).toBeNull()
    expect(window.location.hash).toBe('#/members')
  })

  it('opens the section the route names when the Settings tab follows one of its pages', async () => {
    stubApi({ '/recovery/metrics': metrics, '/health': degraded })
    const view = render(<SettingsDestination tab="members" {...ADMIN}><p /></SettingsDestination>)
    await waitFor(() => expect(dotted()).toEqual(['infrastructure']))

    window.history.replaceState(null, '', '/#/operations/infrastructure')
    view.rerender(<SettingsDestination tab="operations" {...ADMIN}><OperationsPage {...ADMIN} /></SettingsDestination>)

    expect(screen.getByTestId('settings-section-infrastructure')).toHaveAttribute('aria-current', 'page')
    expect(screen.getAllByTestId('settings-section-bar')).toHaveLength(1)
    // The page reads the signals already loaded: no second request.
    expect(await screen.findByText(/1 bucket/i)).toBeInTheDocument()
    expect(requests('/health')).toBe(1)
    expect(requests('/recovery/metrics')).toBe(1)
  })

  it('polls health once per interval for the whole destination', async () => {
    vi.useFakeTimers()
    stubApi({ '/recovery/metrics': metrics, '/health': degraded })
    window.history.replaceState(null, '', '/#/operations/infrastructure')

    render(<SettingsDestination tab="operations" {...ADMIN}><OperationsPage {...ADMIN} /></SettingsDestination>)
    await act(async () => { await vi.advanceTimersByTimeAsync(0) })
    expect(requests('/health')).toBe(1)

    await act(async () => { await vi.advanceTimersByTimeAsync(20_000) })
    expect(requests('/health')).toBe(2)
    expect(requests('/system/queue')).toBe(2)
  })

  it('reads no admin projection without org.config.write and no metrics without recovery.read', async () => {
    stubApi({ '/health': degraded })

    render(<SettingsDestination tab="members" permissions={['members.read']}><p /></SettingsDestination>)

    await waitFor(() => expect(requests('/health')).toBe(1))
    expect(requests('/recovery/metrics')).toBe(0)
    expect(requests('/system/queue')).toBe(0)
    expect(requests('/system/workers')).toBe(0)
  })

  it('reads no admin projection for a role below admin rank that holds org.config.write', async () => {
    stubApi({ '/recovery/metrics': metrics, '/health': degraded })

    render(<SettingsDestination tab="members" {...ADMIN} roleBase="editor"><p /></SettingsDestination>)

    await waitFor(() => expect(requests('/recovery/metrics')).toBe(1))
    expect(requests('/system/queue')).toBe(0)
    expect(requests('/system/workers')).toBe(0)
  })

  it('reads metrics only with dlq.read, the permission their route requires', async () => {
    stubApi({ '/recovery/metrics': metrics, '/health': degraded })

    const view = render(<SettingsDestination tab="members" roleBase="viewer" permissions={['recovery.read']}><p /></SettingsDestination>)
    await waitFor(() => expect(requests('/health')).toBe(1))
    expect(requests('/recovery/metrics')).toBe(0)

    view.rerender(<SettingsDestination tab="members" roleBase="viewer" permissions={['dlq.read']}><p /></SettingsDestination>)
    await waitFor(() => expect(requests('/recovery/metrics')).toBe(1))
  })

  it('drops the admin health snapshot once admin access is lost', async () => {
    stubApi({ '/recovery/metrics': metrics, '/health': degraded, '/system/workers': { status: 'degraded' } })
    function Fleet() {
      const { workerFleet, queueSignal } = useSettingsSignals()
      return <p data-testid="fleet">{`${workerFleet?.status ?? 'none'} ${queueSignal ? 'queue' : 'no-queue'}`}</p>
    }

    const view = render(<SettingsDestination tab="members" {...ADMIN}><Fleet /></SettingsDestination>)
    await waitFor(() => expect(screen.getByTestId('fleet')).toHaveTextContent('degraded queue'))

    view.rerender(<SettingsDestination tab="members" {...ADMIN} roleBase="editor"><Fleet /></SettingsDestination>)
    await waitFor(() => expect(screen.getByTestId('fleet')).toHaveTextContent('none no-queue'))
  })

  it('waits for the session before reading metrics or admin projections', async () => {
    stubApi({ '/recovery/metrics': metrics, '/health': degraded })

    const view = render(<SettingsDestination tab="members"><p /></SettingsDestination>)

    await waitFor(() => expect(requests('/health')).toBe(1))
    expect(requests('/recovery/metrics')).toBe(0)
    expect(requests('/system/queue')).toBe(0)

    view.rerender(<SettingsDestination tab="members" {...ADMIN}><p /></SettingsDestination>)
    await waitFor(() => expect(requests('/recovery/metrics')).toBe(1))
    await waitFor(() => expect(requests('/system/queue')).toBe(1))
  })
})
