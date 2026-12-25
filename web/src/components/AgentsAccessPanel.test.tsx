import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { api, ApiError } from '../api'
import type { SessionContext } from '../identity-context'
import { useWorkflowStore } from '../store'
import { agentClientState } from './agents-access-model'
import { AgentsAccessPanel, type AgentsAccessPermissions } from './AgentsAccessPanel'
import { takeAuditActorFilter } from './audit-filter-bus'
import { ConfirmProvider } from './ConfirmDialog'

vi.mock('../api', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../api')>()
  const { contractApiOver } = await import('../test/contract-api-mock')
  const api = vi.fn()
  return { ...actual, api, contractApi: contractApiOver(api) }
})

const TOKEN = 'jly_agent_first-secret-token-abcd'
const ROTATED = 'jly_agent_second-secret-token-wxyz'

function client(overrides: Record<string, unknown> = {}) {
  return {
    id: 'c-own', name: 'Claude Code', status: 'active', capabilities: ['read', 'operate'],
    scope: { workflowIds: [], tags: ['billing'] }, rateLimitPerMinute: 120, tokenLast4: 'abcd',
    createdBy: 'me', createdAt: '2026-11-01T10:00:00Z', tokenIssuedAt: '2026-11-01T10:00:00Z',
    expiresAt: '2099-12-01T10:00:00Z', revokedAt: null, lastUsedAt: null,
    gateTools: [] as string[], captureContent: false,
    gateAssignee: null, gateEscalateTo: null, escalateAfterSeconds: null, origin: 'static',
    creatorAccess: { state: 'member', missingPermissions: [] as string[] },
    ...overrides,
  }
}

const PEER = client({ id: 'c-peer', name: 'Peer agent', createdBy: 'peer', tokenLast4: 'pppp', capabilities: ['read'] })

function listPayload(clients = [client(), PEER]) {
  return {
    clients,
    nextCursor: null,
    capabilities: [
      { name: 'read', grantable: true, writes: false, missingPermissions: [] }, { name: 'propose', grantable: true, writes: false, missingPermissions: [] },
      { name: 'test', grantable: true, writes: false, missingPermissions: [] }, { name: 'publish', grantable: true, writes: true, missingPermissions: [] },
      { name: 'operate', grantable: false, writes: true, missingPermissions: ['dlq.replay', 'recovery.write'] },
      { name: 'report', grantable: true, writes: false, missingPermissions: [] },
    ],
    limits: { defaultExpiryDays: 30, maxExpiryDays: 90, defaultRateLimitPerMinute: 120, maxRateLimitPerMinute: 600,
      defaultEscalateAfterSeconds: 60, minEscalateAfterSeconds: 10, maxEscalateAfterSeconds: 270 },
  }
}

function detailPayload(path: string, overrides: Record<string, unknown> = {}) {
  const id = path.split('/').pop()!.split('?')[0]
  return {
    client: client({ id }),
    capabilities: [
      { name: 'read', tools: ['runs.list', 'workflows.get', 'dlq.list'], writeTools: [], missingPermissions: [] },
      { name: 'operate', tools: ['runs.cancel', 'runs.start'], writeTools: ['runs.cancel', 'runs.start'], missingPermissions: [] },
    ],
    recentCalls: [],
    openRequests: [],
    ...overrides,
  }
}

function writeKeys(overrides: Record<string, unknown> = {}) {
  return {
    mcp: {
      server: { on: true }, consent: { key: 'mcp.writeConsent', on: true }, result: 'allowed', operator: null,
      agents: [{ id: 'c-own', name: 'Claude Code', writeTools: ['runs.start'], result: 'allowed' }],
    },
    agent: {
      server: { on: true }, consent: { key: 'ai.agentWriteConsent', on: false }, result: 'blocked_by_consent',
      steps: [
        { workflowId: 'wf-1', workflowName: 'Refunds', nodeId: 'settle', label: 'Settle', approvalOnEveryPath: true, result: 'blocked_by_consent' },
        { workflowId: 'wf-2', workflowName: 'Digest', nodeId: 'a1', label: '', approvalOnEveryPath: false, result: 'blocked_by_consent' },
      ],
    },
    client: {
      server: { on: false, setting: 'JANUSLY_MCP_CLIENT_WRITES_ENABLED' }, consent: { key: 'mcp.clientWriteConsent', on: true },
      result: 'blocked_by_server', tools: [{ connection: 'stripe-prod', tool: 'refunds.create' }],
    },
    approvalRequired: ['stripe.refund'],
    approvalsRequireSecondPerson: false,
    ...overrides,
  }
}

const CONNECTIONS = {
  connections: [{
    id: 'mc-1', orgId: 'org', alias: 'stripe-prod', transport: 'http', command: null, args: null, url: 'https://x', envRefs: {},
    enabled: true, status: 'active', statusReason: null, exposeToAi: true, toolCount: 3, enabledToolCount: 2, shownToAiCount: 1, writeSideCount: 1,
  }],
}

function signIn(roleBase: 'editor' | 'admin' | 'viewer') {
  const context: SessionContext = {
    identity: { userId: 'me', email: 'me@example.com', mode: 'janusly-session', source: 'sso' },
    profile: { name: null, email: 'me@example.com' },
    organizations: [{ id: 'org', name: 'Org', plan: null, role: roleBase, roleBase, permissions: ['agents.read', 'agents.write'],
      usable: true, developmentFallback: false, isOwner: false }],
    invitations: [], currentOrganizationId: 'org', selectionRequired: false, needsOrganization: false,
    truncated: false, invitationsTruncated: false,
  }
  useWorkflowStore.setState({ identityContext: context })
}

