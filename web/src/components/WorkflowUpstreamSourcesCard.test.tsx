import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import { api, contractApi } from '../api'
import { useWorkflowStore } from '../store'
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
