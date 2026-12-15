import { fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError, contractApi } from '../api'
import { changeAppLanguage } from '../i18n'
import { useWorkflowStore } from '../store'
import { ConfirmProvider } from './ConfirmDialog'
import { ContextCatalogPanel } from './ContextCatalogPanel'

vi.mock('../api', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../api')>()
  return {
    ...actual,
    contractApi: vi.fn(),
  }
})

const SERVICE_TYPE = {
  id: 'ct-service',
  slug: 'service',
  name: 'Services',
  description: 'Production services and owners',
  entryCount: 2,
  createdAt: '2026-12-01T00:00:00Z',
  updatedAt: '2026-12-01T00:00:00Z',
}

const TEAM_TYPE = {
  id: 'ct-team',
  slug: 'team',
  name: 'Teams',
  description: 'Escalation teams',
  entryCount: 1,
  createdAt: '2026-12-01T00:00:00Z',
  updatedAt: '2026-12-01T00:00:00Z',
}

const SERVICE_ENTRIES = [
  {
    id: 'ce-payments',
    type: 'service',
    externalKey: 'payments',
    name: 'Payments API',
    attributes: { tier: 'tier-1', region: 'us-east-1' },
    links: [
      {
        relation: 'owned_by',
        targetType: 'team',
        targetKey: 'checkout',
        targetName: 'Checkout Team',
      },
    ],
    source: 'terraform',
    createdAt: '2026-12-01T00:00:00Z',
    updatedAt: '2026-12-01T00:00:00Z',
  },
  {
    id: 'ce-ledger',
    type: 'service',
    externalKey: 'ledger',
    name: 'Ledger Worker',
    attributes: { tier: 'tier-2' },
    links: [],
    source: 'api',
    createdAt: '2026-12-01T00:00:00Z',
    updatedAt: '2026-12-01T00:00:00Z',
  },
]

const TEAM_ENTRIES = [
  {
    id: 'ce-checkout',
    type: 'team',
    externalKey: 'checkout',
    name: 'Checkout Team',
    attributes: { slack_channel: '#payments-ops', oncall: 'checkout-primary' },
    links: [],
    source: 'terraform',
    createdAt: '2026-12-01T00:00:00Z',
    updatedAt: '2026-12-01T00:00:00Z',
  },
]

const initialState = useWorkflowStore.getState()

function mockDefaultCatalog(
  overrides: Partial<Record<string, (path: string, request: unknown) => unknown>> = {},
) {
  vi.mocked(contractApi).mockImplementation(async (operation: string, path: string, request: unknown) => {
    const custom = overrides[operation]
    if (custom) return custom(path, request) as never
    if (operation === 'GET /catalog/types') {
      return { types: [SERVICE_TYPE, TEAM_TYPE] } as never
    }
    if (operation === 'GET /catalog/types/{slug}/entries') {
      if (path.includes('/team/entries')) return { type: TEAM_TYPE, entries: TEAM_ENTRIES } as never
      return { type: SERVICE_TYPE, entries: SERVICE_ENTRIES } as never
    }
    throw new Error(`Unexpected contractApi call: ${operation} ${path}`)
  })
}

function signIn(roleBase: 'viewer' | 'editor' | 'admin', permissions: string[]) {
  useWorkflowStore.setState({
    identityContext: {
      identity: { userId: 'u-1', email: null, mode: 'dev-headers', source: 'dev' },
      profile: { name: null, email: null },
      organizations: [{
        id: 'org-1', name: 'Acme', plan: null, role: roleBase, roleBase, permissions,
        usable: true, developmentFallback: false, isOwner: false,
      }],
      invitations: [],
      currentOrganizationId: 'org-1',
      selectionRequired: false,
      needsOrganization: false,
      truncated: false,
      invitationsTruncated: false,
    },
  })
}

function renderPanel() {
  return render(<ConfirmProvider><ContextCatalogPanel /></ConfirmProvider>)
}

