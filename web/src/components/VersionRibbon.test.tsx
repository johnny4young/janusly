import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { api } from '../api'
import type { WorkflowVersionRow } from '../lib/list-contract'
import { useWorkflowStore } from '../store'
import type { WorkflowDefinition } from '../types'
import { PLATFORM_TAG, invalidateTags } from '../lib/query-cache'
import { ConfirmProvider } from './ConfirmDialog'
import { setProposalPreview } from './proposal-preview'
import { setCanvasCompareOpen, useCanvasCompareOwner, useOpenedVersion } from './version-canvas'
import { ribbonChips, VersionRibbon } from './VersionRibbon'
import type { WorkflowProposalResponse } from '../types'

vi.mock('../api', async importOriginal => {
  const actual = await importOriginal<typeof import('../api')>()
  const module = { api: vi.fn() }
  return {
    ...actual,
    ...module,
    contractApi: (_operation: string, path: string, _request: unknown, options?: RequestInit) =>
      options === undefined ? module.api(path) : module.api(path, options),
  }
})

vi.mock('./VersionCanvasCompare', () => ({
  default: ({ pair, history, onClose }: {
    pair: Array<{ version: number }> | null; history: Array<{ version: number }>; onClose: () => void
  }) => (
    <button type="button" data-testid="canvas-compare-stub" onClick={onClose}>
      {pair ? `pair ${pair.map(version => version.version).join(',')}` : `draft ${history.map(version => version.version).join(',')}`}
    </button>
  ),
}))

const initialState = useWorkflowStore.getState()
const WORKFLOW = 'wf_ribbon'

type Row = WorkflowVersionRow & { workflowId: string }

function dag(url: string): WorkflowDefinition {
  return { id: WORKFLOW, name: 'Ribbon', nodes: [{ id: 'fetch', type: 'http', config: { url } }], edges: [] }
}

function row(version: number, source: Row['source'], actor: Row['actor']): Row {
  return { id: `v${version}-id`, version, workflowId: WORKFLOW, createdAt: null, source, actor, dagJson: dag(`https://v${version}.test`) }
}

const ANA = { kind: 'person' as const, id: 'ana', name: 'ana.ruiz@example.com' }
const MARCO = { kind: 'person' as const, id: 'marco', name: 'marco.diaz@example.com' }
const OPS = { kind: 'agent' as const, id: 'agent:ops', name: 'ops-claude' }
const HISTORY = [row(4, 'rollback', MARCO), row(3, 'mcp', OPS), row(2, 'editor', ANA), row(1, 'editor', ANA)]

function serveHistory(rows: Row[] = HISTORY) {
  vi.mocked(api).mockImplementation(async path => {
    const query = new URL(path, 'http://localhost').searchParams
    if (!path.startsWith('/workflows/versions')) throw new Error(`Unexpected API call: ${path}`)
    const exact = query.get('version')
    if (exact) return rows.filter(known => known.version === Number(exact))
    return rows.slice(0, Number(query.get('limit')))
  })
}

function renderRibbon(active = true) {
  return render(<ConfirmProvider><VersionRibbon active={active} /></ConfirmProvider>)
}

const versionReads = () => vi.mocked(api).mock.calls.map(([path]) => String(path)).filter(path => path.startsWith('/workflows/versions'))

const chipLabels = () => screen.getAllByTestId('version-ribbon-chip').map(chip => chip.getAttribute('data-version'))

describe('ribbonChips', () => {
  it('adds an older version held on the canvas and marks the skipped range', () => {
    const chips = ribbonChips([HISTORY[0], HISTORY[1], HISTORY[2]], row(1, 'editor', ANA))
    expect(chips.map(chip => [chip.row.version, chip.gapBefore])).toEqual([[1, false], [2, false], [3, false], [4, false]])
    const gap = ribbonChips([HISTORY[0], HISTORY[1]], row(1, 'editor', ANA))
    expect(gap.map(chip => [chip.row.version, chip.gapBefore])).toEqual([[1, false], [3, true], [4, false]])
  })
})

