import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import { AuthProvider } from '../auth'
import { useTestData } from '../lib/test-data'
import { useWorkflowStore } from '../store'
import { UserMenu } from './UserMenu'

const initialState = useWorkflowStore.getState()

beforeEach(() => {
  useWorkflowStore.setState({
    ...initialState,
    userId: 'dev-user',
    orgId: 'default',
    authReady: true,
    identityReady: true,
    identityContext: {
      identity: { userId: 'dev-user', email: 'ada@example.com', mode: 'supabase', source: 'web' },
      profile: { name: 'Ada Operator', email: 'ada@example.com' },
      organizations: [{
        id: 'default', name: 'Acme Operations', plan: 'team', role: 'editor', roleBase: 'editor',
        permissions: ['workflows.read'], usable: true, developmentFallback: false, isOwner: false,
      }],
      invitations: [],
      currentOrganizationId: 'default',
      selectionRequired: false,
      needsOrganization: false,
      truncated: false,
      invitationsTruncated: false,
    },
    onboarding: null,
  }, true)
})

describe('<UserMenu /> docs capability', () => {
  it('shows the provider-neutral profile, organization, and actual role', () => {
    render(<UserMenu />)
    const trigger = screen.getByRole('button', { name: /^Open user menu/ })
    expect(trigger).toHaveAttribute('aria-haspopup', 'dialog')
    fireEvent.click(trigger)

    expect(
      screen.getByRole('dialog', { name: 'Account and workspace controls' }),
    ).toBeInTheDocument()
    expect(screen.getAllByText('Ada Operator').length).toBeGreaterThan(0)
    expect(screen.getAllByText('Acme Operations').length).toBeGreaterThan(0)
    expect(screen.getByLabelText('Editor')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: /Sign out/ })).toBeInTheDocument()
  })

  it('shows the build ID from the current HTML shell', () => {
    document.documentElement.dataset.buildId = '7ad05092'
    try {
      render(<UserMenu />)
      fireEvent.click(screen.getByRole('button', { name: /^Open user menu/ }))
      expect(screen.getByText('build 7ad05092')).toBeInTheDocument()
    } finally {
      delete document.documentElement.dataset.buildId
    }
  })

  it('closes with Escape and restores focus to the menu trigger', async () => {
    render(<UserMenu />)
    const trigger = screen.getByRole('button', { name: /^Open user menu/ })
    trigger.focus()
    fireEvent.click(trigger)
    expect(screen.getByRole('dialog', { name: 'Account and workspace controls' })).toBeInTheDocument()

    fireEvent.keyDown(document, { key: 'Escape' })

    expect(screen.queryByRole('dialog', { name: 'Account and workspace controls' })).not.toBeInTheDocument()
    await waitFor(() => expect(screen.getByRole('button', { name: /^Open user menu/ })).toHaveFocus())
  })

  it('omits the Docs item when no URL is configured', () => {
    render(<UserMenu />)
    fireEvent.click(screen.getByRole('button', { name: /^Open user menu/ }))
    expect(screen.queryByRole('link', { name: 'Docs & changelog' })).not.toBeInTheDocument()
  })

  it('omits the Docs item when the configured value is not safe HTTPS', () => {
    render(<UserMenu docsUrl="javascript:alert(1)" />)
    fireEvent.click(screen.getByRole('button', { name: /^Open user menu/ }))
    expect(screen.queryByRole('link', { name: 'Docs & changelog' })).not.toBeInTheDocument()
  })

  it('renders a safe external Docs link when configured', () => {
    render(<UserMenu docsUrl="https://docs.example.com/start" />)
    fireEvent.click(screen.getByRole('button', { name: /^Open user menu/ }))

    const docs = screen.getByRole('link', { name: 'Docs & changelog' })
    expect(docs).toHaveAttribute('href', 'https://docs.example.com/start')
    expect(docs).toHaveAttribute('target', '_blank')
    expect(docs).toHaveAttribute('rel', 'noopener noreferrer')
  })
})

