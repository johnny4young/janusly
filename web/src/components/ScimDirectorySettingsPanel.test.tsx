import { fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { api } from '../api'
import { changeAppLanguage } from '../i18n'
import { useWorkflowStore } from '../store'
import wire from '../../../internal/httpapi/testdata/console-wire.json'
import { ScimDirectorySettingsPanel } from './ScimDirectorySettingsPanel'

vi.mock('../api', () => ({ api: vi.fn() }))

const initialState = useWorkflowStore.getState()

const ROW_EXAMPLE = {
  id: 'sd-1',
  orgId: 'org-a',
  providerDirectoryId: 'directory_01_test',
  directoryType: 'okta_scim',
  defaultRole: 'editor' as const,
  status: 'active' as const,
  lastSyncedAt: '2026-05-14T12:00:00Z',
  createdAt: null,
}

/**
 * Wire the mocked `api` as a tiny router over the three GET reads the
 * panel issues in parallel (directories / mappings / groups) plus the
 * mutation routes.
 */
function mockApi(opts: {
  directories?: unknown[]
  mappings?: unknown[]
  groups?: unknown[]
} = {}) {
  vi.mocked(api).mockImplementation(async (path: string, init?: RequestInit) => {
    const method = init?.method ?? 'GET'
    if (path === '/org/scim/directories' && method === 'GET') return { directories: opts.directories ?? [] }
    if (path === '/org/scim/group-role-mappings' && method === 'GET') return { mappings: opts.mappings ?? [] }
    if (path === '/org/scim/groups?limit=200' && method === 'GET') return { groups: opts.groups ?? [], capped: false }
    if (path === '/org/scim/directories' && method === 'POST') return { id: 'sd-new' }
    if (path.startsWith('/org/scim/directories/') && method === 'DELETE') return { ok: true }
    if (path === '/org/scim/group-role-mappings' && method === 'POST') return { id: 'm-new' }
    if (path.startsWith('/org/scim/group-role-mappings/') && method === 'POST') return { id: 'm-1' }
    if (path.startsWith('/org/scim/group-role-mappings/') && method === 'DELETE') return { ok: true }
    if (path === '/org/scim/resync' && method === 'POST') return { membersResynced: 3, membersChanged: 1, skipped: 0, capped: false, changes: [] }
    return []
  })
}

function directoryReadCount(): number {
  return vi.mocked(api).mock.calls.filter(([path, init]) => (
    path === '/org/scim/directories' && (init?.method ?? 'GET') === 'GET'
  )).length
}

async function waitForDirectoryRefresh(previousReads: number): Promise<void> {
  await waitFor(() => {
    expect(directoryReadCount()).toBeGreaterThan(previousReads)
    expect(screen.queryByText('Loading SCIM directories…')).not.toBeInTheDocument()
  }, { timeout: 5_000 })
}

describe('<ScimDirectorySettingsPanel />', () => {
  beforeEach(() => {
    vi.mocked(api).mockReset()
    useWorkflowStore.setState({ ...initialState, toasts: [] }, true)
  })

  it('renders the connect form when no directory exists', async () => {
    mockApi({ directories: [] })
    render(<ScimDirectorySettingsPanel />)
    expect(await screen.findByPlaceholderText(/directory_01…/)).toBeInTheDocument()
    expect(screen.getByText(/Connect directory/)).toBeInTheDocument()
  })

  it('renders the directory row when one is attached and hides the form', async () => {
    mockApi({ directories: [ROW_EXAMPLE] })
    render(<ScimDirectorySettingsPanel />)
    await waitFor(() => {
      expect(screen.getByText('directory_01_test')).toBeInTheDocument()
    })
    expect(screen.getByText('editor')).toBeInTheDocument()
    expect(screen.getByText('okta_scim')).toBeInTheDocument()
    // No connect form
    expect(screen.queryByPlaceholderText(/directory_01…/)).not.toBeInTheDocument()
    // Disconnect button visible
    expect(screen.getByRole('button', { name: /Disconnect/i })).toBeInTheDocument()
  })

  it('gates the connect button until a directory id is entered', async () => {
    mockApi({ directories: [] })
    render(<ScimDirectorySettingsPanel />)
    const idInput = await screen.findByPlaceholderText(/directory_01…/)
    const connect = screen.getByRole('button', { name: /Connect directory/i })
    expect(connect).toBeDisabled()
    fireEvent.change(idInput, { target: { value: 'directory_test' } })
    expect(connect).toBeEnabled()
    // Whitespace-only is still treated as empty.
    fireEvent.change(idInput, { target: { value: '   ' } })
    expect(connect).toBeDisabled()
  })

  it('submits the attach form with trimmed values', async () => {
    mockApi({ directories: [] })
    render(<ScimDirectorySettingsPanel />)
    const idInput = await screen.findByPlaceholderText(/directory_01…/)
    fireEvent.change(idInput, { target: { value: '  directory_test  ' } })
    fireEvent.change(screen.getByPlaceholderText(/okta_scim, azure_scim/), { target: { value: 'azure_scim' } })
    const previousReads = directoryReadCount()
    fireEvent.click(screen.getByRole('button', { name: /Connect directory/i }))

    await waitFor(() => {
      expect(api).toHaveBeenCalledWith(
        '/org/scim/directories',
        expect.objectContaining({
          method: 'POST',
          body: JSON.stringify({
            providerDirectoryId: 'directory_test',
            directoryType: 'azure_scim',
            defaultRole: 'viewer',
          }),
        }),
      )
    })
    await waitForDirectoryRefresh(previousReads)
  })

  it('confirms before revoking and calls the DELETE route', async () => {
    mockApi({ directories: [ROW_EXAMPLE] })
    const confirmSpy = vi.spyOn(window, 'confirm').mockReturnValueOnce(true)
    render(<ScimDirectorySettingsPanel />)
    const button = await screen.findByRole('button', { name: /Disconnect/i })
    const previousReads = directoryReadCount()
    fireEvent.click(button)

    await waitFor(() => {
      expect(api).toHaveBeenCalledWith('/org/scim/directories/sd-1', { method: 'DELETE' })
    })
    await waitForDirectoryRefresh(previousReads)
    confirmSpy.mockRestore()
  })

  // === Group → role mappings ===

  it('hides the mappings section when no active directory is attached', async () => {
    mockApi({ directories: [] })
    render(<ScimDirectorySettingsPanel />)
    await screen.findByPlaceholderText(/directory_01…/)
    expect(screen.queryByText(/Group → role mappings/i)).not.toBeInTheDocument()
  })

  it('shows the no-synced-groups empty state when groups have not synced yet', async () => {
    mockApi({ directories: [ROW_EXAMPLE], groups: [], mappings: [] })
    render(<ScimDirectorySettingsPanel />)
    expect(await screen.findByText(/Group → role mappings/i)).toBeInTheDocument()
    expect(screen.getByText(/No synced groups yet/i)).toBeInTheDocument()
  })

  it('renders existing mappings with the group name and its role', async () => {
    mockApi({
      directories: [ROW_EXAMPLE],
      groups: [{ id: 'g1', providerGroupId: 'dg1', name: 'Engineering' }],
      mappings: [{ id: 'm1', scimDirectoryId: 'sd-1', providerGroupId: 'dg1', groupName: 'Engineering', role: 'editor' }],
    })
    render(<ScimDirectorySettingsPanel />)
    expect(await screen.findByText('Engineering')).toBeInTheDocument()
    const roleSelect = screen.getByLabelText('Role for Engineering') as HTMLSelectElement
    expect(roleSelect.value).toBe('editor')
  })

  it('keeps stale mappings removable when the synced group is no longer listed', async () => {
    mockApi({
      directories: [ROW_EXAMPLE],
      groups: [],
      mappings: [{ id: 'm1', scimDirectoryId: 'sd-1', providerGroupId: 'dg_stale', groupName: null, role: 'editor' }],
    })
    const confirmSpy = vi.spyOn(window, 'confirm').mockReturnValueOnce(true)
    render(<ScimDirectorySettingsPanel />)
    expect(await screen.findByText('dg_stale')).toBeInTheDocument()
    const removeButton = screen.getByRole('button', { name: /Remove mapping for dg_stale/i })
    const previousReads = directoryReadCount()
    fireEvent.click(removeButton)

    await waitFor(() => {
      expect(api).toHaveBeenCalledWith('/org/scim/group-role-mappings/m1', { method: 'DELETE' })
    })
    await waitForDirectoryRefresh(previousReads)
    confirmSpy.mockRestore()
  })

  it('creates a mapping via the group picker', async () => {
    mockApi({
      directories: [ROW_EXAMPLE],
      groups: [
        { id: 'g1', providerGroupId: 'dg1', name: 'Engineering' },
        { id: 'g2', providerGroupId: 'dg2', name: 'Sales' },
      ],
      mappings: [],
    })
    render(<ScimDirectorySettingsPanel />)
    await screen.findByLabelText('Group')

    const previousReads = directoryReadCount()
    fireEvent.change(screen.getByLabelText('Group'), { target: { value: 'dg2' } })
    fireEvent.change(screen.getByLabelText('Role'), { target: { value: 'admin' } })
    fireEvent.click(screen.getByRole('button', { name: /Add mapping/i }))

    await waitFor(() => {
      expect(api).toHaveBeenCalledWith(
        '/org/scim/group-role-mappings',
        expect.objectContaining({
          method: 'POST',
          body: JSON.stringify({ providerGroupId: 'dg2', role: 'admin' }),
        }),
      )
    })
    await waitForDirectoryRefresh(previousReads)
  })

  it('updates a mapping role inline via the per-row select', async () => {
    mockApi({
      directories: [ROW_EXAMPLE],
      groups: [{ id: 'g1', providerGroupId: 'dg1', name: 'Engineering' }],
      mappings: [{ id: 'm1', scimDirectoryId: 'sd-1', providerGroupId: 'dg1', groupName: 'Engineering', role: 'editor' }],
    })
    render(<ScimDirectorySettingsPanel />)
    const roleSelect = await screen.findByLabelText('Role for Engineering')
    const previousReads = directoryReadCount()
    fireEvent.change(roleSelect, { target: { value: 'admin' } })

    await waitFor(() => {
      expect(api).toHaveBeenCalledWith(
        '/org/scim/group-role-mappings/m1',
        expect.objectContaining({ method: 'POST', body: JSON.stringify({ role: 'admin' }) }),
      )
    })
    await waitForDirectoryRefresh(previousReads)
  })

  it('optimistically reflects the new role on the controlled select before the refetch', async () => {
    // Hold the update POST open so the panel cannot have refetched yet — the
    // select must already show the new value purely from the optimistic write.
    let resolveUpdate: (value: unknown) => void = () => {}
    vi.mocked(api).mockImplementation(async (path: string, init?: RequestInit) => {
      const method = init?.method ?? 'GET'
      if (path === '/org/scim/directories' && method === 'GET') return { directories: [ROW_EXAMPLE] }
      if (path === '/org/scim/group-role-mappings' && method === 'GET')
        return { mappings: [{ id: 'm1', scimDirectoryId: 'sd-1', providerGroupId: 'dg1', groupName: 'Engineering', role: 'editor' }] }
      if (path === '/org/scim/groups?limit=200' && method === 'GET')
        return { groups: [{ id: 'g1', providerGroupId: 'dg1', name: 'Engineering' }], capped: false }
      if (path === '/org/scim/group-role-mappings/m1' && method === 'POST')
        return new Promise((resolve) => {
          resolveUpdate = resolve
        })
      return []
    })
    render(<ScimDirectorySettingsPanel />)
    const roleSelect = (await screen.findByLabelText('Role for Engineering')) as HTMLSelectElement
    const previousReads = directoryReadCount()
    fireEvent.change(roleSelect, { target: { value: 'admin' } })

    // POST still in flight (never resolved) — value reflects the optimistic write.
    await waitFor(() => {
      expect((screen.getByLabelText('Role for Engineering') as HTMLSelectElement).value).toBe('admin')
    })
    resolveUpdate({ id: 'm1' })
    await waitForDirectoryRefresh(previousReads)
  })

  it('reverts the select to the previous role when the update POST fails', async () => {
    vi.mocked(api).mockImplementation(async (path: string, init?: RequestInit) => {
      const method = init?.method ?? 'GET'
      if (path === '/org/scim/directories' && method === 'GET') return { directories: [ROW_EXAMPLE] }
      if (path === '/org/scim/group-role-mappings' && method === 'GET')
        return { mappings: [{ id: 'm1', scimDirectoryId: 'sd-1', providerGroupId: 'dg1', groupName: 'Engineering', role: 'editor' }] }
      if (path === '/org/scim/groups?limit=200' && method === 'GET')
        return { groups: [{ id: 'g1', providerGroupId: 'dg1', name: 'Engineering' }], capped: false }
      if (path === '/org/scim/group-role-mappings/m1' && method === 'POST')
        throw new Error('rate limited')
      return []
    })
    render(<ScimDirectorySettingsPanel />)
    const roleSelect = await screen.findByLabelText('Role for Engineering')
    fireEvent.change(roleSelect, { target: { value: 'admin' } })

    // After the rejection the optimistic write is rolled back to 'editor'.
    await waitFor(() => {
      expect((screen.getByLabelText('Role for Engineering') as HTMLSelectElement).value).toBe('editor')
    })
    // And an error toast surfaced the failure.
    await waitFor(() => {
      expect(useWorkflowStore.getState().toasts.some((toast) => toast.tone === 'error')).toBe(true)
    })
  })

  it('removes a mapping after confirm', async () => {
    mockApi({
      directories: [ROW_EXAMPLE],
      groups: [{ id: 'g1', providerGroupId: 'dg1', name: 'Engineering' }],
      mappings: [{ id: 'm1', scimDirectoryId: 'sd-1', providerGroupId: 'dg1', groupName: 'Engineering', role: 'editor' }],
    })
    const confirmSpy = vi.spyOn(window, 'confirm').mockReturnValueOnce(true)
    render(<ScimDirectorySettingsPanel />)
    const removeButton = await screen.findByRole('button', { name: /Remove mapping for Engineering/i })
    const previousReads = directoryReadCount()
    fireEvent.click(removeButton)

    await waitFor(() => {
      expect(api).toHaveBeenCalledWith('/org/scim/group-role-mappings/m1', { method: 'DELETE' })
    })
    await waitForDirectoryRefresh(previousReads)
    confirmSpy.mockRestore()
  })

  it('shows the Re-sync now button when at least one mapping exists', async () => {
    mockApi({
      directories: [ROW_EXAMPLE],
      groups: [{ id: 'g1', providerGroupId: 'dg1', name: 'Engineering' }],
      mappings: [{ id: 'm1', scimDirectoryId: 'sd-1', providerGroupId: 'dg1', groupName: 'Engineering', role: 'editor' }],
    })
    render(<ScimDirectorySettingsPanel />)
    expect(await screen.findByRole('button', { name: /Re-sync every active member/i })).toBeInTheDocument()
  })

  it('hides the Re-sync now button when there are no mappings', async () => {
    mockApi({
      directories: [ROW_EXAMPLE],
      groups: [{ id: 'g1', providerGroupId: 'dg1', name: 'Engineering' }],
      mappings: [],
    })
    render(<ScimDirectorySettingsPanel />)
    await screen.findByText(/Group → role mappings/i)
    expect(screen.queryByRole('button', { name: /Re-sync every active member/i })).not.toBeInTheDocument()
  })

  it('re-syncs roles via POST /org/scim/resync', async () => {
    mockApi({
      directories: [ROW_EXAMPLE],
      groups: [{ id: 'g1', providerGroupId: 'dg1', name: 'Engineering' }],
      mappings: [{ id: 'm1', scimDirectoryId: 'sd-1', providerGroupId: 'dg1', groupName: 'Engineering', role: 'editor' }],
    })
    render(<ScimDirectorySettingsPanel />)
    const button = await screen.findByRole('button', { name: /Re-sync every active member/i })
    const previousReads = directoryReadCount()
    fireEvent.click(button)
    await waitFor(() => {
      expect(api).toHaveBeenCalledWith('/org/scim/resync', expect.objectContaining({ method: 'POST' }))
    })
    await waitForDirectoryRefresh(previousReads)
  })
})

describe('<ScimDirectorySettingsPanel /> with the server answers', () => {
  type Answers = Record<'directories' | 'mappings' | 'groups', unknown>

  // An Error makes that read or the attach call fail.
  function serve(answers: Answers, attach: unknown = {}) {
    vi.mocked(api).mockImplementation(async (path, init) => {
      const answer = init?.method === 'DELETE' ? { ok: true }
        : init?.method === 'POST' ? attach
        : path === '/org/scim/directories' ? answers.directories
        : path === '/org/scim/group-role-mappings' ? answers.mappings
        : path === '/org/scim/groups?limit=200' ? answers.groups
        : new Error(`unexpected read ${path}`)
      if (answer instanceof Error) throw answer
      return answer
    })
  }

  beforeEach(() => {
    vi.mocked(api).mockReset()
    useWorkflowStore.setState({ ...initialState, toasts: [] }, true)
  })

  afterEach(() => {
    changeAppLanguage('en')
  })

  it('lists the connected directory, names its mapping and offers the unmapped group', async () => {
    serve(wire.populated)
    render(<ScimDirectorySettingsPanel />)
    expect(await screen.findByText('ORG-directory')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: /Connect directory/ })).not.toBeInTheDocument()
    expect(screen.getByLabelText('Role for Engineering')).toHaveValue('editor')
    const options = within(screen.getByLabelText('Group')).getAllByRole('option').map((option) => option.textContent)
    expect(options.slice(1)).toEqual(['Sales'])
  })

  it('offers the connect form again after a disconnect', async () => {
    serve(wire.populated)
    const confirmSpy = vi.spyOn(window, 'confirm').mockReturnValueOnce(true)
    render(<ScimDirectorySettingsPanel />)
    const disconnect = await screen.findByRole('button', { name: /Disconnect/ })
    serve(wire.empty)
    fireEvent.click(disconnect)
    expect(await screen.findByRole('button', { name: /Connect directory/ })).toBeInTheDocument()
    expect(api).toHaveBeenCalledWith('/org/scim/directories/ORG-dir', { method: 'DELETE' })
    expect(screen.queryByText('ORG-directory')).not.toBeInTheDocument()
    confirmSpy.mockRestore()
  })

  it.each([
    { read: new Error('Internal error'), canConfigureDirectory: true, message: 'Internal error' },
    { read: new Error('Internal error'), canConfigureDirectory: false, message: 'Internal error' },
    { read: {}, canConfigureDirectory: true, message: 'failed to load SCIM directories' },
  ])('shows "$message" and no form when directories do not load (can configure: $canConfigureDirectory)', async ({ read, canConfigureDirectory, message }) => {
    serve({ ...wire.populated, directories: read })
    render(<ScimDirectorySettingsPanel canConfigureDirectory={canConfigureDirectory} />)
    expect(await screen.findByRole('alert')).toHaveTextContent(message)
    expect(screen.queryByRole('button', { name: /Connect directory/ })).not.toBeInTheDocument()
  })

  it('keeps the form and its message when connecting fails', async () => {
    serve(wire.empty, new Error('SCIM directory already attached'))
    render(<ScimDirectorySettingsPanel />)
    fireEvent.change(await screen.findByPlaceholderText(/directory_01…/), { target: { value: 'directory_test' } })
    fireEvent.click(screen.getByRole('button', { name: /Connect directory/ }))
    expect(await screen.findByRole('alert')).toHaveTextContent('SCIM directory already attached')
    expect(screen.getByRole('button', { name: /Connect directory/ })).toBeEnabled()
  })

  it.each([
    ['en', 'Only the first 200 groups by name can be mapped here.'],
    ['es', 'Aquí solo se pueden mapear los primeros 200 grupos por nombre.'],
  ] as const)('says when the picker leaves groups out (%s)', async (language, note) => {
    changeAppLanguage(language)
    const groups = Array.from({ length: 200 }, (_, i) => ({ id: `g${i}`, providerGroupId: `dg${i}`, name: `Group ${i}` }))
    const [mapping] = wire.populated.mappings.mappings
    serve({
      ...wire.populated,
      groups: { groups, capped: true },
      // Every listed group is mapped, and so is one outside the list.
      mappings: { mappings: [...groups, { id: 'g-out', providerGroupId: 'dg-out', name: 'Zulu' }].map((group) => (
        { ...mapping, id: group.id, providerGroupId: group.providerGroupId, groupName: group.name })) },
    })
    render(<ScimDirectorySettingsPanel />)
    expect(await screen.findByText(note)).toBeInTheDocument()
    expect(screen.queryByText(/already has a mapping|ya tienen un mapeo/)).not.toBeInTheDocument()
    expect(screen.getByRole('cell', { name: 'Zulu' })).toBeInTheDocument()
  })

  it.each([
    ['en', 'Every group → role mapping is lost'],
    ['es', 'Se pierden todos los mapeos de grupo a rol'],
  ] as const)('warns that a disconnect loses the mappings (%s)', async (language, warning) => {
    changeAppLanguage(language)
    serve(wire.populated)
    const confirmSpy = vi.spyOn(window, 'confirm').mockReturnValueOnce(false)
    render(<ScimDirectorySettingsPanel />)
    fireEvent.click(await screen.findByRole('button', { name: /Disconnect|Desconectar/ }))
    await waitFor(() => expect(confirmSpy).toHaveBeenCalledWith(expect.stringContaining(warning)))
    expect(api).not.toHaveBeenCalledWith('/org/scim/directories/ORG-dir', { method: 'DELETE' })
    confirmSpy.mockRestore()
  })

  it.each(['mappings', 'groups'] as const)('still lists the directory and says so when the %s read fails', async (read) => {
    serve({ ...wire.populated, [read]: new Error('Internal error') })
    render(<ScimDirectorySettingsPanel />)
    expect(await screen.findByText('ORG-directory')).toBeInTheDocument()
    expect(screen.getByRole('alert')).toHaveTextContent('Some group data could not be loaded')
    // Nothing claims there are no mappings or groups, and no group is offered.
    expect(screen.queryByText(/No group mappings yet|No synced groups yet|already has a mapping/)).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: /Add mapping/ })).not.toBeInTheDocument()
    // The mapping carries its own name, so it survives a failed groups read.
    expect(screen.queryAllByLabelText('Role for Engineering')).toHaveLength(read === 'groups' ? 1 : 0)
  })

  it('renders the directory and its mapping in Spanish', async () => {
    changeAppLanguage('es')
    serve(wire.populated)
    render(<ScimDirectorySettingsPanel />)
    expect(await screen.findByText('ORG-directory')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: /Desconectar/ })).toBeInTheDocument()
    expect(screen.getByLabelText('Rol para Engineering')).toHaveValue('editor')
  })
})