type Route = (path: string, init?: RequestInit) => unknown
const BASE: Record<string, Route> = {
  'GET /billing/budget': () => ({ allowed: true, monthlyUsdSpent: 38.2, monthlyUsdLimit: 100, warningPercent: 80, policy: 'warn' }),
  'GET /v1/agent-clients/c-own': (path) => detailPayload(path),
  'GET /v1/agent-clients/c-peer': (path) => detailPayload(path, { client: PEER, capabilities: [{ name: 'read', tools: ['runs.list'], writeTools: [], missingPermissions: [] }] }),
}

function routeApi(routes: Record<string, Route>) {
  const all = { ...BASE, ...routes }
  vi.mocked(api).mockImplementation(async (path: string, init?: RequestInit) => {
    const key = `${init?.method ?? 'GET'} ${path.split('?')[0]}`
    const handler = all[key]
    if (!handler) throw new Error(`unexpected ${key}`)
    return handler(path, init)
  })
}

const AGENT_ONLY: AgentsAccessPermissions = { readClients: true, writeClients: true, readMembers: false, readKeys: false, readConnections: false }
const EVERYTHING: AgentsAccessPermissions = { readClients: true, writeClients: true, readMembers: false, readKeys: true, readConnections: true }

function renderPanel(permissions: Partial<AgentsAccessPermissions> = {}) {
  return render(
    <ConfirmProvider>
      <AgentsAccessPanel permissions={{ ...AGENT_ONLY, ...permissions }} />
    </ConfirmProvider>,
  )
}

const detail = () => screen.getByTestId('agents-access-detail')