describe('<UserMenu /> trigger and operator status', () => {
  it('names the person, their role and the workspace, and shows only the avatar when compact', () => {
    const { unmount } = render(<UserMenu />)
    const trigger = screen.getByTestId('user-menu-trigger')
    expect(trigger).toHaveTextContent('Ada Operator Editor')
    expect(trigger.querySelector('.user-menu__trigger-avatar')).toHaveAttribute('data-initials', 'AD')
    expect(trigger).toHaveAccessibleName('Open user menu, Ada Operator, Editor')
    expect(trigger).toHaveAttribute('title', 'Ada Operator · Acme Operations')
    unmount()
    render(<UserMenu compact />)
    const compact = screen.getByTestId('user-menu-trigger')
    expect(compact).toHaveTextContent(/^$/)
    expect(compact.querySelector('.user-menu__trigger-avatar')).toHaveAttribute('data-initials', 'AD')
    expect(compact).toHaveAccessibleName('Open user menu')
  })

  it('carries the operator stream, open dead letters and active runs the status bar used to show', () => {
    render(<UserMenu operator={{ stream: 'connected', dlq: 2, activeRuns: 1 }} />)
    fireEvent.click(screen.getByRole('button', { name: /^Open user menu/ }))
    const footer = screen.getByTestId('user-menu-operator')
    expect(footer).toHaveTextContent('Live · operator online')
    expect(footer).toHaveTextContent('DLQ 2')
    expect(footer).toHaveTextContent('Active runs 1')
  })

  it('leaves out counts the viewer may not read', () => {
    render(<UserMenu operator={{ stream: 'idle', dlq: null, activeRuns: null }} />)
    fireEvent.click(screen.getByRole('button', { name: /^Open user menu/ }))
    const footer = screen.getByTestId('user-menu-operator')
    expect(footer).toHaveTextContent(/^Idle · nothing running$/)
  })
})

describe('<UserMenu /> admin shortcuts', () => {
  function signInWith(roleBase: 'editor' | 'admin') {
    const context = useWorkflowStore.getState().identityContext!
    useWorkflowStore.setState({
      identityContext: {
        ...context,
        organizations: [{ ...context.organizations[0], roleBase, permissions: ['credentials.write', 'org.config.write'] }],
      },
    })
  }

  it('offers key rotation and budget only at the admin rank their routes require', () => {
    signInWith('editor')
    const { unmount } = render(<UserMenu />)
    fireEvent.click(screen.getByRole('button', { name: /^Open user menu/ }))
    expect(screen.queryByRole('button', { name: 'Rotate key' })).toBeNull()
    expect(screen.queryByRole('button', { name: 'Set budget' })).toBeNull()
    unmount()

    signInWith('admin')
    render(<UserMenu />)
    fireEvent.click(screen.getByRole('button', { name: /^Open user menu/ }))
    expect(screen.getByRole('button', { name: 'Rotate key' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Set budget' })).toBeInTheDocument()
  })
})

describe('<UserMenu /> workspace switch', () => {
  it('drops pinned and mocked test data from the previous workspace', async () => {
    const context = useWorkflowStore.getState().identityContext!
    useWorkflowStore.setState({ identityContext: { ...context, organizations: [...context.organizations, { ...context.organizations[0], id: 'other', name: 'Other Org' }] } })
    useTestData.getState().setDatum('wf-1', 'fetch', { kind: 'mocked', output: 1 })
    const updateOrg = vi.spyOn(AuthProvider, 'updateOrg').mockResolvedValue({ result: {}, auth: null } as never)
    try {
      render(<UserMenu />)
      fireEvent.click(screen.getByRole('button', { name: /^Open user menu/ }))
      fireEvent.click(screen.getByRole('button', { name: /Other Org/ }))
      await waitFor(() => expect(updateOrg).toHaveBeenCalledWith('other'))
      await waitFor(() => expect(useTestData.getState().pins).toEqual({}))
    } finally {
      updateOrg.mockRestore()
    }
  })
})