describe('<VersionRibbon />', () => {
  beforeEach(() => {
    vi.mocked(api).mockReset()
    setProposalPreview(null)
    useCanvasCompareOwner.setState({ owner: null })
    useOpenedVersion.setState({ row: null })
    useWorkflowStore.setState({
      ...initialState,
      session: null,
      userId: 'dev-user',
      orgId: 'default',
      currentWorkflowId: WORKFLOW,
      currentWorkflowSaved: true,
      currentWorkflowVersion: { id: 'v4-id', version: 4 },
      workflowDirty: false,
      toasts: [],
    }, true)
    serveHistory()
  })

  it('names who saved the latest three versions and how, oldest first, and outlines the one on the canvas', async () => {
    renderRibbon()
    await waitFor(() => expect(chipLabels()).toEqual(['2', '3', '4']))
    const [v2, v3, v4] = screen.getAllByTestId('version-ribbon-chip')
    expect(v2).toHaveAccessibleName('v2, saved by ana.ruiz@example.com, editor')
    expect(v3).toHaveTextContent('ops-claude')
    expect(v3).toHaveTextContent('MCP save')
    expect(v4).toHaveTextContent('marco.diaz@example.com')
    expect(v4).toHaveTextContent('rollback')
    expect(v4).toHaveAttribute('aria-current', 'true')
    expect(v2).not.toHaveAttribute('aria-current')
    expect(screen.queryByTestId('version-ribbon-draft')).toBeNull()
  })

  it('stays hidden for a workflow that was never saved', () => {
    useWorkflowStore.setState({ currentWorkflowSaved: false, currentWorkflowVersion: null })
    renderRibbon()
    expect(screen.queryByTestId('version-ribbon')).toBeNull()
    expect(api).not.toHaveBeenCalled()
  })

  it('shows the unsaved draft by the viewer, or by Janusly AI after an applied proposal', async () => {
    useWorkflowStore.setState({ workflowDirty: true })
    renderRibbon()
    const draft = await screen.findByTestId('version-ribbon-draft')
    expect(draft).toHaveTextContent('You')
    expect(draft).toHaveTextContent('not saved')
    act(() => useWorkflowStore.setState({ currentWorkflowSaveSource: 'ai_apply' }))
    expect(screen.getByTestId('version-ribbon-draft')).toHaveTextContent('Janusly AI')
  })

  it('treats a proposal drawn on a clean canvas as an unsaved Janusly AI draft', async () => {
    renderRibbon()
    await screen.findAllByTestId('version-ribbon-chip')
    act(() => setProposalPreview({ proposal: {} } as WorkflowProposalResponse))
    expect(screen.getByTestId('version-ribbon-draft')).toHaveTextContent('Janusly AI')
  })

  it('keeps your own unsaved edits credited to you while a proposal is drawn', async () => {
    useWorkflowStore.setState({ workflowDirty: true })
    renderRibbon()
    await screen.findByTestId('version-ribbon-draft')
    act(() => setProposalPreview({ proposal: {} } as WorkflowProposalResponse))
    expect(screen.getByTestId('version-ribbon-draft')).toHaveTextContent('You')
  })

  it('forgets the opened version when the workflow changes', async () => {
    useOpenedVersion.setState({ row: HISTORY[3] })
    renderRibbon()
    await screen.findAllByTestId('version-ribbon-chip')
    act(() => useWorkflowStore.setState({ currentWorkflowId: 'wf_other' }))
    expect(useOpenedVersion.getState().row).toBeNull()
  })

  it('opens a version on the canvas when its chip is clicked', async () => {
    renderRibbon()
    await waitFor(() => expect(chipLabels()).toEqual(['2', '3', '4']))
    fireEvent.click(screen.getAllByTestId('version-ribbon-chip')[0])
    await waitFor(() => expect(useWorkflowStore.getState().currentWorkflowVersion).toEqual({ id: 'v2-id', version: 2 }))
    expect(screen.getAllByTestId('version-ribbon-chip')[0]).toHaveAttribute('aria-current', 'true')
  })

  it('keeps an older version on the canvas in the ribbon after the skipped range', async () => {
    useWorkflowStore.setState({ currentWorkflowVersion: { id: 'v1-id', version: 1 } })
    serveHistory([row(5, 'editor', ANA), ...HISTORY])
    renderRibbon()
    await waitFor(() => expect(chipLabels()).toEqual(['1', '3', '4', '5']))
    const first = screen.getAllByTestId('version-ribbon-chip')[0]
    expect(first).toHaveAttribute('aria-current', 'true')
    expect(screen.getAllByTestId('version-ribbon-chip')[1].closest('li')).toHaveAttribute('data-gap-before', 'true')
  })

  it('compares any two picked versions on the canvas, older first, and closes back to the ribbon', async () => {
    renderRibbon()
    await waitFor(() => expect(chipLabels()).toEqual(['2', '3', '4']))
    fireEvent.click(screen.getByTestId('version-ribbon-compare'))
    expect(screen.getByTestId('version-ribbon-compare')).toHaveAttribute('aria-pressed', 'true')
    const [v2, , v4] = screen.getAllByTestId('version-ribbon-chip')
    fireEvent.click(v4)
    fireEvent.click(v2)
    expect(v4).toHaveAttribute('aria-pressed', 'true')
    expect(await screen.findByTestId('canvas-compare-stub')).toHaveTextContent('pair 2,4')
    expect(useWorkflowStore.getState().currentWorkflowVersion?.id).toBe('v4-id')
    fireEvent.click(screen.getByTestId('canvas-compare-stub'))
    expect(screen.queryByTestId('canvas-compare-stub')).toBeNull()
    expect(screen.getByTestId('version-ribbon-compare')).toHaveAttribute('aria-pressed', 'false')
    expect(useCanvasCompareOwner.getState().owner).toBeNull()
  })

  it('compares the unsaved draft against a picked version', async () => {
    useWorkflowStore.setState({ workflowDirty: true })
    renderRibbon()
    await waitFor(() => expect(chipLabels()).toEqual(['2', '3', '4']))
    fireEvent.click(screen.getByTestId('version-ribbon-compare'))
    fireEvent.click(screen.getByTestId('version-ribbon-draft'))
    fireEvent.click(screen.getAllByTestId('version-ribbon-chip')[1])
    expect(await screen.findByTestId('canvas-compare-stub')).toHaveTextContent('draft 3')
  })

  it('ends a draft comparison once the draft is saved, so the next edit does not reopen it', async () => {
    useWorkflowStore.setState({ workflowDirty: true })
    renderRibbon()
    await waitFor(() => expect(chipLabels()).toEqual(['2', '3', '4']))
    fireEvent.click(screen.getByTestId('version-ribbon-compare'))
    fireEvent.click(screen.getByTestId('version-ribbon-draft'))
    fireEvent.click(screen.getAllByTestId('version-ribbon-chip')[1])
    await screen.findByTestId('canvas-compare-stub')
    act(() => useWorkflowStore.setState({ workflowDirty: false }))
    expect(screen.queryByTestId('canvas-compare-stub')).toBeNull()
    expect(useCanvasCompareOwner.getState().owner).toBeNull()
    act(() => useWorkflowStore.setState({ workflowDirty: true }))
    expect(screen.queryByTestId('canvas-compare-stub')).toBeNull()
    expect(screen.getByTestId('version-ribbon-compare')).toHaveAttribute('aria-pressed', 'false')
  })

  it('reads an older version on the canvas again when a refresh cancels the first read', async () => {
    useWorkflowStore.setState({ currentWorkflowVersion: { id: 'v1-id', version: 1 } })
    let hold = true
    vi.mocked(api).mockImplementation(async (path, options) => {
      const query = new URL(path, 'http://localhost').searchParams
      const exact = query.get('version')
      if (!exact) return HISTORY.slice(0, Number(query.get('limit')))
      if (!hold) return HISTORY.filter(known => known.version === Number(exact))
      hold = false
      const signal = (options as RequestInit).signal as AbortSignal
      return new Promise((_, reject) => signal.addEventListener('abort', () => reject(new DOMException('Aborted', 'AbortError'))))
    })
    renderRibbon()
    await waitFor(() => expect(versionReads().some(path => path.includes('version=1'))).toBe(true))
    act(() => invalidateTags([PLATFORM_TAG]))
    await waitFor(() => expect(chipLabels()).toEqual(['1', '2', '3', '4']))
  })

  it('leaves compare mode when Version History takes the canvas comparison', async () => {
    renderRibbon()
    await waitFor(() => expect(chipLabels()).toEqual(['2', '3', '4']))
    fireEvent.click(screen.getByTestId('version-ribbon-compare'))
    const chips = screen.getAllByTestId('version-ribbon-chip')
    fireEvent.click(chips[0])
    fireEvent.click(chips[1])
    await screen.findByTestId('canvas-compare-stub')
    act(() => setCanvasCompareOpen('history', true))
    expect(screen.queryByTestId('canvas-compare-stub')).toBeNull()
    expect(screen.getByTestId('version-ribbon-compare')).toHaveAttribute('aria-pressed', 'false')
    expect(screen.getAllByTestId('version-ribbon-chip')[0]).not.toHaveAttribute('aria-pressed')
  })

  it('reads nothing while the canvas is hidden and reads once when it shows', async () => {
    const view = renderRibbon(false)
    act(() => invalidateTags([PLATFORM_TAG]))
    expect(versionReads()).toEqual([])
    view.rerender(<ConfirmProvider><VersionRibbon active /></ConfirmProvider>)
    await waitFor(() => expect(chipLabels()).toEqual(['2', '3', '4']))
    expect(versionReads()).toHaveLength(1)
  })

  it('reuses an older version opened on the canvas instead of reading it again', async () => {
    const [oldest] = HISTORY.slice(-1)
    useOpenedVersion.setState({ row: oldest })
    useWorkflowStore.setState({ currentWorkflowVersion: { id: oldest.id, version: oldest.version } })
    renderRibbon()
    await waitFor(() => expect(chipLabels()).toEqual(['1', '2', '3', '4']))
    expect(versionReads().some(path => path.includes('version=1'))).toBe(false)
  })

  it('waits for the refresh instead of reading a just-saved version on its own', async () => {
    renderRibbon()
    await waitFor(() => expect(chipLabels()).toEqual(['2', '3', '4']))
    act(() => useWorkflowStore.setState({ currentWorkflowVersion: { id: 'v5-id', version: 5 } }))
    expect(versionReads().some(path => path.includes('version=5'))).toBe(false)
  })

  it('offers no comparison with a single saved version and a clean canvas', async () => {
    serveHistory([row(1, 'editor', ANA)])
    useWorkflowStore.setState({ currentWorkflowVersion: { id: 'v1-id', version: 1 } })
    renderRibbon()
    const ribbon = await screen.findByTestId('version-ribbon')
    await waitFor(() => expect(within(ribbon).getAllByTestId('version-ribbon-chip')).toHaveLength(1))
    expect(screen.queryByTestId('version-ribbon-compare')).toBeNull()
  })
})
