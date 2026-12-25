import { useInvalidationNonce } from '../lib/query-cache'
import { fireEvent, render, renderHook, screen, waitFor } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { api } from '../api'
import { useWorkflowStore } from '../store'
import { McpConnectionsPanel } from './McpConnectionsPanel'

vi.mock('../api', () => ({ api: vi.fn() }))

const REFRESH_TAGS = ['mcp'] as const
const initialState = useWorkflowStore.getState()

const EMPTY = { connections: [] }
const ONE_CONNECTION = {
  connections: [
    {
      id: 'conn-1',
      orgId: 'default',
      alias: 'stripe-prod',
      transport: 'stdio',
      command: 'node',
      args: ['./srv.js'],
      url: null,
      envRefs: { STRIPE_API_KEY: { kind: 'env', name: 'STRIPE_LIVE_KEY' } },
      enabled: true,
      status: 'active',
      statusReason: null,
      toolCount: 2,
      enabledToolCount: 1,
    },
  ],
}
const HTTP_CONNECTION = {
  connections: [
    {
      ...ONE_CONNECTION.connections[0],
      id: 'conn-http',
      alias: 'hosted-http',
      transport: 'http',
      command: null,
      args: null,
      url: 'https://hosted-mcp.example.com/',
      envRefs: {},
      toolCount: 0,
      enabledToolCount: 0,
    },
  ],
}
const TOOLS_FOR_CONN_1 = {
  tools: [
    { id: 't1', connectionId: 'conn-1', name: 'list_charges', description: 'List charges', inputSchema: null, writeSide: false, enabled: true, exposeToAi: false },
    { id: 't2', connectionId: 'conn-1', name: 'create_charge', description: 'Create a charge', inputSchema: null, writeSide: true, enabled: false, exposeToAi: false },
  ],
}

beforeEach(() => {
  vi.mocked(api).mockReset()
  useWorkflowStore.setState({ ...initialState, toasts: [] }, true)
})

