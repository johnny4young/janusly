import { fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import { api, ApiError } from '../api'
import { initI18n } from '../i18n'
import type { SessionContext } from '../identity-context'
import type { ApiResponse } from '../lib/api-types.generated'
import { useWorkflowStore } from '../store'
import { useWriteKeys, WriteKeysPanel, type WriteKeysFocus } from './WriteKeysPanel'

vi.mock('../api', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../api')>()
  const { contractApiOver } = await import('../test/contract-api-mock')
  const api = vi.fn()
  return { ...actual, api, contractApi: contractApiOver(api) }
})

type WriteKeys = ApiResponse<'GET /write-keys'>

function keys(overrides: Partial<WriteKeys> = {}): WriteKeys {
  return {
    mcp: {
      server: { on: true }, consent: { key: 'mcp.writeConsent', on: true }, result: 'allowed',
      agents: [
        { id: 'a1', name: 'ops-claude', writeTools: ['runs.start', 'runs.cancel'], result: 'allowed' },
        { id: 'a2', name: 'support-bot', writeTools: [], result: 'blocked_by_ceiling' },
      ],
      operator: null,
    },
    agent: {
      server: { on: true }, consent: { key: 'ai.agentWriteConsent', on: false }, result: 'blocked_by_consent',
      steps: [{ workflowId: 'w1', workflowName: 'Customer refunds', nodeId: 'settle', label: 'Settle', approvalOnEveryPath: true, result: 'blocked_by_consent' }],
    },
    client: {
      server: { on: false, setting: 'JANUSLY_MCP_CLIENT_WRITES_ENABLED' }, consent: { key: 'mcp.clientWriteConsent', on: true },
      result: 'blocked_by_server',
      tools: [{ connection: 'stripe-prod', tool: 'refund' }, { connection: 'stripe-prod', tool: 'void' }],
    },
    approvalRequired: ['email.send', 'http.request'],
    approvalsRequireSecondPerson: false,
    ...overrides,
  }
}

function signIn(permissions: string[], roleBase: 'viewer' | 'editor' | 'admin' = 'admin') {
  useWorkflowStore.setState({
    identityContext: {
      currentOrganizationId: 'org-1',
      organizations: [{ id: 'org-1', name: 'Org', plan: null, role: roleBase, roleBase, permissions, usable: true, developmentFallback: false, isOwner: false }],
    } as unknown as SessionContext,
  })
}

type Route = (init?: RequestInit) => unknown
function routeApi(routes: Record<string, Route>) {
  vi.mocked(api).mockImplementation(async (path: string, init?: RequestInit) => {
    const handler = routes[`${init?.method ?? 'GET'} ${path.split('?')[0]}`]
    if (!handler) throw new Error(`unexpected ${init?.method ?? 'GET'} ${path}`)
    return handler(init)
  })
}

/** The panel reads nothing itself: the screen reads the keys once and hands them down. */
function Keys({ focus }: { focus?: WriteKeysFocus }) {
  return <WriteKeysPanel keys={useWriteKeys(true)} focus={focus} />
}

const body = (init?: RequestInit) => JSON.parse(String(init?.body)) as Record<string, unknown>
const row = (kind: string) => screen.findByTestId(`write-keys-row-${kind}`)

beforeEach(() => {
  initI18n('en')
  vi.mocked(api).mockReset()
  signIn(['org.config.write'])
})

