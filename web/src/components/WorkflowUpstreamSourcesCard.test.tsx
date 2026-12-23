import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import { api, contractApi } from '../api'
import { useWorkflowStore } from '../store'
import { invalidateTags } from '../lib/query-cache'
import { WorkflowSloPanel } from './WorkflowSloPanel'
import { WorkflowUpstreamSourcesCard } from './WorkflowUpstreamSourcesCard'

vi.mock('../api', () => ({
  api: vi.fn(),
  contractApi: vi.fn(),
}))

beforeEach(() => {
  vi.mocked(api).mockReset()
  vi.mocked(contractApi).mockReset()
  useWorkflowStore.setState({
    orgId: 'default',
    currentWorkflowId: 'wf-1',
    currentWorkflowSaved: true,
    toasts: [],
  })
})

describe('<WorkflowUpstreamSourcesCard />', () => {
  it('stays hidden for an unsaved draft without an explicit workflowId', () => {
    useWorkflowStore.setState({ currentWorkflowSaved: false })
    const { container } = render(<WorkflowUpstreamSourcesCard />)
    expect(container.firstChild).toBeNull()
  })

  it('loads current subscriptions + org sources, surfaces removed sources, and saves via dedicated route', async () => {
    vi.mocked(contractApi).mockResolvedValue({
      id: 'ver-1',
      orgId: 'default',
      workflowId: 'wf-1',
      version: 1,
      dagJson: { nodes: [], edges: [] },
      sloJson: null,
      upstreamHealthSources: ['github-prod', 'deleted-source'],
      createdBy: null,
      createdAt: null,
      source: 'editor',
      actor: { kind: 'system', id: null, name: null },
    })
    vi.mocked(api).mockImplementation(async (path: string, opts?: RequestInit) => {
      if (path === '/upstream/sources') {
        return {
          sources: [
            { id: 's1', name: 'github-prod', enabled: true, lastDegraded: false },
            { id: 's2', name: 'billing-probe', enabled: true, lastDegraded: true },
          ],
        }
      }
      if (path === '/workflows/wf-1/upstream-sources' && opts?.method === 'POST') {
        return { upstreamHealthSources: ['github-prod', 'billing-probe'], resumed: true }
      }
      return null
    })

    render(<WorkflowUpstreamSourcesCard />)

    await waitFor(() => {
      expect(screen.getByText('github-prod')).toBeInTheDocument()
    })
    expect(screen.getByText('deleted-source')).toBeInTheDocument()
    expect(screen.getByText('Removed source')).toBeInTheDocument()

    // Uncheck the removed source and check billing-probe.
    fireEvent.click(screen.getByLabelText(/deleted-source/i))
    fireEvent.click(screen.getByLabelText(/billing-probe/i))

    fireEvent.click(screen.getByRole('button', { name: /^Save$/i }))

    await waitFor(() => {
      expect(api).toHaveBeenCalledWith(
        '/workflows/wf-1/upstream-sources',
        expect.objectContaining({
          method: 'POST',
          body: JSON.stringify({ upstreamHealthSources: ['github-prod', 'billing-probe'] }),
        }),
      )
    })
    expect(
      useWorkflowStore.getState().toasts.some((t) => t.message === 'Upstream subscriptions saved and workflow resumed'),
    ).toBe(true)
  })

  const versionWith = (upstreamHealthSources: string[]) => ({ upstreamHealthSources }) as never
  const orgSources = { sources: ['github-prod', 'billing-probe'].map((name) => ({ id: name, name, enabled: true, lastDegraded: false })) }

  it('keeps unsaved choices when another panel saves', async () => {
    vi.mocked(contractApi).mockResolvedValue(versionWith(['github-prod']))
    vi.mocked(api).mockResolvedValue(orgSources)
    render(<WorkflowUpstreamSourcesCard />)

    fireEvent.click(await screen.findByLabelText('billing-probe'))
    act(() => invalidateTags(['workflows']))
    await waitFor(() => expect(contractApi).toHaveBeenCalledTimes(2))
    await act(async () => {})

    expect(screen.getByLabelText('billing-probe')).toBeChecked()
    expect(screen.getByRole('button', { name: 'Save' })).toBeEnabled()
  })

  it('applies unsaved choices over a source someone else added', async () => {
    vi.mocked(contractApi).mockResolvedValueOnce(versionWith(['github-prod'])).mockResolvedValue(versionWith(['github-prod', 'payments']))
    vi.mocked(api).mockResolvedValue({ sources: ['github-prod', 'billing-probe', 'payments'].map((name) => ({ id: name, name, enabled: true, lastDegraded: false })) })
    render(<WorkflowUpstreamSourcesCard />)

    fireEvent.click(await screen.findByLabelText('billing-probe'))
    fireEvent.click(screen.getByLabelText('github-prod'))
    act(() => invalidateTags(['workflows']))
    await waitFor(() => expect(screen.getByLabelText('payments')).toBeChecked())
    fireEvent.click(screen.getByRole('button', { name: 'Save' }))

    await waitFor(() => expect(api).toHaveBeenCalledWith('/workflows/wf-1/upstream-sources', {
      method: 'POST',
      body: JSON.stringify({ upstreamHealthSources: ['payments', 'billing-probe'] }),
    }))
  })

  it('clears a removed source when the organization has none left', async () => {
    vi.mocked(contractApi).mockResolvedValue(versionWith(['deleted-source']))
    vi.mocked(api).mockResolvedValue({ sources: [] })
    render(<WorkflowUpstreamSourcesCard />)

    fireEvent.click(await screen.findByLabelText(/deleted-source/))
    expect(screen.getByLabelText(/deleted-source/)).not.toBeChecked()
    fireEvent.click(screen.getByRole('button', { name: 'Save' }))

    await waitFor(() => expect(api).toHaveBeenCalledWith('/workflows/wf-1/upstream-sources', {
      method: 'POST',
      body: JSON.stringify({ upstreamHealthSources: [] }),
    }))
  })

  it('has nothing to save once a choice is undone', async () => {
    vi.mocked(contractApi).mockResolvedValue(versionWith(['github-prod', 'billing-probe']))
    vi.mocked(api).mockResolvedValue(orgSources)
    render(<WorkflowUpstreamSourcesCard />)

    const first = await screen.findByLabelText('github-prod')
    fireEvent.click(first)
    expect(screen.getByRole('button', { name: 'Save' })).toBeEnabled()
    fireEvent.click(first)
    expect(first).toBeChecked()
    expect(screen.getByRole('button', { name: 'Save' })).toBeDisabled()
  })

  it('offers a retry instead of another workflow\'s list when a load fails', async () => {
    vi.mocked(contractApi).mockResolvedValue(versionWith(['github-prod']))
    vi.mocked(api).mockResolvedValue(orgSources)
    const { rerender } = render(<WorkflowUpstreamSourcesCard workflowId="wf-1" />)
    expect(await screen.findByLabelText('github-prod')).toBeChecked()

    vi.mocked(contractApi).mockRejectedValueOnce(new Error('offline')).mockResolvedValue(versionWith(['billing-probe']))
    rerender(<WorkflowUpstreamSourcesCard workflowId="wf-2" />)
    expect(await screen.findByRole('alert')).toHaveTextContent("Couldn't load upstream subscriptions")
    expect(screen.queryByRole('checkbox')).not.toBeInTheDocument()

    fireEvent.click(screen.getByRole('button', { name: 'Retry' }))
    expect(await screen.findByLabelText('billing-probe')).toBeChecked()
    expect(screen.getByLabelText('github-prod')).not.toBeChecked()
  })

  it('keeps unsaved SLO edits when this card saves', async () => {
    vi.mocked(contractApi).mockResolvedValue({ slo: { slo: { successRatePercent: 90, p95DurationMs: null, windowDays: 7 } } } as never)
    render(<WorkflowSloPanel />)
    const rate = await screen.findByDisplayValue('90')
    fireEvent.change(rate, { target: { value: '95' } })
    act(() => invalidateTags(['workflows']))
    await waitFor(() => expect(contractApi).toHaveBeenCalledTimes(2))
    await act(async () => {})
    expect(rate).toHaveValue(95)
  })

  it('disables checkboxes and hides Save in readOnly mode', async () => {
    vi.mocked(contractApi).mockResolvedValue({
      id: 'ver-1',
      orgId: 'default',
      workflowId: 'wf-1',
      version: 1,
      dagJson: { nodes: [], edges: [] },
      sloJson: null,
      upstreamHealthSources: ['github-prod'],
      createdBy: null,
      createdAt: null,
      source: 'editor',
      actor: { kind: 'system', id: null, name: null },
    })
    vi.mocked(api).mockResolvedValue({
      sources: [{ id: 's1', name: 'github-prod', enabled: true, lastDegraded: false }],
    })

    render(<WorkflowUpstreamSourcesCard readOnly />)

    const checkbox = await screen.findByRole('checkbox')
    expect(checkbox).toBeDisabled()
    expect(screen.queryByRole('button', { name: /^Save$/i })).not.toBeInTheDocument()
  })
})
