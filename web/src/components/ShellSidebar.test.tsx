import { fireEvent, render, screen } from '@testing-library/react'
import type { ComponentProps } from 'react'
import { describe, expect, it, vi } from 'vitest'
import { ShellSidebar } from './ShellSidebar'

const ALL = ['recovery.read', 'workflows.read', 'runs.read', 'org.config.read', 'members.read', 'credentials.read']

function renderSidebar(overrides: Partial<ComponentProps<typeof ShellSidebar>> = {}) {
  const props: ComponentProps<typeof ShellSidebar> = {
    activeTab: 'home',
    permissions: ALL,
    needsYouCount: null,
    onOpenTab: vi.fn(),
    ...overrides,
  }
  render(<ShellSidebar {...props} />)
  return props
}

describe('<ShellSidebar />', () => {
  it('lists the four destinations with their shortcuts and nothing else', () => {
    renderSidebar()
    const nav = screen.getByRole('navigation', { name: 'Workspace views' })
    expect(nav.querySelectorAll('button')).toHaveLength(4)
    for (const [id, key] of [['home', '1'], ['workflows', '2'], ['activity', '3'], ['settings', '4']]) {
      const item = screen.getByTestId(`shell-nav-${id}`)
      expect(item.querySelector('.shell-sidebar__shortcut')).toHaveAttribute('data-shortcut', `⌘${key}`)
      expect(item).toHaveAttribute('aria-keyshortcuts', `Meta+${key} Control+${key}`)
    }
    expect(screen.queryByRole('searchbox')).toBeNull()
  })

  it('hides destinations the viewer cannot open', () => {
    renderSidebar({ permissions: ['workflows.read'] })
    expect(screen.queryByRole('button', { name: 'Home' })).toBeNull()
    expect(screen.getByRole('button', { name: 'Workflows' })).toBeInTheDocument()
  })

  it('marks an internal section through its destination and opens its first section', () => {
    const { onOpenTab } = renderSidebar({ activeTab: 'recover' })
    expect(screen.getByRole('button', { name: 'Activity' })).toHaveAttribute('aria-current', 'page')
    expect(screen.getByRole('button', { name: 'Home' })).not.toHaveAttribute('aria-current')
    fireEvent.click(screen.getByRole('button', { name: 'Settings' }))
    expect(onOpenTab).toHaveBeenCalledWith('operations')
  })

  it('shows the decisions waiting on the viewer on Home in place of its shortcut', () => {
    renderSidebar({ needsYouCount: 6 })
    const home = screen.getByRole('button', { name: 'Home' })
    expect(screen.getByTestId('shell-nav-home-count')).toHaveTextContent('6')
    expect(home.querySelector('.shell-sidebar__shortcut')).toBeNull()
    expect(home).toHaveAccessibleDescription('6 need you')
  })

  it('keeps the shortcut when nothing waits', () => {
    renderSidebar({ needsYouCount: 0 })
    expect(screen.queryByTestId('shell-nav-home-count')).toBeNull()
    expect(screen.getByTestId('shell-nav-home').querySelector('.shell-sidebar__shortcut')).toHaveAttribute('data-shortcut', '⌘1')
  })
})
