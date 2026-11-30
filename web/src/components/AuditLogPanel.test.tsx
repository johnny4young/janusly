import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { api } from '../api'
import { AuditLogPanel } from './AuditLogPanel'
import { openAuditLogFor } from './audit-filter-bus'

vi.mock('../api', () => ({ api: vi.fn() }))

type Row = {
  id: string
  userId: string | null
  action: string
  targetType: string | null
  targetId: string | null
  metadata: unknown
  createdAt: string | null
}

function row(over: Partial<Row> & { id: string; action: string }): Row {
  return {
    userId: 'dev-user',
    targetType: null,
    targetId: null,
    metadata: {},
    createdAt: '2026-06-01T00:00:00.000Z',
    ...over,
  }
}

function mockApi(handler: (url: string) => unknown) {
  vi.mocked(api).mockImplementation(async (url: string) => handler(url))
}

describe('<AuditLogPanel />', () => {
  beforeEach(() => {
    vi.mocked(api).mockReset()
  })

  it('renders audit rows', async () => {
    mockApi(() => ({
      rows: [row({ id: 'a1', action: 'workflow.saved', targetType: 'workflow', targetId: 'wf1' })],
      nextCursor: null,
      hasMore: false,
    }))
    render(<AuditLogPanel />)
    expect(await screen.findByText('workflow.saved')).toBeInTheDocument()
    expect(screen.getByText('workflow:wf1')).toBeInTheDocument()
  })

  it('renders a close reason whole and as text, apart from the JSON preview', async () => {
    const reason = `<img src=x onerror=alert(1)> ${'long '.repeat(40)}`.trim()
    mockApi(() => ({
      rows: [
        row({ id: 'a1', action: 'dlq.resolved', metadata: { reason, source: 'dev' } }),
        row({ id: 'a2', action: 'run.cancelled', metadata: { reason: 'operator' } }),
      ],
      nextCursor: null,
      hasMore: false,
    }))
    const { container } = render(<AuditLogPanel />)
    const shown = await screen.findByTestId('audit-close-reason')
    expect(shown).toHaveTextContent(`Reason: ${reason}`)
    expect(screen.getAllByTestId('audit-close-reason')).toHaveLength(1)
    expect(container.querySelector('img')).toBeNull()
    expect(screen.getByText('{"source":"dev"}')).toBeInTheDocument()
    expect(screen.getByText('{"reason":"operator"}')).toBeInTheDocument()
  })

  it('shows the empty state when no rows match', async () => {
    mockApi(() => ({ rows: [], nextCursor: null, hasMore: false }))
    render(<AuditLogPanel />)
    expect(await screen.findByText(/No audit rows match/i)).toBeInTheDocument()
  })

  it('refetches with ?action= when a filter is applied', async () => {
    const calls: string[] = []
    mockApi((url) => {
      calls.push(url)
      return { rows: [], nextCursor: null, hasMore: false }
    })
    render(<AuditLogPanel />)
    await screen.findByText(/No audit rows match/i)
    fireEvent.change(screen.getByLabelText('Filter by action'), { target: { value: 'org.scim' } })
    fireEvent.click(screen.getByRole('button', { name: 'Filter' }))
    await waitFor(() => expect(calls).toContain('/audit?action=org.scim'))
  })

  it('applies the memory audit preset as an action-prefix filter', async () => {
    const calls: string[] = []
    mockApi((url) => {
      calls.push(url)
      return { rows: [], nextCursor: null, hasMore: false }
    })
    render(<AuditLogPanel />)
    await screen.findByText(/No audit rows match/i)
    fireEvent.click(screen.getByRole('button', { name: 'Memory events' }))
    await waitFor(() => expect(calls).toContain('/audit?action=memory.'))
    expect(screen.getByLabelText('Filter by action')).toHaveValue('memory.')
  })

  it('appends the next page on Load more', async () => {
    mockApi((url) => {
      if (url === '/audit') {
        return { rows: [row({ id: 'a1', action: 'first.action' })], nextCursor: 'cur1', hasMore: true }
      }
      if (url === '/audit?cursor=cur1') {
        return { rows: [row({ id: 'a2', action: 'older.action' })], nextCursor: null, hasMore: false }
      }
      return { rows: [], nextCursor: null, hasMore: false }
    })
    render(<AuditLogPanel />)
    await screen.findByText('first.action')
    fireEvent.click(screen.getByRole('button', { name: 'Load more' }))
    await waitFor(() => expect(screen.getByText('older.action')).toBeInTheDocument())
    // First page stays — the page appends, not replaces.
    expect(screen.getByText('first.action')).toBeInTheDocument()
  })

  it('opens filtered to the actor Agents & access handed over, until the filter is cleared', async () => {
    const calls: string[] = []
    mockApi((url) => {
      calls.push(url)
      return { rows: [], nextCursor: null, hasMore: false }
    })
    openAuditLogFor({ actor: 'agent:c-1', label: 'ops-claude' })
    const { unmount } = render(<AuditLogPanel />)
    expect(await screen.findByTestId('audit-actor-filter')).toHaveTextContent('Actor: ops-claude')
    await waitFor(() => expect(calls).toEqual(['/audit?actor=agent%3Ac-1']))
    fireEvent.click(screen.getByRole('button', { name: 'Show every actor' }))
    await waitFor(() => expect(calls).toContain('/audit'))
    expect(screen.queryByTestId('audit-actor-filter')).not.toBeInTheDocument()
    unmount()

    render(<AuditLogPanel />)
    await screen.findByText(/No audit rows match/i)
    expect(screen.queryByTestId('audit-actor-filter')).not.toBeInTheDocument()
  })
})
