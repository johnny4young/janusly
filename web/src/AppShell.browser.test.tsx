import { render, screen, within } from '@testing-library/react'
import type { ComponentProps } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { page } from 'vitest/browser'

import { AppWorkspace } from './AppWorkspace'

vi.mock('./components/RightPanel', () => ({ RightPanel: () => null }))
vi.mock('./components/RecoveryCenterPanel', () => ({ RecoveryCenterPanel: () => null }))
vi.mock('./components/recovery-center/HomeWorkingNow', () => ({ HomeWorkingNow: () => <section data-testid="home-working-now" /> }))
vi.mock('./components/BudgetBlockedBanner', () => ({ BudgetBlockedBanner: () => null }))
vi.mock('./components/UserMenu', () => ({ UserMenu: () => <button type="button" style={{ width: 28, height: 28 }}>AR</button> }))
vi.mock('./hooks/useNeedsYou', () => ({
  useNeedsYou: () => ({ status: 'ready', inbox: { items: [{ id: 'a' }, { id: 'b' }, { id: 'c' }], decidedToday: { since: '', byYou: 0, byOthers: 0 } } }),
  needsYouCount: () => 3,
}))

const PERMISSIONS = ['workflows.read', 'runs.read', 'credentials.read', 'org.config.write', 'recovery.read']

function renderShell(activeTab = 'credentials') {
  const props = {
    activeTab,
    permissions: PERMISSIONS,
    header: {
      environment: 'sandbox', organizationLabel: 'default', workflowName: 'Draft', workflowSaved: false, workflowId: 'draft',
      workflowVersion: null, aiHealth: null, streamStatus: 'idle', openRecoveryCount: 0, activeRunCount: 0,
    },
    rightPanel: { authoring: {}, catalog: { templates: [], solutionPacks: [], credentials: [] }, execution: { deadLetters: [] }, navigation: { onOpenTab: vi.fn() } },
    canvas: { activated: false, workflowId: 'draft', nodes: [], edges: [] },
    home: {}, runNodes: [], runInput: null, palette: { visible: false }, shortcutsOpen: false, snippetMenuOpen: false, onOpenTab: vi.fn(),
  } as unknown as ComponentProps<typeof AppWorkspace>
  return render(<AppWorkspace {...props} />)
}

const visible = (element: Element) => {
  const box = element.getBoundingClientRect()
  return box.width > 1 && box.height > 1 && getComputedStyle(element).visibility !== 'hidden'
}

afterEach(async () => {
  await page.viewport(1440, 900)
})

describe('responsive shell (browser)', () => {
  it('keeps the full sidebar and the worded chips on a desktop', async () => {
    await page.viewport(1440, 900)
    renderShell()
    const bar = screen.getByRole('banner')
    expect(document.getElementById('workspace-sidebar')!.getBoundingClientRect().width).toBe(208)
    expect(visible(screen.getByTestId('mobile-nav-trigger'))).toBe(false)
    expect(within(bar).getByText('3 need you')).toSatisfy(visible)
    expect(within(bar).getByText('Quick jump')).toSatisfy(visible)
  })

  it('folds the sidebar to icons with shortcuts and the count at tablet width, and compacts the bar', async () => {
    await page.viewport(768, 1024)
    renderShell()
    const sidebar = document.getElementById('workspace-sidebar')!
    expect(sidebar.getBoundingClientRect().width).toBeLessThanOrEqual(72)
    expect(screen.getByTestId('shell-nav-workflows').querySelector('.shell-sidebar__label')!).not.toSatisfy(visible)
    expect(screen.getByTestId('shell-nav-workflows').querySelector('kbd')!).toSatisfy(visible)
    expect(screen.getByTestId('shell-nav-home-count')).toSatisfy(visible)
    expect(screen.getByTestId('shell-nav-workflows')).toHaveAccessibleName('Workflows')
    expect(document.querySelector('.workspace-main')!.getBoundingClientRect().left).toBeLessThanOrEqual(73)

    const bar = screen.getByRole('banner')
    const chip = screen.getByTestId('top-bar-needs-you')
    expect(within(chip).getByText('3 need you')).not.toSatisfy(visible)
    expect(chip.querySelector('.top-bar-needs-you__count')).toSatisfy(visible)
    expect(chip).toHaveAccessibleName('Open Home — 3 decisions wait on you')
    expect(within(bar).getByText('Quick jump')).not.toSatisfy(visible)
    expect(bar.getBoundingClientRect().height).toBe(54)
  })

  it('mounts Working now beside the full sidebar and in the drawer, never on the rail', async () => {
    // Desktop first, so the lazy card is loaded and the rail check cannot pass by still loading.
    await page.viewport(1440, 900)
    const desktop = renderShell('home')
    expect(await screen.findByTestId('home-working-now')).toBeInTheDocument()
    desktop.unmount()

    await page.viewport(768, 1024)
    const rail = renderShell('home')
    expect(screen.getByTestId('shell-nav-home')).toBeInTheDocument()
    expect(screen.queryByTestId('home-working-now')).toBeNull()
    rail.unmount()

    await page.viewport(375, 812)
    renderShell('home')
    expect(await screen.findByTestId('home-working-now')).toBeInTheDocument()
  })

  it('opens the sidebar as a drawer from a one-row bar on a phone, keeping the page crumb whole', async () => {
    await page.viewport(375, 812)
    renderShell()
    const bar = screen.getByRole('banner')
    const trigger = within(bar).getByTestId('mobile-nav-trigger')
    expect(trigger).toSatisfy(visible)
    expect(trigger).toHaveAccessibleName('Navigation')
    expect(document.getElementById('workspace-sidebar')!.getBoundingClientRect().right).toBeLessThanOrEqual(0)
    expect(bar.getBoundingClientRect().height).toBe(54)
    expect(bar.scrollWidth).toBeLessThanOrEqual(bar.clientWidth)
    expect(document.querySelector('.workspace-main')!.getBoundingClientRect().top).toBe(54)

    // The parent crumb gives way; the page name sits between the brand and the actions.
    expect(within(bar).getByText('Settings')).not.toSatisfy(visible)
    const brand = bar.querySelector('.brand-mark-lockup')!.getBoundingClientRect()
    const actions = bar.querySelector('.top-bar-right')!.getBoundingClientRect()
    const crumb = screen.getByTestId('workspace-breadcrumb-section')
    expect(crumb).toHaveTextContent('Connections')
    expect(crumb.getBoundingClientRect().left).toBeGreaterThanOrEqual(brand.right)
    expect(crumb.getBoundingClientRect().right).toBeLessThanOrEqual(actions.left)
    expect(crumb.scrollWidth).toBeLessThanOrEqual(crumb.clientWidth)
  })
})