describe('<WriteKeysPanel />', () => {
  it('shows every key of each kind of write, who holds a missing one, and the result', async () => {
    routeApi({ 'GET /v1/write-keys': () => keys() })
    render(<Keys />)

    const mcp = await row('mcp')
    expect(within(mcp).getByTestId('write-keys-server-mcp')).toHaveTextContent('Writes enabled')
    expect(within(mcp).getByTestId('write-keys-actor-mcp')).toHaveTextContent('1 agent may write')
    expect(within(mcp).getByTestId('write-keys-actor-mcp')).toHaveTextContent('ops-claude · 2 write tools')
    expect(within(mcp).getByTestId('write-keys-result-mcp')).toHaveTextContent('Allowed')

    const agent = await row('agent')
    expect(within(agent).getByTestId('write-keys-consent-agent')).not.toBeChecked()
    expect(within(agent).getByText('Agent write consent is off')).toBeInTheDocument()
    expect(within(agent).getByTestId('write-keys-actor-agent')).toHaveTextContent('Customer refunds › Settle')
    expect(within(agent).getByTestId('write-keys-result-agent')).toHaveTextContent('Blocked by consent')

    const client = await row('client')
    expect(within(client).getByTestId('write-keys-server-client')).toHaveTextContent('Client writes are off')
    expect(within(client).getByTestId('write-keys-server-client')).toHaveTextContent('Ask the server operator · JANUSLY_MCP_CLIENT_WRITES_ENABLED')
    expect(within(client).getByTestId('write-keys-actor-client')).toHaveTextContent('2 tools marked write-sidestripe-prod')
    expect(within(client).getByTestId('write-keys-result-client')).toHaveTextContent('Blocked by server')

    // An operator switch that is on is never named.
    expect(screen.queryByText(/JANUSLY_MCP_WRITES_ENABLED|JANUSLY_AGENT_WRITES_ENABLED/)).toBeNull()
    expect(screen.getAllByRole('columnheader').map(cell => cell.textContent))
      .toEqual(['Kind of write', 'Server operator', 'Your organization', 'This agent or workflow', 'Result'])
    expect(within(client).getByTestId('write-keys-server-client').closest('td')).toHaveAttribute('data-label', 'Server operator')
    expect(within(screen.getByTestId('write-keys-row-approval')).getByRole('rowheader')).toHaveTextContent(/^Always ask a person first$/)
    expect(screen.getAllByTestId('write-keys-approval-tool').map(chip => chip.textContent)).toEqual(['email.send', 'http.request'])
  })

  it('says why no actor may write', async () => {
    routeApi({
      'GET /v1/write-keys': () => keys({
        mcp: { ...keys().mcp, result: 'blocked_by_ceiling', agents: [], operator: { writeTools: [], result: 'blocked_by_ceiling', setting: 'JANUSLY_MCP_PERMISSIONS' } },
        agent: { ...keys().agent, steps: [{ workflowId: 'w1', workflowName: 'Churn', nodeId: 'n1', label: '', approvalOnEveryPath: false, result: 'blocked_by_consent' }] },
        client: { ...keys().client, tools: [], result: 'blocked_by_server' },
      }),
    })
    render(<Keys />)

    expect(await screen.findByTestId('write-keys-actor-mcp')).toHaveTextContent('No agent may write')
    expect(screen.getByTestId('write-keys-actor-mcp')).toHaveTextContent('Server operator is read-only · JANUSLY_MCP_PERMISSIONS')
    expect(screen.getByTestId('write-keys-result-mcp')).toHaveTextContent('Not granted')
    expect(screen.getByTestId('write-keys-actor-agent')).toHaveTextContent('1 step opts in without approval on every path')
    expect(screen.getByTestId('write-keys-actor-agent')).toHaveTextContent('Churn › n1')
    expect(screen.getByTestId('write-keys-actor-client')).toHaveTextContent('No write-side tool enabled')
  })

  it('counts agent clients apart from the server operator', async () => {
    const operator = { writeTools: ['runs.start', 'runs.cancel'], result: 'allowed' as const }
    routeApi({ 'GET /v1/write-keys': () => keys({ mcp: { ...keys().mcp, operator } }) })
    const { unmount } = render(<Keys />)
    expect(await screen.findByTestId('write-keys-actor-mcp')).toHaveTextContent('1 agent may write')
    expect(screen.getByTestId('write-keys-actor-mcp')).toHaveTextContent('Server operator · 2 write tools')
    unmount()

    routeApi({ 'GET /v1/write-keys': () => keys({ mcp: { ...keys().mcp, agents: [], operator } }) })
    render(<Keys />)
    expect(await screen.findByTestId('write-keys-actor-mcp')).toHaveTextContent('Server operator may write')
  })

  it('turns an organization consent on in place and reads the keys again', async () => {
    let consented = false
    const posted: Record<string, unknown>[] = []
    routeApi({
      'GET /v1/write-keys': () => keys({ agent: { ...keys().agent, consent: { key: 'ai.agentWriteConsent', on: consented }, result: consented ? 'allowed' : 'blocked_by_consent' } }),
      'POST /org/config': (init) => { posted.push(body(init)); consented = true; return {} },
    })
    render(<Keys />)

    fireEvent.click(await screen.findByTestId('write-keys-consent-agent'))
    await waitFor(() => expect(screen.getByTestId('write-keys-result-agent')).toHaveTextContent('Allowed'))
    expect(posted).toEqual([{ key: 'ai.agentWriteConsent', value: true }])
    expect(screen.getByTestId('write-keys-consent-agent')).toBeChecked()
  })

  it('reports a consent that could not be saved', async () => {
    routeApi({
      'GET /v1/write-keys': () => keys(),
      'POST /org/config': () => { throw new ApiError('Nope', { statusCode: 500 }) },
    })
    const addToast = vi.fn()
    useWorkflowStore.setState({ addToast })
    render(<Keys />)

    fireEvent.click(await screen.findByTestId('write-keys-consent-mcp'))
    await waitFor(() => expect(addToast).toHaveBeenCalledWith(expect.any(String), 'error'))
    expect(screen.getByTestId('write-keys-consent-mcp')).toBeChecked()
  })

  it('shows consents read-only to a role below admin that holds org.config.write', async () => {
    signIn(['agents.read', 'org.config.write'], 'editor')
    routeApi({ 'GET /v1/write-keys': () => keys() })
    render(<Keys />)

    expect((await screen.findByTestId('write-keys-consent-agent')).tagName).toBe('DIV')
    expect(screen.queryByRole('checkbox')).toBeNull()
  })

  it('shows consents read-only to a viewer who cannot change them', async () => {
    signIn(['agents.read'])
    routeApi({ 'GET /v1/write-keys': () => keys() })
    render(<Keys />)

    const consent = await screen.findByTestId('write-keys-consent-agent')
    expect(consent.tagName).toBe('DIV')
    expect(consent).toHaveTextContent('Agent write consent is offAn admin turns it on here')
    expect(screen.queryByRole('checkbox')).toBeNull()
    expect(screen.queryByTestId('write-keys-approval-edit')).toBeNull()
  })

  it('edits the always-ask-a-person list one tool at a time', async () => {
    const posted: Record<string, unknown>[] = []
    let listed = ['email.send', 'http.request']
    routeApi({
      'GET /v1/write-keys': () => keys({ approvalRequired: listed }),
      'GET /tools': () => [{ name: 'email.send' }, { name: 'slack.post' }, { name: 'http.request' }].map(tool => ({ ...tool, description: '', inputFields: [], required: [], writeSide: false })),
      'POST /org/tool-approval-policy': (init) => {
        const change = body(init)
        posted.push(change)
        listed = change.required ? [...listed, String(change.tool)].sort() : listed.filter(tool => tool !== change.tool)
        return { tools: listed }
      },
    })
    render(<Keys />)

    fireEvent.click(await screen.findByTestId('write-keys-approval-edit'))
    const reads = () => vi.mocked(api).mock.calls.filter(([path, init]) => path === '/v1/write-keys' && !init?.method).length
    const before = reads()
    fireEvent.click(screen.getByRole('button', { name: 'Remove email.send' }))
    await waitFor(() => expect(screen.getAllByTestId('write-keys-approval-tool').map(chip => chip.textContent)).toEqual(['http.request']))
    // The edit reads the keys again, so an older read in flight cannot restore the removed tool.
    await waitFor(() => expect(reads()).toBe(before + 1))

    const pick = screen.getByTestId('write-keys-approval-pick')
    await waitFor(() => expect(within(pick).getAllByRole('option').map(option => option.textContent)).toEqual(['Add a tool', 'email.send', 'slack.post']))
    fireEvent.change(pick, { target: { value: 'slack.post' } })
    fireEvent.click(screen.getByTestId('write-keys-approval-add'))
    await waitFor(() => expect(screen.getAllByTestId('write-keys-approval-tool').map(chip => chip.textContent)).toEqual(['http.request', 'slack.post']))
    expect(posted).toEqual([{ tool: 'email.send', required: false }, { tool: 'slack.post', required: true }])

    fireEvent.click(screen.getByTestId('write-keys-approval-edit'))
    expect(screen.queryByTestId('write-keys-approval-pick')).toBeNull()
  })

  it('keeps the chosen tool when adding it fails and reports a catalog that cannot be read', async () => {
    let catalogDown = true
    routeApi({
      'GET /v1/write-keys': () => keys(),
      'GET /tools': () => {
        if (catalogDown) throw new ApiError('Down', { statusCode: 503 })
        return [{ name: 'slack.post', description: '', inputFields: [], required: [], writeSide: false }]
      },
      'POST /org/tool-approval-policy': () => { throw new ApiError('Nope', { statusCode: 500 }) },
    })
    const addToast = vi.fn()
    useWorkflowStore.setState({ addToast })
    render(<Keys />)

    fireEvent.click(await screen.findByTestId('write-keys-approval-edit'))
    await waitFor(() => expect(addToast).toHaveBeenCalledWith(expect.any(String), 'error'))
    expect(screen.queryByTestId('write-keys-approval-pick')).toBeNull()

    catalogDown = false
    fireEvent.click(screen.getByTestId('write-keys-approval-edit'))
    const pick = screen.getByTestId('write-keys-approval-pick')
    await waitFor(() => expect(within(pick).getAllByRole('option')).toHaveLength(2))
    fireEvent.change(pick, { target: { value: 'slack.post' } })
    fireEvent.click(screen.getByTestId('write-keys-approval-add'))
    await waitFor(() => expect(addToast).toHaveBeenCalledTimes(2))
    expect(pick).toHaveValue('slack.post')
  })

  it('renders nothing for a viewer the server refuses', async () => {
    routeApi({ 'GET /v1/write-keys': () => { throw new ApiError('Forbidden', { statusCode: 403 }) } })
    const { container } = render(<Keys />)
    await waitFor(() => expect(container).toBeEmptyDOMElement())
  })

  it('offers a retry when the keys cannot be read', async () => {
    let fail = true
    routeApi({ 'GET /v1/write-keys': () => { if (fail) throw new ApiError('Down', { statusCode: 503 }); return keys() } })
    render(<Keys />)

    expect(await screen.findByRole('alert')).toBeInTheDocument()
    fail = false
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }))
    expect(await screen.findByTestId('write-keys-row-mcp')).toBeInTheDocument()
  })

  it('scopes a row to the focused agent, server operator or outbound server', async () => {
    routeApi({ 'GET /v1/write-keys': () => keys({ mcp: { ...keys().mcp, operator: { writeTools: [], result: 'blocked_by_ceiling', setting: 'JANUSLY_MCP_PERMISSIONS' } } }) })
    const { rerender } = render(<Keys focus={{ kind: 'mcp', agent: { id: 'a2', name: 'support-bot' } }} />)
    let mcp = await row('mcp')
    expect(mcp).toHaveAttribute('data-focused', 'true')
    expect(mcp).toHaveTextContent('What support-bot does')
    expect(within(mcp).getByTestId('write-keys-actor-mcp')).toHaveTextContent('No write tool in its ceiling')
    expect(within(mcp).getByTestId('write-keys-result-mcp')).toHaveTextContent('Not granted')
    expect(screen.getByTestId('write-keys-row-agent')).not.toHaveAttribute('data-focused')

    rerender(<Keys focus={{ kind: 'mcp', agent: { id: 'a1', name: 'ops-claude' } }} />)
    mcp = await row('mcp')
    expect(within(mcp).getByTestId('write-keys-actor-mcp')).toHaveTextContent("In this agent's ceiling2 write tools")
    expect(within(mcp).getByTestId('write-keys-result-mcp')).toHaveTextContent('Allowed')

    rerender(<Keys focus={{ kind: 'mcp' }} />)
    expect(within(await row('mcp')).getByTestId('write-keys-result-mcp')).toHaveTextContent('Not granted')

    rerender(<Keys focus={{ kind: 'client', connection: 'linear' }} />)
    const client = await row('client')
    expect(client).toHaveTextContent('Tools on linear')
    expect(within(client).getByTestId('write-keys-actor-client')).toHaveTextContent('No write-side tool enabled')
    expect(within(client).getByTestId('write-keys-result-client')).toHaveTextContent('Blocked by server')
  })

  it('reads a server with no write tool as not granted once the server and organization keys are on', async () => {
    routeApi({ 'GET /v1/write-keys': () => keys({ client: { ...keys().client, server: { on: true }, result: 'allowed' } }) })
    render(<Keys focus={{ kind: 'client', connection: 'linear' }} />)
    expect(within(await row('client')).getByTestId('write-keys-result-client')).toHaveTextContent('Not granted')
  })

  it('toggles approvals.requireSecondPerson from the approval dual-control row', async () => {
    const saved: unknown[] = []
    routeApi({
      'GET /v1/write-keys': () => keys({ approvalsRequireSecondPerson: false }),
      'POST /org/config': (init) => {
        saved.push(JSON.parse(String(init?.body)))
        return { ok: true }
      },
    })
    render(<Keys />)
    const toggle = await screen.findByTestId('write-keys-second-person-switch')
    fireEvent.click(toggle)
    await waitFor(() => expect(saved).toEqual([{ key: 'approvals.requireSecondPerson', value: true }]))
  })
})