describe('<McpConnectionsPanel />', () => {
  it('renders the empty state when no connections exist', async () => {
    vi.mocked(api).mockResolvedValueOnce(EMPTY)
    render(<McpConnectionsPanel />)
    await waitFor(() => {
      expect(screen.getByText(/No MCP connections yet/i)).toBeInTheDocument()
    })
  })

  it('shows a loading skeleton on initial load', async () => {
    vi.mocked(api).mockResolvedValueOnce(EMPTY)
    render(<McpConnectionsPanel />)
    // `loading` starts true → the skeleton renders before the fetch resolves.
    expect(screen.getByTestId('loading-skeleton')).toBeInTheDocument()
    // ...and is replaced once the (empty) result lands.
    await waitFor(() => expect(screen.queryByTestId('loading-skeleton')).not.toBeInTheDocument())
  })

  it('renders an existing connection with its status badge and tool counts', async () => {
    vi.mocked(api).mockResolvedValueOnce(ONE_CONNECTION)
    render(<McpConnectionsPanel />)
    await waitFor(() => {
      expect(screen.getByText('stripe-prod')).toBeInTheDocument()
      expect(screen.getByText('active')).toBeInTheDocument()
      expect(screen.getByText(/2 tools \/ 1 enabled/i)).toBeInTheDocument()
    })
  })

  it('renders http transport connections and exposes http in the create form', async () => {
    vi.mocked(api).mockResolvedValueOnce(HTTP_CONNECTION)
    render(<McpConnectionsPanel />)
    await waitFor(() => expect(screen.getByText('hosted-http')).toBeInTheDocument())
    expect(screen.getByText('http · https://hosted-mcp.example.com/')).toBeInTheDocument()
    expect(screen.getByRole('option', { name: /http \(Streamable HTTP .* recommended\)/i })).toHaveValue('http')
  })

  it('loads + renders tools after expanding the accordion', async () => {
    vi.mocked(api)
      .mockResolvedValueOnce(ONE_CONNECTION)
      .mockResolvedValueOnce(TOOLS_FOR_CONN_1)
    render(<McpConnectionsPanel />)
    await waitFor(() => expect(screen.getByText('stripe-prod')).toBeInTheDocument())
    fireEvent.click(screen.getByRole('button', { name: /Show tools/i }))
    await waitFor(() => {
      expect(screen.getByText('list_charges')).toBeInTheDocument()
      expect(screen.getByText('create_charge')).toBeInTheDocument()
    })
  })

  it('sends exposeToAi when the per-tool AI exposure toggle changes', async () => {
    const { result: refresh } = renderHook(() => useInvalidationNonce(REFRESH_TAGS))
    let toolsFetches = 0
    vi.mocked(api).mockImplementation(async (path: string, init?: RequestInit) => {
      if (path === '/mcp/connections') return ONE_CONNECTION
      if (path === '/mcp/connections/stripe-prod/tools' && (!init || init.method !== 'POST')) {
        toolsFetches += 1
        return {
          tools: [
            { ...TOOLS_FOR_CONN_1.tools[0], exposeToAi: toolsFetches > 1 },
            TOOLS_FOR_CONN_1.tools[1],
          ],
        }
      }
      if (path === '/mcp/connections/stripe-prod/tools/list_charges' && init?.method === 'POST') {
        return { ...TOOLS_FOR_CONN_1.tools[0], exposeToAi: true }
      }
      return EMPTY
    })
    render(<McpConnectionsPanel />)
    await waitFor(() => expect(screen.getByText('stripe-prod')).toBeInTheDocument())
    fireEvent.click(screen.getByRole('button', { name: /Show tools/i }))
    await waitFor(() => expect(screen.getByText('list_charges')).toBeInTheDocument())

    fireEvent.click(screen.getByLabelText('Expose list_charges description to AI'))

    await waitFor(() => {
      expect(api).toHaveBeenCalledWith(
        '/mcp/connections/stripe-prod/tools/list_charges',
        expect.objectContaining({
          method: 'POST',
          body: JSON.stringify({ exposeToAi: true }),
        }),
      )
    })
    await waitFor(() => expect(refresh.current).toBe(1))
  })

  it('marks a tool that changed after approval and sends the definition on screen when it is enabled again', async () => {
    let toolsFetches = 0
    vi.mocked(api).mockImplementation(async (path: string, init?: RequestInit) => {
      if (path === '/mcp/connections') {
        return { connections: [{ ...ONE_CONNECTION.connections[0], reviewRequiredCount: 1 }] }
      }
      if (path === '/mcp/connections/stripe-prod/tools') {
        toolsFetches += 1
        return {
          tools: [
            { ...TOOLS_FOR_CONN_1.tools[0], enabled: false, writeSide: true, reviewRequired: true, definitionSha256: `hash-${toolsFetches}` },
            TOOLS_FOR_CONN_1.tools[1],
          ],
        }
      }
      if (init?.method === 'POST') {
        throw Object.assign(new Error('changed'), { code: 'mcp_tool_definition_changed' })
      }
      return EMPTY
    })
    render(<McpConnectionsPanel />)
    await waitFor(() => expect(screen.getByText('1 to review')).toBeInTheDocument())
    fireEvent.click(screen.getByRole('button', { name: /Show tools/i }))
    await waitFor(() => expect(screen.getAllByText(/changed this tool after it was approved/i)).toHaveLength(1))

    fireEvent.click(screen.getByLabelText('Enable list_charges'))
    await waitFor(() => {
      expect(api).toHaveBeenCalledWith(
        '/mcp/connections/stripe-prod/tools/list_charges',
        expect.objectContaining({ method: 'POST', body: JSON.stringify({ enabled: true, definitionSha256: 'hash-1' }) }),
      )
    })
    // Refused because it changed again: the panel reads the new definition.
    await waitFor(() => expect(toolsFetches).toBe(2))
  })

  it('submits a stdio create-connection form and invalidates dependent resources on success', async () => {
    const { result: refresh } = renderHook(() => useInvalidationNonce(REFRESH_TAGS))
    vi.mocked(api).mockImplementation(async (path: string, init?: RequestInit) => {
      if (path === '/mcp/connections' && (!init || init.method !== 'POST')) return EMPTY
      if (path === '/mcp/connections' && init?.method === 'POST') {
        return { connection: ONE_CONNECTION.connections[0], tools: [], discovery: { ok: true, tools: 0 } }
      }
      return null
    })
    render(<McpConnectionsPanel />)
    await waitFor(() => expect(screen.getByText(/No MCP connections yet/i)).toBeInTheDocument())
    fireEvent.change(screen.getByLabelText('Alias'), { target: { value: 'stripe-prod' } })
    fireEvent.change(screen.getByLabelText('Command'), { target: { value: 'node' } })
    fireEvent.change(screen.getByLabelText(/Args/), { target: { value: './srv.js' } })
    fireEvent.click(screen.getByRole('button', { name: /Register \+ discover/i }))
    await waitFor(() => {
      expect(api).toHaveBeenCalledWith(
        '/mcp/connections',
        expect.objectContaining({
          method: 'POST',
          body: expect.stringContaining('"alias":"stripe-prod"'),
        }),
      )
    })
    await waitFor(() => expect(refresh.current).toBe(1))
  })

  it('flags a malformed URL inline and gates submit until it is valid', async () => {
    vi.mocked(api).mockResolvedValueOnce(EMPTY)
    render(<McpConnectionsPanel />)
    await waitFor(() => expect(screen.getByText(/No MCP connections yet/i)).toBeInTheDocument())

    fireEvent.change(screen.getByLabelText('Alias'), { target: { value: 'hosted-http' } })
    fireEvent.change(screen.getByLabelText('Transport'), { target: { value: 'http' } })
    const submit = screen.getByRole('button', { name: /Register \+ discover/i })
    const urlInput = screen.getByLabelText('URL')

    fireEvent.change(urlInput, { target: { value: 'not-a-url' } })
    expect(screen.getByText(/valid http\(s\) URL/i)).toBeInTheDocument()
    expect(urlInput).toHaveAttribute('aria-invalid', 'true')
    expect(submit).toBeDisabled()

    fireEvent.change(urlInput, { target: { value: 'https://hosted-mcp.example.com/' } })
    expect(screen.queryByText(/valid http\(s\) URL/i)).not.toBeInTheDocument()
    expect(submit).not.toBeDisabled()
  })

  it('gates submit until the transport-required fields are filled', async () => {
    vi.mocked(api).mockResolvedValueOnce(EMPTY)
    render(<McpConnectionsPanel />)
    await waitFor(() => expect(screen.getByText(/No MCP connections yet/i)).toBeInTheDocument())
    const submit = screen.getByRole('button', { name: /Register \+ discover/i })

    // stdio default: empty alias + command → gated.
    expect(submit).toBeDisabled()
    fireEvent.change(screen.getByLabelText('Alias'), { target: { value: 'local-mcp' } })
    // alias present but command empty → still gated.
    expect(submit).toBeDisabled()
    fireEvent.change(screen.getByLabelText('Command'), { target: { value: 'node' } })
    expect(submit).not.toBeDisabled()
  })

  it('submits an http create-connection form with the url transport payload', async () => {
    const { result: refresh } = renderHook(() => useInvalidationNonce(REFRESH_TAGS))
    vi.mocked(api).mockImplementation(async (path: string, init?: RequestInit) => {
      if (path === '/mcp/connections' && (!init || init.method !== 'POST')) return EMPTY
      if (path === '/mcp/connections' && init?.method === 'POST') {
        return { connection: HTTP_CONNECTION.connections[0], tools: [], discovery: { ok: true, tools: 0 } }
      }
      return null
    })
    render(<McpConnectionsPanel />)
    await waitFor(() => expect(screen.getByText(/No MCP connections yet/i)).toBeInTheDocument())
    fireEvent.change(screen.getByLabelText('Alias'), { target: { value: 'hosted-http' } })
    fireEvent.change(screen.getByLabelText('Transport'), { target: { value: 'http' } })
    fireEvent.change(screen.getByLabelText('URL'), { target: { value: 'https://hosted-mcp.example.com/' } })
    fireEvent.click(screen.getByRole('button', { name: /Register \+ discover/i }))
    await waitFor(() => {
      expect(api).toHaveBeenCalledWith(
        '/mcp/connections',
        expect.objectContaining({
          method: 'POST',
          body: JSON.stringify({
            alias: 'hosted-http',
            transport: 'http',
            envRefs: {},
            url: 'https://hosted-mcp.example.com/',
          }),
        }),
      )
    })
    await waitFor(() => expect(refresh.current).toBe(1))
  })
})
