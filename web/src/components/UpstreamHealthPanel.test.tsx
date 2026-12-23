import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import { api } from '../api'
import { useWorkflowStore } from '../store'
import { UpstreamHealthPanel } from './UpstreamHealthPanel'

vi.mock('../api', () => ({
  api: vi.fn(),
}))

beforeEach(() => {
  vi.mocked(api).mockReset()
  useWorkflowStore.setState({ orgId: 'default' })
})

describe('<UpstreamHealthPanel />', () => {
  it('renders the empty state when no sources exist', async () => {
    vi.mocked(api).mockImplementation(async (path: string) => {
      if (path === '/upstream/sources') return { sources: [] }
      return null
    })

    render(<UpstreamHealthPanel />)

    await waitFor(() => {
      expect(screen.getByTestId('upstream-health-empty')).toBeInTheDocument()
    })
  })

  it('renders a degraded source with its status chip + provider', async () => {
    vi.mocked(api).mockImplementation(async (path: string) => {
      if (path === '/upstream/sources') {
        return {
          sources: [
            {
              id: 's1',
              name: 'stripe-prod',
              kind: 'statuspage_io',
              url: 'https://status.stripe.com/api/v2/status.json',
              expectedComponents: ['API'],
              checkIntervalSeconds: 60,
              enabled: true,
              lastStatus: 'major_outage',
              lastDegraded: true,
              lastCheckedAt: new Date().toISOString(),
              lastErrorReason: null,
            },
          ],
        }
      }
      return null
    })

    render(<UpstreamHealthPanel />)

    await waitFor(() => {
      expect(screen.getByText('stripe-prod')).toBeInTheDocument()
    })
    expect(screen.getByText('Statuspage.io')).toBeInTheDocument()
    expect(screen.getByText('Major outage')).toBeInTheDocument()
    // The per-source icon-only actions carry accessible names (aria-label), so a
    // screen reader announces them instead of an anonymous "button".
    expect(screen.getByRole('button', { name: 'Check now' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Edit' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Delete' })).toBeInTheDocument()
  })

  it('surfaces the fail-open error reason chip when the last poll could not reach the feed', async () => {
    vi.mocked(api).mockImplementation(async (path: string) => {
      if (path === '/upstream/sources') {
        return {
          sources: [
            {
              id: 's2',
              name: 'github',
              kind: 'http_probe',
              url: 'https://www.githubstatus.com',
              expectedComponents: [],
              checkIntervalSeconds: 120,
              enabled: true,
              lastStatus: null,
              lastDegraded: false,
              lastCheckedAt: new Date().toISOString(),
              lastErrorReason: 'unreachable',
            },
          ],
        }
      }
      return null
    })

    render(<UpstreamHealthPanel />)

    await waitFor(() => {
      expect(screen.getByText('github')).toBeInTheDocument()
    })
    expect(screen.getByText('Feed unreachable')).toBeInTheDocument()
  })

  it('shows components for statuspage, and failureThreshold for http_probe', async () => {
    vi.mocked(api).mockImplementation(async (path: string) => {
      if (path === '/upstream/sources') return { sources: [] }
      return null
    })

    render(<UpstreamHealthPanel />)

    fireEvent.click(await screen.findByRole('button', { name: /Add source/i }))
    expect(screen.getByTestId('upstream-source-form')).toBeInTheDocument()
    expect(screen.getByText('Watched components')).toBeInTheDocument()
    expect(screen.getByPlaceholderText(/\/api\/v2\/summary\.json$/)).toBeInTheDocument()
    expect(screen.queryByLabelText(/Failed probes in a row/i)).not.toBeInTheDocument()

    // Switch to http_probe → components disappear, failureThreshold appears.
    fireEvent.change(screen.getByLabelText('Provider'), { target: { value: 'http_probe' } })
    expect(screen.queryByText('Watched components')).not.toBeInTheDocument()
    expect(screen.getByLabelText(/Failed probes in a row/i)).toBeInTheDocument()
  })

  it('POSTs failureThreshold for http_probe sources and disables Check now for disabled sources', async () => {
    const apiMock = vi.mocked(api)
    apiMock.mockImplementation(async (path: string) => {
      if (path === '/upstream/sources') {
        return {
          sources: [
            {
              id: 's-dis',
              name: 'disabled-probe',
              kind: 'http_probe',
              url: 'https://api.example.test/health',
              expectedComponents: [],
              checkIntervalSeconds: 60,
              failureThreshold: 5,
              consecutiveFailures: 2,
              enabled: false,
              lastStatus: null,
              lastDegraded: false,
              lastCheckedAt: null,
              lastErrorReason: 'http_status',
            },
          ],
        }
      }
      return null
    })

    render(<UpstreamHealthPanel />)
    await waitFor(() => {
      expect(screen.getByText('disabled-probe')).toBeInTheDocument()
    })
    expect(screen.getByText('Non-2xx response')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Check now' })).toBeDisabled()

    fireEvent.click(screen.getByRole('button', { name: /Add source/i }))
    fireEvent.change(screen.getByLabelText('Provider'), { target: { value: 'http_probe' } })
    fireEvent.change(screen.getByLabelText('Name'), { target: { value: 'payments-probe' } })
    fireEvent.change(screen.getByLabelText('Status feed URL'), {
      target: { value: 'https://api.example.test/health' },
    })
    fireEvent.change(screen.getByLabelText(/Failed probes in a row/i), { target: { value: '4' } })

    apiMock.mockClear()
    apiMock.mockResolvedValue({ source: { id: 's2' } })
    fireEvent.click(screen.getByRole('button', { name: /^Save$/i }))

    await waitFor(() => {
      expect(apiMock).toHaveBeenCalledWith(
        '/upstream/sources',
        expect.objectContaining({
          method: 'POST',
          body: expect.stringContaining('"failureThreshold":4'),
        }),
      )
    })
  })

  it('POSTs the new source on save', async () => {
    const apiMock = vi.mocked(api)
    apiMock.mockImplementation(async (path: string) => {
      if (path === '/upstream/sources') return { sources: [] }
      return null
    })

    render(<UpstreamHealthPanel />)
    fireEvent.click(await screen.findByRole('button', { name: /Add source/i }))

    fireEvent.change(screen.getByLabelText('Name'), { target: { value: 'github-prod' } })
    fireEvent.change(screen.getByLabelText(/^Status feed URL/i), {
      target: { value: 'https://www.githubstatus.com/api/v2/summary.json' },
    })

    apiMock.mockClear()
    apiMock.mockResolvedValue({ source: { id: 's1' } })
    fireEvent.click(screen.getByRole('button', { name: /^Save$/i }))

    await waitFor(() => {
      expect(apiMock).toHaveBeenCalledWith(
        '/upstream/sources',
        expect.objectContaining({ method: 'POST' }),
      )
    })
  })
})