describe('<AgentsAccessPanel />', () => {
  beforeEach(() => {
    vi.mocked(api).mockReset()
    signIn('editor')
  })
  afterEach(() => useWorkflowStore.setState({ identityContext: null }))

  it('lists every client by name and posture without any token, and opens the first', async () => {
    routeApi({ 'GET /v1/agent-clients': () => listPayload() })
    renderPanel()

    const own = await screen.findByTestId('agent-client-c-own')
    expect(own).toHaveTextContent('Claude Code')
    expect(own).toHaveTextContent('read + write · no calls yet')
    expect(within(own).getByTestId('agent-client-state-c-own')).toHaveTextContent('Can write')
    expect(within(screen.getByTestId('agent-client-c-peer')).getByTestId('agent-client-state-c-peer')).toHaveTextContent('Read')
    expect(screen.getByTestId('agent-client-open-c-own')).toHaveAttribute('aria-current', 'true')
    const panel = await screen.findByTestId('agent-client-detail-c-own')
    expect(panel).toHaveTextContent('owner You')
    expect(panel).toHaveTextContent('#billing')
    expect(screen.getByTestId('agents-access-ai')).toHaveTextContent('proposes only · $38 of $100 this month')
    expect(document.body.textContent).not.toContain('jly_agent_')
  })

  it('says in words what a client may touch, splitting writes by the write keys', async () => {
    routeApi({ 'GET /v1/agent-clients': () => listPayload(), 'GET /v1/write-keys': () => writeKeys(), 'GET /mcp/connections': () => CONNECTIONS })
    renderPanel(EVERYTHING)

    await waitFor(() => expect(screen.getByTestId('agent-client-state-c-own')).toHaveTextContent('Writes on'))
    const panel = await screen.findByTestId('agent-client-detail-c-own')
    expect(within(panel).getByTestId('agents-touch-read')).toHaveTextContent('workflows, runs, and dead letters')
    const change = within(panel).getByTestId('agents-touch-change')
    // The write keys narrow the ceiling to what the creator still holds, named as a verb with its exact tool behind it.
    const start = within(change).getByTestId('agents-write-verb-startRuns')
    expect(start).toHaveTextContent(/^start runs/)
    expect(start).toHaveAttribute('title', 'runs.start')
    expect(within(change).queryByTestId('agents-write-verb-cancelRuns')).toBeNull()
    expect(change).not.toHaveTextContent('runs.cancel')
    expect(change).toHaveTextContent('only when every key below is on')
    expect(within(panel).getByTestId('agents-touch-not-granted')).toHaveTextContent('Propose, Test, Publish, and Report')
    expect(within(panel).getByTestId('agents-touch-never')).toHaveTextContent('members, credential values')
    expect(within(panel).getByTestId('write-keys-row-mcp')).toHaveTextContent('What Claude Code does')
    expect(within(panel).getByTestId('write-keys-actor-mcp')).toHaveTextContent("In this agent's ceiling")
    expect(vi.mocked(api).mock.calls.filter(([path]) => path === '/v1/write-keys')).toHaveLength(1)
  })

  it('reads a client whose capabilities reach no business write as read-only', async () => {
    routeApi({ 'GET /v1/agent-clients': () => listPayload([client({ capabilities: ['read', 'propose', 'test'] })]) })
    renderPanel()
    const own = await screen.findByTestId('agent-client-c-own')
    expect(own).toHaveTextContent('read-only')
    expect(within(own).getByTestId('agent-client-state-c-own')).toHaveTextContent('Read')
  })

  it('shows the token once with paste-ready MCP setup and drops it on close', async () => {
    const posted: unknown[] = []
    let created = false
    routeApi({
      'GET /v1/agent-clients': () => listPayload(created ? [client({ id: 'c-new', name: 'Codex', capabilities: ['read', 'test'] })] : []),
      'GET /v1/agent-clients/c-new': (path) => detailPayload(path, { client: client({ id: 'c-new', name: 'Codex' }) }),
      'GET /workflows': () => [],
      'POST /v1/agent-clients': (_path, init) => {
        posted.push(JSON.parse(String(init?.body)))
        created = true
        return { client: client({ id: 'c-new', name: 'Codex', capabilities: ['read', 'test'] }), token: TOKEN }
      },
    })
    renderPanel()

    fireEvent.click(await screen.findByTestId('agent-client-new'))
    const dialog = await screen.findByRole('dialog', { name: 'New agent client' })
    expect(within(dialog).getByLabelText(/Operate/)).toBeDisabled()
    expect(within(dialog).getByTestId('agent-client-missing-operate')).toHaveTextContent('Needs dlq.replay, recovery.write')
    expect(within(dialog).getByLabelText(/Read/)).toBeChecked()
    fireEvent.change(within(dialog).getByLabelText(/^Name/), { target: { value: '  Codex  ' } })
    fireEvent.click(within(dialog).getByLabelText(/Test/))
    fireEvent.change(within(dialog).getByLabelText('Tags'), { target: { value: 'billing, , billing, ops' } })
    fireEvent.click(within(dialog).getByTestId('agent-client-create-submit'))

    const tokenDialog = await screen.findByRole('dialog', { name: 'Codex is ready' })
    expect(posted).toEqual([{
      name: 'Codex', capabilities: ['read', 'test'], scope: { workflowIds: [], tags: ['billing', 'ops'] },
      expiresInDays: 30, rateLimitPerMinute: 120, gateTools: [], captureContent: false,
    }])
    expect(within(tokenDialog).getByTestId('agent-token-value')).toHaveValue(TOKEN)
    const url = `${window.location.origin}/mcp`
    expect(tokenDialog.textContent).toContain(`claude mcp add --transport http janusly ${url} --header "Authorization: Bearer ${TOKEN}"`)
    expect(tokenDialog.textContent).toContain(`url = "${url}"`)
    expect(tokenDialog.textContent).toContain(`"Authorization" = "Bearer ${TOKEN}"`)
    await waitFor(() => expect(within(tokenDialog).getByTestId('agent-token-done')).toHaveFocus())

    fireEvent.click(within(tokenDialog).getByTestId('agent-token-done'))
    expect(within(tokenDialog).getByTestId('agent-token-confirm')).toHaveTextContent("You won't see this token again.")
    await waitFor(() => expect(within(tokenDialog).getByTestId('agent-token-keep')).toHaveFocus())
    fireEvent.click(within(tokenDialog).getByTestId('agent-token-keep'))
    expect(within(tokenDialog).getByTestId('agent-token-value')).toHaveValue(TOKEN)
    await waitFor(() => expect(within(tokenDialog).getByTestId('agent-token-done')).toHaveFocus())

    fireEvent.click(within(tokenDialog).getByTestId('agent-token-done'))
    fireEvent.click(within(tokenDialog).getByTestId('agent-token-close'))
    expect(screen.queryByTestId('agent-token-dialog')).not.toBeInTheDocument()
    expect(document.documentElement.outerHTML).not.toContain(TOKEN)
    expect(JSON.stringify(useWorkflowStore.getState())).not.toContain(TOKEN)
    expect(JSON.stringify({ ...window.localStorage })).not.toContain(TOKEN)
    expect(JSON.stringify({ ...window.sessionStorage })).not.toContain(TOKEN)
    await waitFor(() => expect(screen.getByTestId('agent-client-new')).toHaveFocus())
    expect(await screen.findByTestId('agent-client-detail-c-new')).toBeInTheDocument()
  })

  it('keeps the create dialog open and shows the server refusal', async () => {
    routeApi({
      'GET /v1/agent-clients': () => listPayload([]),
      'GET /workflows': () => [],
      'POST /v1/agent-clients': () => {
        throw new ApiError('no', { code: 'capability_exceeds_grant', statusCode: 400 })
      },
    })
    renderPanel()
    fireEvent.click(await screen.findByTestId('agent-client-new'))
    const dialog = await screen.findByRole('dialog', { name: 'New agent client' })
    fireEvent.change(within(dialog).getByLabelText(/^Name/), { target: { value: 'Codex' } })
    fireEvent.click(within(dialog).getByTestId('agent-client-create-submit'))
    expect(await within(dialog).findByRole('alert')).toHaveTextContent("You can't give an agent permissions you don't have")
    expect(screen.queryByTestId('agent-token-dialog')).not.toBeInTheDocument()
  })

  it('offers rotate only to the creator and shows the new token once', async () => {
    const rotated: string[] = []
    routeApi({
      'GET /v1/agent-clients': () => listPayload(),
      'POST /v1/agent-clients/c-own/rotate': (path) => {
        rotated.push(path)
        return { client: client(), token: ROTATED }
      },
    })
    renderPanel()

    fireEvent.click(await screen.findByTestId('agent-client-open-c-peer'))
    await screen.findByTestId('agent-client-detail-c-peer')
    expect(within(detail()).queryByRole('button', { name: /Rotate/ })).not.toBeInTheDocument()
    expect(within(detail()).queryByRole('button', { name: /Revoke/ })).not.toBeInTheDocument()

    fireEvent.click(screen.getByTestId('agent-client-open-c-own'))
    await screen.findByTestId('agent-client-detail-c-own')
    fireEvent.click(within(detail()).getByRole('button', { name: 'Rotate the token for Claude Code' }))
    const confirm = await screen.findByRole('alertdialog')
    expect(confirm).toHaveTextContent('The token ending in abcd stops working right away.')
    fireEvent.click(within(confirm).getByRole('button', { name: 'Rotate' }))

    const tokenDialog = await screen.findByRole('dialog', { name: 'New token for Claude Code' })
    expect(rotated).toEqual(['/v1/agent-clients/c-own/rotate'])
    expect(within(tokenDialog).getByTestId('agent-token-value')).toHaveValue(ROTATED)
    fireEvent.keyDown(window, { key: 'Escape' })
    expect(within(tokenDialog).getByTestId('agent-token-confirm')).toBeInTheDocument()
    fireEvent.click(within(tokenDialog).getByTestId('agent-token-close'))
    await waitFor(() => expect(document.body.textContent).not.toContain(ROTATED))
    await waitFor(() => expect(screen.getByRole('button', { name: 'Rotate the token for Claude Code' })).toHaveFocus())
  })

  it('asks before revoking and lets an admin revoke any client', async () => {
    signIn('admin')
    const revoked: string[] = []
    routeApi({
      'GET /v1/agent-clients': () => listPayload(),
      'POST /v1/agent-clients/c-peer/revoke': (path) => {
        revoked.push(path)
        return { client: { ...PEER, status: 'revoked', revokedAt: '2026-11-07T10:00:00Z' } }
      },
    })
    renderPanel()

    fireEvent.click(await screen.findByTestId('agent-client-open-c-peer'))
    await screen.findByTestId('agent-client-detail-c-peer')
    expect(within(detail()).queryByRole('button', { name: /Rotate/ })).not.toBeInTheDocument()
    fireEvent.click(within(detail()).getByRole('button', { name: 'Revoke Peer agent' }))
    let confirm = await screen.findByRole('alertdialog')
    expect(confirm).toHaveTextContent('The token ending in pppp stops working on its next call, and every agent using it loses Read.')
    await waitFor(() => expect(within(confirm).getByRole('button', { name: 'Cancel' })).toHaveFocus())
    fireEvent.click(within(confirm).getByRole('button', { name: 'Cancel' }))
    await waitFor(() => expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument())
    expect(revoked).toEqual([])

    fireEvent.click(within(detail()).getByRole('button', { name: 'Revoke Peer agent' }))
    confirm = await screen.findByRole('alertdialog')
    await act(async () => {
      fireEvent.click(within(confirm).getByRole('button', { name: 'Revoke' }))
    })
    await waitFor(() => expect(revoked).toEqual(['/v1/agent-clients/c-peer/revoke']))
  })

  it('renders forbidden, error with retry, and empty states', async () => {
    routeApi({ 'GET /v1/agent-clients': () => { throw new ApiError('Forbidden', { statusCode: 403 }) } })
    const { unmount } = renderPanel()
    expect(await screen.findByTestId('agent-clients-forbidden')).toHaveTextContent("You can't see agent clients")
    expect(screen.getByTestId('agents-access-ai-detail')).toBeInTheDocument()
    unmount()

    let calls = 0
    routeApi({
      'GET /v1/agent-clients': () => {
        calls += 1
        if (calls === 1) throw new ApiError('boom', { statusCode: 500 })
        return listPayload([])
      },
    })
    renderPanel({ writeClients: false })
    expect(await screen.findByRole('alert')).toHaveTextContent('boom')
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }))
    expect(await screen.findByTestId('agent-clients-empty')).toHaveTextContent('No agent clients')
    expect(screen.queryByTestId('agent-client-new')).not.toBeInTheDocument()
  })

  it.each([
    ['active', {}, 'Can write'],
    ['expiring', { expiresAt: new Date(Date.now() + 2 * 86_400_000).toISOString() }, 'Expires soon'],
    ['expired', { status: 'expired' }, 'Expired'],
    ['revoked', { status: 'revoked', revokedAt: '2026-11-02T10:00:00Z' }, 'Revoked'],
    ['removed', { creatorAccess: { state: 'removed', missingPermissions: [] } }, 'No owner'],
    ['reduced', { creatorAccess: { state: 'reduced', missingPermissions: ['workflows.write'] } }, 'Reduced permissions'],
  ] as const)('shows the %s state on the roster badge', async (state, overrides, label) => {
    expect(agentClientState(client(overrides) as never)).toBe(state)
    routeApi({ 'GET /v1/agent-clients': () => listPayload([client(overrides)]) })
    renderPanel()
    const row = await screen.findByTestId('agent-client-c-own')
    const pill = within(row).getByTestId('agent-client-state-c-own')
    expect(pill).toHaveTextContent(label)
    if (state !== 'active') expect(pill.querySelector('svg')).not.toBeNull()
    expect(row.getAttribute('data-dimmed') === 'true').toBe(state === 'expired' || state === 'revoked')
    await screen.findByTestId('agent-client-detail-c-own')
    if (state === 'expired' || state === 'revoked') {
      expect(within(detail()).queryByRole('button', { name: /Rotate/ })).not.toBeInTheDocument()
    }
  })

  it('names what the creator lost and the open publish requests', async () => {
    const reduced = client({ creatorAccess: { state: 'reduced', missingPermissions: ['workflows.write'] } })
    routeApi({
      'GET /v1/agent-clients': () => listPayload([reduced]),
      'GET /v1/agent-clients/c-own': (path) => detailPayload(path, {
        client: reduced,
        capabilities: [
          { name: 'read', tools: ['runs.list', 'workflows.get'], writeTools: [], missingPermissions: [] },
          { name: 'propose', tools: ['drafts.save'], writeTools: [], missingPermissions: ['workflows.write'] },
        ],
        openRequests: [{ id: 'pub-1', workflowId: 'wf-invoices', reasons: ['writes'], createdAt: '2026-11-07T08:00:00Z', expiresAt: '2026-11-08T08:00:00Z' }],
      }),
    })
    renderPanel()
    const panel = await screen.findByTestId('agent-client-detail-c-own')
    expect(await within(panel).findByTestId('agent-client-lost-propose')).toHaveTextContent('Creator lost workflows.write')
    expect(panel).toHaveTextContent('wf-invoices')
    expect(panel).toHaveTextContent('Reduced permissions')
  })

  it('refreshes the open detail after a change to the clients', async () => {
    let tools = ['runs.list']
    routeApi({
      'GET /v1/agent-clients': () => listPayload([client()]),
      'GET /v1/agent-clients/c-own': (path) => detailPayload(path, { capabilities: [{ name: 'operate', tools, writeTools: tools, missingPermissions: [] }] }),
    })
    renderPanel()
    await screen.findByTestId('agent-client-detail-c-own')
    expect(await screen.findByTestId('agents-touch-change')).toHaveTextContent('runs.list')
    tools = ['runs.cancel']
    act(() => useWorkflowStore.getState().bumpPlatformVersion(['agent-clients']))
    await waitFor(() => expect(screen.getByTestId('agents-touch-change')).toHaveTextContent('runs.cancel'))
  })

  it('drops a page that arrives after a refresh replaced the list', async () => {
    let lists = 0
    let releasePage: (value: unknown) => void = () => {}
    routeApi({
      'GET /v1/agent-clients': (path) => {
        if (path.includes('cursor=')) return new Promise((resolve) => { releasePage = resolve })
        lists += 1
        return lists === 1
          ? { ...listPayload([client()]), nextCursor: 'page-2' }
          : { ...listPayload([client({ status: 'revoked', revokedAt: '2026-11-07T10:00:00Z' })]), nextCursor: 'page-2b' }
      },
    })
    renderPanel()
    await screen.findByTestId('agent-client-c-own')
    fireEvent.click(screen.getByRole('button', { name: 'Show more' }))
    act(() => useWorkflowStore.getState().bumpPlatformVersion(['agent-clients']))
    await waitFor(() => expect(screen.getByTestId('agent-client-c-own')).toHaveAttribute('data-dimmed', 'true'))

    await act(async () => releasePage({ ...listPayload([client({ id: 'c-stale', name: 'Stale page' })]), nextCursor: null }))
    expect(screen.getByTestId('agent-client-c-own')).toHaveAttribute('data-dimmed', 'true')
    expect(screen.queryByTestId('agent-client-c-stale')).not.toBeInTheDocument()
  })

  it('keeps paging until the server has no next page', async () => {
    routeApi({
      'GET /v1/agent-clients': (path) => {
        if (path.includes('cursor=page-2')) return { ...listPayload([client({ id: 'c-2', name: 'Second' })]), nextCursor: 'page-3' }
        if (path.includes('cursor=page-3')) return { ...listPayload([client({ id: 'c-3', name: 'Third' })]), nextCursor: null }
        return { ...listPayload([client()]), nextCursor: 'page-2' }
      },
    })
    renderPanel()
    await screen.findByTestId('agent-client-c-own')
    fireEvent.click(screen.getByRole('button', { name: 'Show more' }))
    await screen.findByTestId('agent-client-c-2')
    fireEvent.click(screen.getByRole('button', { name: 'Show more' }))
    await screen.findByTestId('agent-client-c-3')
    expect(screen.getByTestId('agent-client-c-2')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Show more' })).not.toBeInTheDocument()
  })

  it('drops later pages when a change re-reads the first, so no row stays stale', async () => {
    let second = client({ id: 'c-2', name: 'Second' })
    routeApi({
      'GET /v1/agent-clients': (path) => path.includes('cursor=page-2')
        ? { ...listPayload([second]), nextCursor: null }
        : { ...listPayload([client()]), nextCursor: 'page-2' },
    })
    renderPanel()
    await screen.findByTestId('agent-client-c-own')
    fireEvent.click(screen.getByRole('button', { name: 'Show more' }))
    await screen.findByTestId('agent-client-c-2')
    second = client({ id: 'c-2', name: 'Second', status: 'revoked', revokedAt: '2026-11-07T10:00:00Z' })
    act(() => useWorkflowStore.getState().bumpPlatformVersion(['agent-clients']))
    await waitFor(() => expect(screen.queryByTestId('agent-client-c-2')).not.toBeInTheDocument())
    fireEvent.click(screen.getByRole('button', { name: 'Show more' }))
    expect(await screen.findByTestId('agent-client-c-2')).toHaveAttribute('data-dimmed', 'true')
  })

  it('shows a revoked client changing nothing, whatever its ceiling says', async () => {
    const revoked = client({ status: 'revoked', revokedAt: '2026-11-07T10:00:00Z' })
    routeApi({
      'GET /v1/agent-clients': () => listPayload([revoked]),
      'GET /v1/agent-clients/c-own': (path) => detailPayload(path, { client: revoked }),
      'GET /v1/write-keys': () => writeKeys({ mcp: { ...writeKeys().mcp, server: { on: false, setting: 'JANUSLY_MCP_WRITES_ENABLED' }, result: 'blocked_by_server', agents: [] } }),
      'GET /mcp/connections': () => CONNECTIONS,
    })
    renderPanel(EVERYTHING)
    const panel = await screen.findByTestId('agent-client-detail-c-own')
    expect(await within(panel).findByTestId('agents-touch-change')).toHaveTextContent('nothing')
    expect(await within(panel).findByTestId('write-keys-result-mcp')).toHaveTextContent('Blocked by server')
  })

  it("shows a creator who cannot read the audit trail their client's latest calls", async () => {
    routeApi({
      'GET /v1/agent-clients': () => listPayload([client()]),
      'GET /v1/agent-clients/c-own': (path) => detailPayload(path, {
        recentCalls: [{ tool: 'runs.start', allowed: false, at: '2026-11-07T10:00:00Z' }, { tool: 'runs.list', allowed: true, at: null }],
      }),
    })
    renderPanel()
    const calls = await screen.findByTestId('agent-client-calls-c-own')
    expect(calls).toHaveTextContent('runs.startDenied')
    expect(calls).toHaveTextContent('runs.listAllowed')
    expect(screen.queryByTestId('agents-activity')).not.toBeInTheDocument()
  })

  it('lists no write tool for a connection that is off, and none shown to the AI', async () => {
    routeApi({
      'GET /v1/agent-clients': () => listPayload([]),
      'GET /v1/write-keys': () => writeKeys(),
      'GET /mcp/connections': () => ({ connections: [{ ...CONNECTIONS.connections[0], enabled: false, status: 'disabled' }] }),
      'GET /mcp/connections/stripe-prod/tools': () => ({ tools: [
        { id: 't1', connectionId: 'mc-1', name: 'charges.list', description: null, inputSchema: null, writeSide: false, enabled: true, exposeToAi: true },
        { id: 't2', connectionId: 'mc-1', name: 'refunds.create', description: null, inputSchema: null, writeSide: true, enabled: true, exposeToAi: false },
      ] }),
    })
    renderPanel(EVERYTHING)
    fireEvent.click(within(await screen.findByTestId('agents-access-connection-mc-1')).getByRole('button'))
    const server = await screen.findByTestId('agents-access-connection-detail-mc-1')
    expect(await within(server).findByTestId('agents-touch-shown')).toHaveTextContent('nothing')
    expect(within(server).getByTestId('agents-touch-change')).toHaveTextContent('nothing')
  })

  it('blocks creating when the person cannot grant read, which every client gets', async () => {
    const payload = listPayload([])
    payload.capabilities = payload.capabilities.map((capability) => capability.name === 'read'
      ? { ...capability, grantable: false, missingPermissions: ['recovery.read'] }
      : capability)
    routeApi({ 'GET /v1/agent-clients': () => payload, 'GET /workflows': () => [] })
    renderPanel()
    fireEvent.click(await screen.findByTestId('agent-client-new'))
    const dialog = await screen.findByRole('dialog', { name: 'New agent client' })
    fireEvent.change(within(dialog).getByLabelText(/^Name/), { target: { value: 'Codex' } })
    expect(within(dialog).getByTestId('agent-client-missing-read')).toHaveTextContent('Needs recovery.read')
    expect(within(dialog).getByTestId('agent-client-create-submit')).toBeDisabled()
  })

  it('offers no writes to a viewer-ranked role even with agents.write', async () => {
    signIn('viewer')
    routeApi({ 'GET /v1/agent-clients': () => listPayload() })
    renderPanel()
    await screen.findByTestId('agent-client-detail-c-own')
    expect(within(detail()).queryByRole('button', { name: /Rotate|Revoke/ })).not.toBeInTheDocument()
    expect(screen.queryByTestId('agent-client-new')).not.toBeInTheDocument()
  })

  it('asks for held tools and their input only for a client that reports', async () => {
    const posted: Record<string, unknown>[] = []
    routeApi({
      'GET /v1/agent-clients': () => listPayload([]),
      'GET /v1/agent-clients/c-new': (path) => detailPayload(path),
      'GET /workflows': () => [],
      'POST /v1/agent-clients': (_path, init) => {
        posted.push(JSON.parse(String(init?.body)))
        return { client: client({ id: 'c-new', name: 'Hooks' }), token: TOKEN }
      },
    })
    renderPanel()
    fireEvent.click(await screen.findByTestId('agent-client-new'))
    const dialog = await screen.findByRole('dialog', { name: 'New agent client' })
    expect(within(dialog).queryByTestId('agent-client-report-options')).not.toBeInTheDocument()
    fireEvent.change(within(dialog).getByLabelText(/^Name/), { target: { value: 'Hooks' } })
    fireEvent.click(within(dialog).getByLabelText(/^Report/))
    const options = within(dialog).getByTestId('agent-client-report-options')
    const capture = within(options).getByLabelText("Show the held call's input to whoever decides")
    expect(capture).toBeDisabled()
    fireEvent.change(within(options).getByLabelText('Tools held for a person'), { target: { value: 'Bash, mcp__github__*' } })
    expect(capture).toBeEnabled()
    fireEvent.click(capture)
    fireEvent.click(within(dialog).getByTestId('agent-client-create-submit'))
    await waitFor(() => expect(posted).toHaveLength(1))
    expect(posted[0]).toMatchObject({ capabilities: ['read', 'report'], gateTools: ['Bash', 'mcp__github__*'], captureContent: true })
  })

  it('assigns held tools to a member and escalates to another one', async () => {
    const posted: Record<string, unknown>[] = []
    const assignment = { gateTools: ['Bash'], gateAssignee: 'u-ana', gateEscalateTo: 'u-ben', escalateAfterSeconds: 90 }
    const created = client({ id: 'c-new', name: 'Hooks', ...assignment })
    routeApi({
      'GET /v1/agent-clients': () => listPayload(posted.length > 0 ? [created] : []),
      'GET /v1/agent-clients/c-new': (path) => detailPayload(path, { client: created }),
      'GET /workflows': () => [],
      'GET /members': () => [
        { userId: 'u-ana', email: 'ana@example.com', role: 'editor' }, { userId: 'u-ben', email: 'ben@example.com', role: 'admin' },
        { userId: 'u-vic', email: 'vic@example.com', role: 'viewer' }, { userId: 42 },
      ],
      'POST /v1/agent-clients': (_path, init) => {
        posted.push(JSON.parse(String(init?.body)))
        return { client: created, token: TOKEN }
      },
    })
    renderPanel({ readMembers: true })
    fireEvent.click(await screen.findByTestId('agent-client-new'))
    const dialog = await screen.findByRole('dialog', { name: 'New agent client' })
    fireEvent.change(within(dialog).getByLabelText(/^Name/), { target: { value: 'Hooks' } })
    fireEvent.click(within(dialog).getByLabelText(/^Report/))
    // Nothing is held yet, so there is nobody to assign.
    expect(within(dialog).queryByLabelText('Assign to')).not.toBeInTheDocument()
    fireEvent.change(within(dialog).getByLabelText('Tools held for a person'), { target: { value: 'Bash' } })
    const assignee = await within(dialog).findByLabelText('Assign to')
    expect(within(assignee).getAllByRole('option').map((option) => option.textContent)).toEqual(['Anyone who can decide', 'ana@example.com', 'ben@example.com'])
    expect(within(dialog).queryByLabelText('If unanswered, escalate to')).not.toBeInTheDocument()
    fireEvent.change(assignee, { target: { value: 'u-ana' } })
    const second = within(dialog).getByLabelText('If unanswered, escalate to')
    expect(within(second).queryByRole('option', { name: 'ana@example.com' })).not.toBeInTheDocument()
    fireEvent.change(second, { target: { value: 'u-ben' } })
    const delay = within(dialog).getByLabelText('Escalate after (seconds)')
    expect(delay).toHaveValue(60)
    fireEvent.change(delay, { target: { value: '271' } })
    expect(within(dialog).getByTestId('agent-client-create-submit')).toBeDisabled()
    expect(within(dialog).getByText('Enter a whole number from 10 to 270.')).toBeVisible()
    fireEvent.change(delay, { target: { value: '90' } })
    fireEvent.click(within(dialog).getByTestId('agent-client-create-submit'))
    await waitFor(() => expect(posted).toHaveLength(1))
    expect(posted[0]).toMatchObject(assignment)
    expect(await screen.findByTestId('agent-client-gates-c-new')).toHaveTextContent(
      'Held for a person: Bash · assigned to ana@example.com · escalates to ben@example.com after 90 s')
  })

  it('never offers to rotate a client connected with OAuth', async () => {
    signIn('admin')
    routeApi({ 'GET /v1/agent-clients': () => listPayload([client({ origin: 'oauth' })]) })
    renderPanel()
    const panel = await screen.findByTestId('agent-client-detail-c-own')
    expect(panel).toHaveTextContent('OAuth agent client')
    expect(panel).not.toHaveTextContent('…abcd')
    expect(within(panel).queryByRole('button', { name: /Rotate/ })).not.toBeInTheDocument()
    fireEvent.click(within(panel).getByRole('button', { name: 'Revoke Claude Code' }))
    expect(await screen.findByRole('alertdialog')).toHaveTextContent('Its OAuth connection stops working on its next call')
  })

  it('shows an admin what an agent did in the last 24 hours and opens the trail filtered to it', async () => {
    signIn('admin')
    const reads: string[] = []
    routeApi({
      'GET /v1/agent-clients': () => listPayload([client()]),
      'GET /v1/write-keys': () => writeKeys(),
      'GET /mcp/connections': () => CONNECTIONS,
      'GET /workflows': () => [{
        id: 'wf-1', name: 'Customer refunds', orgId: 'org', bufferedTriggerCount: 0, createdAt: null, createdBy: null, currentVersion: 1,
        deletedAt: null, folder: null, lastRunAt: null, lastRunStatus: null, openFailureCount: 0, pausedReason: null,
        productionVersion: 1, rollout: null, runCount: 0, status: 'active', tags: [],
      }],
      'GET /v1/audit/activity': (path) => {
        reads.push(path)
        return { actor: 'agent:c-own', since: '2026-11-29T10:00:00.000Z', until: '2026-11-30T10:00:00.000Z', calls: 412, writes: 9, refused: 3 }
      },
      'GET /v1/audit': (path) => {
        reads.push(path)
        return {
          rows: [
            { id: 'a1', orgId: 'org', userId: 'agent:c-own', action: 'mcp.tool.invoked', targetType: 'mcp_tool', targetId: 'runs.status',
              createdAt: '2026-11-30T10:04:00Z', metadata: { allowed: true, write: false, transport: 'stdio', subject: { workflowId: 'wf-1', runId: '7f3a19c2aaaa' } } },
            { id: 'a2', orgId: 'org', userId: 'agent:c-own', action: 'mcp.tool.invoked', targetType: 'mcp_tool', targetId: 'runs.start',
              createdAt: '2026-11-30T09:12:00Z', metadata: { allowed: false, write: true, phase: 'rate_limit' } },
            { id: 'a3', orgId: 'org', userId: 'agent:c-own', action: 'mcp.tool.invoked', targetType: 'mcp_tool', targetId: 'workflows.pause',
              createdAt: new Date(Date.now() - 20 * 60 * 60 * 1000 - 5 * 60 * 60 * 1000).toISOString(), metadata: { allowed: false, write: true, refusedBy: { result: 'blocked_by_consent', key: 'mcp.writeConsent' } } },
          ],
          nextCursor: null,
          hasMore: false,
        }
      },
    })
    renderPanel(EVERYTHING)

    const activity = await screen.findByTestId('agents-activity')
    expect(await within(activity).findByTestId('agents-activity-counts')).toHaveTextContent('412 calls · 9 writes · 3 refused')
    const rows = within(activity).getAllByTestId('agents-activity-row')
    await waitFor(() => expect(rows[0]).toHaveTextContent('Customer refunds · run 7f3a19c2'))
    expect(rows[0]).toHaveAttribute('data-outcome', 'read')
    expect(rows[1]).toHaveTextContent('rate limit reached')
    expect(rows[2]).toHaveTextContent('Blocked by consent · mcp.writeConsent')
    // A call from an earlier day names its day.
    expect(within(rows[2]).getByRole('time').textContent).toMatch(/[A-Z][a-z]{2} \d{1,2}/)
    // The activity card reports the transport from an effect, after its rows are on screen.
    await waitFor(() => expect(screen.getByTestId('agent-client-detail-c-own')).toHaveTextContent('MCP agent client · stdio'))
    const trail = new URL(reads.find((path) => path.startsWith('/v1/audit?'))!, 'http://x').searchParams
    expect(trail.get('actor')).toBe('agent:c-own')
    expect(trail.get('action')).toBe('mcp.tool.invoked')
    expect(trail.get('limit')).toBe('5')

    fireEvent.click(within(activity).getByTestId('agents-activity-audit'))
    expect(takeAuditActorFilter()).toEqual({ actor: 'agent:c-own', label: 'Claude Code' })
    expect(window.location.hash).toBe('#/operations/organization')
  })

  it('hides the activity from people who are not admins', async () => {
    routeApi({ 'GET /v1/agent-clients': () => listPayload([client()]), 'GET /v1/write-keys': () => writeKeys(), 'GET /mcp/connections': () => CONNECTIONS })
    renderPanel(EVERYTHING)
    await screen.findByTestId('agent-client-detail-c-own')
    expect(screen.queryByTestId('agents-activity')).not.toBeInTheDocument()
    expect(vi.mocked(api).mock.calls.some(([path]) => String(path).startsWith('/v1/audit'))).toBe(false)
  })

  it('lists Janusly AI, agent steps and outbound servers, each with its own detail', async () => {
    routeApi({
      'GET /v1/agent-clients': () => listPayload([]),
      'GET /v1/write-keys': () => writeKeys(),
      'GET /mcp/connections': () => CONNECTIONS,
      'GET /mcp/connections/stripe-prod/tools': () => ({ tools: [
        { id: 't1', connectionId: 'mc-1', name: 'charges.list', description: null, inputSchema: null, writeSide: false, enabled: true, exposeToAi: true },
        { id: 't2', connectionId: 'mc-1', name: 'refunds.create', description: null, inputSchema: null, writeSide: true, enabled: true, exposeToAi: false },
        { id: 't3', connectionId: 'mc-1', name: 'disputes.list', description: null, inputSchema: null, writeSide: false, enabled: false, exposeToAi: true },
      ] }),
    })
    renderPanel(EVERYTHING)

    expect(await screen.findByTestId('agents-access-ai-detail')).toHaveTextContent('Janusly AI')
    expect(screen.getByTestId('agents-ai-budget-meter')).toBeInTheDocument()

    const steps = await screen.findByTestId('agents-access-steps')
    expect(steps).toHaveTextContent('2 steps ask for writes')
    expect(steps).toHaveTextContent('in 2 workflows · Blocked by consent')
    expect(steps).toHaveTextContent('2 blocked')
    fireEvent.click(within(steps).getByRole('button'))
    const stepsDetail = await screen.findByTestId('agents-access-steps-detail')
    expect(within(stepsDetail).getByTestId('agents-step-wf-1-settle')).toHaveTextContent('Refunds › Settle')
    expect(within(stepsDetail).getByTestId('agents-step-wf-2-a1')).toHaveTextContent('Digest › a1')
    expect(within(stepsDetail).getByTestId('write-keys-row-agent')).toHaveAttribute('data-focused', 'true')

    const outbound = screen.getByTestId('agents-access-connection-mc-1')
    expect(outbound).toHaveTextContent('http · 3 tools · 1 shown to AI · 1 write-side')
    expect(outbound).toHaveTextContent('Healthy')
    fireEvent.click(within(outbound).getByRole('button'))
    const server = await screen.findByTestId('agents-access-connection-detail-mc-1')
    expect(await within(server).findByTestId('agents-touch-shown')).toHaveTextContent('charges.list')
    expect(within(server).getByTestId('agents-touch-change')).toHaveTextContent('refunds.create')
    expect(within(server).getByTestId('agents-touch-off')).toHaveTextContent('disputes.list')
    expect(within(server).getByTestId('write-keys-row-client')).toHaveTextContent('Tools on stripe-prod')
    expect(within(server).getByTestId('write-keys-result-client')).toHaveTextContent('Blocked by server')
  })
})
