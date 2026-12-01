import { fireEvent, render, screen, within } from '@testing-library/react'
import type { ComponentProps } from 'react'
import { describe, expect, it, vi } from 'vitest'

import { AppWorkspace } from './AppWorkspace'
import type { ActiveTab } from './types'

vi.mock('./components/AuthoringPanel', () => ({ AuthoringPanel: () => null }))
vi.mock('./components/AiStudioPanel', () => ({ AiStudioPanel: () => null }))
vi.mock('./components/BudgetBlockedBanner', () => ({ BudgetBlockedBanner: () => null }))
vi.mock('./components/CanvasWorkspace', () => ({
  CanvasWorkspace: () => null,
  RunObservationWorkspace: () => null,
}))
vi.mock('./components/UserMenu', () => ({ UserMenu: () => null }))
vi.mock('./components/WorkflowHealthBadge', () => ({ WorkflowHealthBadge: () => null }))
vi.mock('./components/WorkflowReadinessBadge', () => ({
  ReadinessSummary: () => null,
  useWorkflowReadiness: () => ({ result: null, loading: false, error: false }),
}))
const needsYou = vi.hoisted(() => ({ count: null as number | null }))
vi.mock('./hooks/useNeedsYou', () => ({
  useNeedsYou: () => needsYou.count === null
    ? { status: 'loading', inbox: null }
    : { status: 'ready', inbox: { items: Array.from({ length: needsYou.count }, (_, i) => ({ id: `d${i}` })), decidedToday: { since: '', byYou: 0, byOthers: 0 } } },
  needsYouCount: (read: { status: string; inbox: { items: unknown[] } | null }) => read.inbox?.items.length ?? null,
}))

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
      aiHealth: null,
      streamStatus: 'idle',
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

describe('<AppWorkspace /> chrome', () => {
  it.each<ActiveTab>(['inspector', 'ai-studio'])('gives the Builder the full width on %s, led back through the Workflows crumb', (tab) => {
    const onOpenTab = vi.fn()
    const { container } = renderWorkspace(tab, onOpenTab)

    expect(container.querySelector('#workspace-sidebar')).toBeNull()
    expect(container.querySelector('.mobile-nav-trigger')).toBeNull()
    expect(container.querySelector('.workspace-grid')).toHaveClass('workspace-grid--no-sidebar')
    const banner = screen.getByRole('banner')
    expect(within(banner).queryByRole('navigation', { name: 'Workflows sections' })).toBeNull()
    for (const id of ['builder-validate', 'builder-test-draft', 'builder-save', 'builder-run']) {
      expect(within(banner).getByTestId(id)).toBeInTheDocument()
    }
    fireEvent.click(within(banner).getByTestId('builder-breadcrumb-workflows'))
    expect(onOpenTab).toHaveBeenCalledWith('workflows')
  })

  it('keeps every other view on the sidebar, with its sections under the top bar', async () => {
    renderWorkspace('templates')

    const nav = await screen.findByRole('navigation', { name: 'Workflows sections' })
    expect(within(nav).getByRole('button', { name: 'Templates' })).toHaveAttribute('aria-current', 'page')
    expect(screen.getByRole('banner')).not.toContainElement(nav)
    expect(screen.getByTestId('shell-nav-workflows')).toHaveAttribute('aria-current', 'page')
    expect(screen.queryByTestId('top-bar-needs-you')).toBeNull()
  })

  it.each<[ActiveTab, string]>([
    ['home', 'defaultHome'],
    ['templates', 'WorkflowsTemplates'],
  ])('names the organization only on Home (%s)', (tab, crumbs) => {
    renderWorkspace(tab)
    expect(screen.getByRole('navigation', { name: 'Workflow status' })).toHaveTextContent(new RegExp(`^${crumbs}$`))
  })

  it('shows the decisions waiting on the viewer in the top bar and on Home, and opens Home', () => {
    needsYou.count = 6
    const onOpenTab = vi.fn()
    renderWorkspace('templates', onOpenTab, { permissions: ['workflows.read', 'recovery.read'] })

    const chip = screen.getByTestId('top-bar-needs-you')
    expect(chip).toHaveTextContent('6 need you')
    expect(screen.getByTestId('shell-nav-home-count')).toHaveTextContent('6')
    expect(screen.getByTestId('shell-nav-home')).toHaveAccessibleDescription('6 need you')
    fireEvent.click(chip)
    expect(onOpenTab).toHaveBeenCalledWith('home')
    needsYou.count = null
  })

  it('leaves the count to the sidebar and the hero on Home, without the top bar chip', () => {
    needsYou.count = 6
    renderWorkspace('home', vi.fn(), { permissions: ['workflows.read', 'recovery.read'] })
    expect(screen.queryByTestId('top-bar-needs-you')).toBeNull()
    expect(screen.getByTestId('shell-nav-home-count')).toHaveTextContent('6')
    needsYou.count = null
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