describe('<ContextCatalogPanel />', () => {
  beforeEach(async () => {
    vi.mocked(contractApi).mockReset()
    useWorkflowStore.setState({ ...initialState, toasts: [] }, true)
    signIn('admin', ['workflows.read', 'org.config.write'])
    await changeAppLanguage('en')
  })

  it('shows write controls only to admin-rank org.config.write sessions, closed until the session loads', async () => {
    mockDefaultCatalog()
    const { unmount } = renderPanel()
    expect(await screen.findByTestId('catalog-new-type-button')).toBeInTheDocument()
    unmount()

    signIn('editor', ['workflows.read', 'org.config.write'])
    const editor = renderPanel()
    await screen.findByTestId('catalog-entry-payments')
    expect(screen.queryByTestId('catalog-new-type-button')).toBeNull()
    editor.unmount()

    useWorkflowStore.setState({ identityContext: null })
    renderPanel()
    await screen.findByTestId('catalog-entry-payments')
    expect(screen.queryByTestId('catalog-new-type-button')).toBeNull()
    expect(screen.queryByTestId('catalog-sync-toggle-button')).toBeNull()
  })

  it('loads and displays catalog types, entries, attributes, links, and switches types', async () => {
    mockDefaultCatalog()

    renderPanel()

    expect(await screen.findByTestId('catalog-type-service')).toHaveAttribute('aria-pressed', 'true')
    expect(screen.getByTestId('catalog-type-team')).toHaveAttribute('aria-pressed', 'false')

    const paymentsRow = await screen.findByTestId('catalog-entry-payments')
    expect(within(paymentsRow).getByText('Payments API')).toBeInTheDocument()
    expect(within(paymentsRow).getByText('tier=tier-1')).toBeInTheDocument()
    expect(within(paymentsRow).getByText('owned_by → team:checkout')).toBeInTheDocument()
    expect(within(paymentsRow).getByText('terraform')).toBeInTheDocument()

    fireEvent.click(screen.getByTestId('catalog-type-team'))

    const checkoutRow = await screen.findByTestId('catalog-entry-checkout')
    expect(within(checkoutRow).getByText('Checkout Team')).toBeInTheDocument()
    expect(within(checkoutRow).getByText('slack_channel=#payments-ops')).toBeInTheDocument()

    const lookupType = screen.getByTestId('catalog-lookup-type-input')
    expect(lookupType).toHaveValue('team')
    const entryReads = () => vi.mocked(contractApi).mock.calls
      .filter(([operation]) => operation === 'GET /catalog/types/{slug}/entries').length
    const readsBeforeEdit = entryReads()
    fireEvent.change(lookupType, { target: { value: 'service' } })
    await new Promise((resolve) => setTimeout(resolve, 0))
    expect(entryReads()).toBe(readsBeforeEdit)
  })

  it('hides write controls in read-only mode while keeping lookup tester usable', async () => {
    mockDefaultCatalog({
      'GET /catalog/lookup': () => ({
        found: true,
        type: 'service',
        key: 'payments',
        resolvedKey: 'checkout',
        path: 'owned_by.slack_channel',
        hops: 1,
        cycleDetected: false,
        entry: {
          id: 'ce-checkout',
          type: 'team',
          externalKey: 'checkout',
          name: 'Checkout Team',
          attributes: { slack_channel: '#payments-ops' },
          source: 'terraform',
        },
        value: '#payments-ops',
      }),
    })

    signIn('viewer', ['workflows.read'])
    renderPanel()

    await screen.findByTestId('catalog-entry-payments')
    expect(contractApi).toHaveBeenCalledWith(
      'GET /catalog/types/{slug}/entries',
      '/v1/catalog/types/service/entries?limit=500',
      undefined,
      expect.anything(),
    )
    expect(screen.queryByTestId('catalog-new-type-button')).toBeNull()
    expect(screen.queryByTestId('catalog-edit-type-button')).toBeNull()
    expect(screen.queryByTestId('catalog-sync-toggle-button')).toBeNull()
    expect(screen.getByTestId('catalog-lookup-tester')).toBeInTheDocument()

    fireEvent.change(screen.getByTestId('catalog-lookup-key-input'), { target: { value: 'payments' } })
    fireEvent.change(screen.getByTestId('catalog-lookup-path-input'), {
      target: { value: 'owned_by.slack_channel' },
    })
    fireEvent.click(screen.getByTestId('catalog-lookup-submit-button'))

    expect(await screen.findByTestId('catalog-lookup-value')).toHaveTextContent('#payments-ops')
    expect(screen.getByTestId('catalog-lookup-result')).toHaveTextContent('Found')
    expect(screen.getByTestId('catalog-lookup-result')).toHaveTextContent('1 hop')
  })

  it('validates slug format and creates a catalog type via PUT /v1/catalog/types/{slug}', async () => {
    const types = [SERVICE_TYPE]
    mockDefaultCatalog({
      'GET /catalog/types': () => ({ types }),
      'PUT /catalog/types/{slug}': (path, request) => {
        const created = {
          id: 'ct-runbook',
          slug: 'runbook',
          name: (request as { name: string }).name,
          description: (request as { description?: string }).description ?? '',
          entryCount: 0,
          createdAt: '2026-12-14T00:00:00Z',
          updatedAt: '2026-12-14T00:00:00Z',
        }
        types.push(created)
        expect(path).toBe('/v1/catalog/types/runbook')
        return { type: created }
      },
      'GET /catalog/types/{slug}/entries': (path) => {
        if (path.includes('/runbook/entries')) {
          return { type: types[types.length - 1], entries: [] }
        }
        return { type: SERVICE_TYPE, entries: SERVICE_ENTRIES }
      },
    })

    renderPanel()
    await screen.findByTestId('catalog-type-service')

    fireEvent.click(screen.getByTestId('catalog-sync-toggle-button'))
    fireEvent.change(screen.getByTestId('catalog-sync-json-input'), { target: { value: '[]' } })
    fireEvent.click(screen.getByTestId('catalog-new-type-button'))
    const form = screen.getByTestId('catalog-type-form')
    const slugInput = within(form).getByLabelText(/Slug/)
    const nameInput = within(form).getByLabelText(/Name/)
    const descInput = within(form).getByLabelText(/Description/)

    fireEvent.change(slugInput, { target: { value: 'Bad Slug!' } })
    expect(within(form).getByRole('alert')).toHaveTextContent(/lowercase letters/)
    expect(screen.getByTestId('catalog-save-type-button')).toBeDisabled()

    fireEvent.change(nameInput, { target: { value: 'Runbooks' } })
    fireEvent.change(slugInput, { target: { value: 'service' } })
    expect(within(form).getByRole('alert')).toHaveTextContent('A type with this slug already exists.')
    expect(screen.getByTestId('catalog-save-type-button')).toBeDisabled()

    fireEvent.change(slugInput, { target: { value: 'runbook' } })
    fireEvent.change(descInput, { target: { value: 'Incident procedures' } })
    fireEvent.click(screen.getByTestId('catalog-save-type-button'))

    await waitFor(() => {
      expect(contractApi).toHaveBeenCalledWith(
        'PUT /catalog/types/{slug}',
        '/v1/catalog/types/runbook',
        { name: 'Runbooks', description: 'Incident procedures' },
        expect.objectContaining({ guard: expect.any(Function) }),
      )
    })
    expect(await screen.findByTestId('catalog-type-runbook')).toBeInTheDocument()
    expect(screen.queryByTestId('catalog-sync-form')).toBeNull()
  })

  it('validates declarative sync JSON client-side and renders server sync summary on success', async () => {
    mockDefaultCatalog({
      'PUT /catalog/types/{slug}/entries/sync': (path, request) => {
        expect(path).toBe('/v1/catalog/types/service/entries/sync')
        expect(request).toEqual({
          entries: [
            {
              externalKey: 'payments',
              name: 'Payments API',
              attributes: { tier: 'tier-1' },
              links: [{ relation: 'owned_by', targetType: 'team', targetKey: 'checkout' }],
            },
          ],
          pruneMissing: true,
        })
        return {
          typeSlug: 'service',
          upserted: 1,
          pruned: 2,
          prunedInboundLinks: 3,
          reassigned: 0,
          links: 1,
          redactedFields: 1,
        }
      },
    })

    renderPanel()
    await screen.findByTestId('catalog-entry-payments')

    fireEvent.click(screen.getByTestId('catalog-sync-toggle-button'))
    const jsonInput = screen.getByTestId('catalog-sync-json-input')

    // Invalid JSON rejected before any network call.
    fireEvent.change(jsonInput, { target: { value: '{not-valid-json' } })
    fireEvent.click(screen.getByTestId('catalog-sync-submit-button'))
    expect(screen.getByRole('alert')).toHaveTextContent(/Invalid JSON/)
    expect(contractApi).not.toHaveBeenCalledWith(
      'PUT /catalog/types/{slug}/entries/sync',
      expect.anything(),
      expect.anything(),
      expect.anything(),
    )

    // Non-array JSON rejected client-side.
    fireEvent.change(jsonInput, { target: { value: '{"externalKey":"payments"}' } })
    fireEvent.click(screen.getByTestId('catalog-sync-submit-button'))
    expect(screen.getByRole('alert')).toHaveTextContent('Entries payload must be a JSON array.')

    // An empty batch cannot prune.
    fireEvent.change(jsonInput, { target: { value: '[]' } })
    fireEvent.click(screen.getByTestId('catalog-sync-prune-checkbox'))
    fireEvent.click(screen.getByTestId('catalog-sync-submit-button'))
    expect(screen.getByRole('alert')).toHaveTextContent('Add at least one entry, or turn off pruning.')

    // Valid batch with pruneMissing checked succeeds and prints server summary.
    fireEvent.change(jsonInput, {
      target: {
        value: JSON.stringify([
          {
            externalKey: 'payments',
            name: 'Payments API',
            attributes: { tier: 'tier-1' },
            links: [{ relation: 'owned_by', targetType: 'team', targetKey: 'checkout' }],
          },
        ]),
      },
    })
    fireEvent.click(screen.getByTestId('catalog-sync-submit-button'))

    const pruneConfirm = await screen.findByRole('alertdialog')
    expect(pruneConfirm).toHaveTextContent('This sync removes 1 api entry from service that is not in the batch.')
    fireEvent.click(within(pruneConfirm).getByTestId('confirm-dialog-cancel'))
    await waitFor(() => expect(screen.queryByRole('alertdialog')).toBeNull())
    expect(contractApi).not.toHaveBeenCalledWith(
      'PUT /catalog/types/{slug}/entries/sync', expect.anything(), expect.anything(), expect.anything(),
    )

    fireEvent.click(screen.getByTestId('catalog-sync-submit-button'))
    fireEvent.click(await screen.findByTestId('confirm-dialog-confirm'))

    const summary = await screen.findByTestId('catalog-sync-summary')
    expect(summary).toHaveTextContent('Synced service: 1 upserted, 2 pruned, 1 links.')
    expect(summary).toHaveTextContent('3 links pointing to pruned entries were removed.')
    expect(summary).toHaveTextContent('1 sensitive field was redacted.')
    expect(contractApi).not.toHaveBeenCalledWith(
      'PUT /catalog/types/{slug}/entries/sync',
      expect.anything(),
      expect.objectContaining({ entries: [] }),
      expect.anything(),
    )
  })

  it('shows the server rejection reason and resets the sync form when the type changes', async () => {
    mockDefaultCatalog({
      'GET /catalog/types': () => ({ types: [{ ...SERVICE_TYPE, entryCount: 750 }, TEAM_TYPE] }),
      'PUT /catalog/types/{slug}/entries/sync': () => {
        throw new ApiError('entries[1]: invalid catalog input: duplicate externalKey "payments" in sync batch', {
          code: 'catalog_sync_invalid',
          statusCode: 400,
        })
      },
    })

    renderPanel()
    await screen.findByTestId('catalog-entry-payments')
    expect(screen.getByTestId('catalog-entries-truncated')).toHaveTextContent('Showing 2 of 750 entries.')

    fireEvent.click(screen.getByTestId('catalog-sync-toggle-button'))
    fireEvent.change(screen.getByTestId('catalog-sync-json-input'), {
      target: { value: '[{"externalKey":"payments","name":"A"},{"externalKey":"payments","name":"B"}]' },
    })
    fireEvent.click(screen.getByTestId('catalog-sync-prune-checkbox'))
    fireEvent.click(screen.getByTestId('catalog-sync-submit-button'))
    expect(await screen.findByRole('alertdialog')).toHaveTextContent(
      'This sync can remove up to 749 api entries from service that are not in the batch.',
    )
    fireEvent.click(screen.getByTestId('confirm-dialog-confirm'))
    expect(await screen.findByRole('alert')).toHaveTextContent('duplicate externalKey "payments"')

    fireEvent.click(screen.getByTestId('catalog-type-team'))
    await screen.findByTestId('catalog-entry-checkout')
    fireEvent.click(screen.getByTestId('catalog-sync-toggle-button'))
    expect(screen.getByTestId('catalog-sync-json-input')).toHaveValue('')
    expect(screen.getByTestId('catalog-sync-prune-checkbox')).not.toBeChecked()
  })

  it('always confirms a pruning sync and waits for the type entries to load', async () => {
    let releaseTeam: () => void = () => {}
    mockDefaultCatalog({
      'GET /catalog/types/{slug}/entries': (path) => {
        if (!path.includes('/team/entries')) return { type: SERVICE_TYPE, entries: SERVICE_ENTRIES }
        return new Promise((resolve) => {
          releaseTeam = () => resolve({ type: TEAM_TYPE, entries: TEAM_ENTRIES })
        })
      },
    })

    renderPanel()
    await screen.findByTestId('catalog-entry-payments')
    fireEvent.click(screen.getByTestId('catalog-type-team'))
    fireEvent.click(screen.getByTestId('catalog-sync-toggle-button'))
    fireEvent.change(screen.getByTestId('catalog-sync-json-input'), {
      target: { value: '[{"externalKey":"checkout","name":"Checkout Team"}]' },
    })
    fireEvent.click(screen.getByTestId('catalog-sync-prune-checkbox'))
    expect(screen.getByTestId('catalog-sync-submit-button')).toBeDisabled()

    releaseTeam()
    await screen.findByTestId('catalog-entry-checkout')
    fireEvent.click(screen.getByTestId('catalog-sync-submit-button'))
    const dialog = await screen.findByRole('alertdialog')
    expect(dialog).toHaveTextContent('This sync may remove api entries from team that are not in the batch.')
    fireEvent.click(within(dialog).getByTestId('confirm-dialog-cancel'))
    await waitFor(() => expect(screen.queryByRole('alertdialog')).toBeNull())
    expect(contractApi).not.toHaveBeenCalledWith(
      'PUT /catalog/types/{slug}/entries/sync', expect.anything(), expect.anything(), expect.anything(),
    )
  })

  it('offers to take over entries another source owns and reports them', async () => {
    const syncRequests: unknown[] = []
    mockDefaultCatalog({
      'PUT /catalog/types/{slug}/entries/sync': (_path, request) => {
        syncRequests.push(request)
        if (!(request as { reassignSource?: boolean }).reassignSource) {
          throw new ApiError('entries owned by another source: payments (terraform) and 2 more', {
            code: 'catalog_source_conflict',
            params: { owners: [{ externalKey: 'payments', source: 'terraform' }], total: 3 },
            statusCode: 409,
          })
        }
        return {
          typeSlug: 'service', upserted: 3, pruned: 0, prunedInboundLinks: 0, reassigned: 3, links: 0, redactedFields: 0,
        }
      },
    })

    renderPanel()
    await screen.findByTestId('catalog-entry-payments')
    fireEvent.click(screen.getByTestId('catalog-sync-toggle-button'))
    fireEvent.change(screen.getByTestId('catalog-sync-json-input'), {
      target: { value: '[{"externalKey":"payments","name":"Payments API"}]' },
    })
    fireEvent.click(screen.getByTestId('catalog-sync-submit-button'))
    fireEvent.click(await screen.findByTestId('confirm-dialog-cancel'))
    expect(await screen.findByRole('alert')).toHaveTextContent('3 entries in this batch belong to another source.')

    fireEvent.click(screen.getByTestId('catalog-sync-submit-button'))
    const dialog = await screen.findByRole('alertdialog')
    expect(dialog).toHaveTextContent('3 entries in this batch belong to another source.')
    expect(dialog).toHaveTextContent('payments (terraform)')
    expect(dialog).toHaveTextContent('and 2 more')
    fireEvent.click(within(dialog).getByRole('button', { name: 'Take over' }))

    const summary = await screen.findByTestId('catalog-sync-summary')
    expect(summary).toHaveTextContent('3 entries taken over from another source.')
    expect(syncRequests).toHaveLength(3)
    expect(syncRequests[2]).toEqual({ ...(syncRequests[1] as object), reassignSource: true })
  })

  it('renders not-found and cycle-detected states from 2-hop lookup', async () => {
    mockDefaultCatalog({
      'GET /catalog/lookup': (path) => {
        expect(path).toBe('/v1/catalog/lookup?type=service&key=billing&path=owned_by.escalates_to.slack')
        return {
          found: false,
          type: 'service',
          key: 'billing',
          resolvedKey: null,
          path: 'owned_by.escalates_to.slack',
          hops: 2,
          cycleDetected: true,
          entry: null,
          value: null,
        }
      },
    })

    signIn('viewer', ['workflows.read'])
    renderPanel()
    await screen.findByTestId('catalog-type-service')

    fireEvent.change(screen.getByTestId('catalog-lookup-key-input'), { target: { value: 'billing' } })
    fireEvent.change(screen.getByTestId('catalog-lookup-path-input'), {
      target: { value: 'owned_by.escalates_to.slack' },
    })
    fireEvent.click(screen.getByTestId('catalog-lookup-submit-button'))

    const result = await screen.findByTestId('catalog-lookup-result')
    expect(result).toHaveTextContent('Not found')
    expect(result).toHaveTextContent('2 hops')
    expect(screen.getByTestId('catalog-lookup-cycle')).toHaveTextContent('Cycle detected')
    expect(result).toHaveTextContent('No value matched owned_by.escalates_to.slack on service:billing.')
  })
})
