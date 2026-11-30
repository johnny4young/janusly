import { fireEvent, render, screen, within } from '@testing-library/react'
import type { ComponentProps } from 'react'
import { describe, expect, it, vi } from 'vitest'

import { AppWorkspace, streamStatusLabelKey, type StreamStatus } from './AppWorkspace'
import type { ActiveTab } from './types'

vi.mock('./components/AuthoringPanel', () => ({ AuthoringPanel: () => null }))
vi.mock('./components/AiStudioPanel', () => ({ AiStudioPanel: () => null }))
vi.mock('./components/BuilderSidebar', () => ({ BuilderSidebar: () => null }))
vi.mock('./components/BudgetBlockedBanner', () => ({ BudgetBlockedBanner: () => null }))
vi.mock('./components/CanvasWorkspace', () => ({
  CanvasWorkspace: () => null,
  RunObservationWorkspace: () => null,
}))
vi.mock('./components/UserMenu', () => ({ UserMenu: () => null }))
vi.mock('./components/WorkflowHealthBadge', () => ({ WorkflowHealthBadge: () => null }))
vi.mock('./components/WorkflowReadinessBadge', () => ({ WorkflowReadinessBadge: () => null }))

function renderWorkspace(activeTab: ActiveTab, onOpenTab = vi.fn(), extra: Record<string, unknown> = {}) {
  const props = {
    activeTab,
    permissions: ['workflows.read', 'workflows.write'],
    header: {
      environment: 'sandbox',
      organizationLabel: 'default',
      workflowName: 'Draft',
      workflowSaved: false,
      workflowId: 'draft',
      workflowVersion: null,
      workflowRunsCount: 0,
      aiHealth: null,
      streamStatus: 'idle',
      recoveryPosture: 'clear',
      recoveryBlockerCount: 0,
      openRecoveryCount: 0,
      activeRunCount: 0,
    },
    rightPanel: {
      authoring: {},
      catalog: { templates: [], solutionPacks: [], credentials: [] },
      execution: { deadLetters: [] },
      navigation: { onOpenTab },
    },
    canvas: { activated: false, workflowId: 'draft', nodes: [], edges: [] },
    home: {},
    runNodes: [],
    runInput: null,
    palette: { visible: false },
    shortcutsOpen: false,
    snippetMenuOpen: false,
    onOpenTab,
    ...extra,
  } as unknown as ComponentProps<typeof AppWorkspace>
  return render(<AppWorkspace {...props} />)
}

describe('<AppWorkspace /> section navigation', () => {
  it.each<ActiveTab>(['inspector', 'ai-studio'])('puts the sections in the top bar on %s', async (tab) => {
    const onOpenTab = vi.fn()
    renderWorkspace(tab, onOpenTab)

    const banner = screen.getByRole('banner')
    const nav = await within(banner).findByRole('navigation', { name: 'Workflows sections' })
    expect(nav).toHaveAttribute('data-testid', 'workspace-section-nav')
    expect(banner).toHaveClass('top-bar--authoring')

    const build = within(nav).getByRole('button', { name: 'Build' })
    expect(build).toHaveAttribute('aria-current', 'page')
    fireEvent.click(within(nav).getByRole('button', { name: 'Templates' }))
    expect(onOpenTab).toHaveBeenCalledWith('templates')
  })

  it('keeps the header row of every other view out of the top bar', async () => {
    renderWorkspace('templates')

    const nav = await screen.findByRole('navigation', { name: 'Workflows sections' })
    expect(within(nav).getByRole('button', { name: 'Templates' })).toHaveAttribute('aria-current', 'page')
    const banner = screen.getByRole('banner')
    expect(banner).not.toHaveClass('top-bar--authoring')
    expect(banner).not.toContainElement(nav)
  })
})

describe('<AppWorkspace /> run page', () => {
  it('shows an open run as a flat full-width page named last in the breadcrumb, leading back to Runs', async () => {
    const onCloseRun = vi.fn()
    const { container } = renderWorkspace('runs', vi.fn(), {
      observedRun: { id: 'c3685b92-0b93-4dab-b752-d9bcc46d0a06', status: 'running' },
      onCloseRun,
    })

    const crumb = screen.getByTestId('workspace-breadcrumb-run')
    expect(crumb).toHaveTextContent('c3685b92')
    expect(crumb).toHaveAttribute('aria-current', 'page')
    expect(crumb).toHaveAttribute('title', 'c3685b92-0b93-4dab-b752-d9bcc46d0a06')
    const page = container.querySelector('[data-layout="contextual"]')
    expect(page).toHaveAttribute('data-page', 'run')

    fireEvent.click(screen.getByRole('button', { name: 'Runs' }))
    expect(onCloseRun).toHaveBeenCalledOnce()
  })

  it('keeps Runs a plain location while the list shows', () => {
    const { container } = renderWorkspace('runs')
    expect(screen.queryByTestId('workspace-breadcrumb-run')).not.toBeInTheDocument()
    expect(screen.getByTestId('workspace-breadcrumb-section').tagName).toBe('B')
    expect(container.querySelector('[data-page="run"]')).toBeNull()
  })

  it.each(['operations', 'credentials', 'members', 'marketplace'] as const)('gives the Settings page %s the full width', (tab) => {
    const { container } = renderWorkspace(tab)
    expect(container.querySelector('[data-layout="contextual"]')).toHaveAttribute('data-page', 'settings')
  })
})

describe('streamStatusLabelKey', () => {
  it.each<[StreamStatus, string]>([
    ['idle', 'statusBar.operatorIdle'],
    ['connecting', 'statusBar.operatorConnecting'],
    ['connected', 'statusBar.operatorOnline'],
    ['closed', 'statusBar.operatorOffline'],
    ['error', 'statusBar.operatorOffline'],
  ])('maps %s without describing a resting system as offline', (status, expected) => {
    expect(streamStatusLabelKey(status)).toBe(expected)
  })
})
