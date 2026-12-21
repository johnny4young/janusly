/** The four global destinations. Workflow actions live in the Builder's top bar. */

import { useId, type ReactNode } from 'react'
import { Activity, Home, Settings2, Workflow } from 'lucide-react'

import { useT } from '../i18n'
import type { ActiveTab } from '../types'
import {
  WORKSPACE_DESTINATION_DEFINITIONS,
  canOpenWorkspaceDestination,
  resolveWorkspaceDestinationTarget,
  workspaceDestinationForTab,
  type WorkspaceDestination,
} from '../workspace-locations'

const DESTINATION_ICONS: Record<WorkspaceDestination, ReactNode> = {
  home: <Home size={16} />,
  workflows: <Workflow size={16} />,
  activity: <Activity size={16} />,
  settings: <Settings2 size={16} />,
}

export function ShellSidebar({
  activeTab,
  permissions,
  needsYouCount,
  onOpenTab,
  footer,
}: {
  activeTab: ActiveTab
  permissions: readonly string[]
  /** Decisions waiting on the viewer, shown on Home in place of its shortcut. */
  needsYouCount: number | null
  onOpenTab: (tab: ActiveTab) => void
  /** Destination-specific content pinned under the list. */
  footer?: ReactNode
}) {
  const { t } = useT()
  const countId = useId()
  const current = workspaceDestinationForTab(activeTab)

  return (
    <div className="shell-sidebar">
      <nav aria-label={t('sidebar.workspaceViews')}>
      <ul className="shell-sidebar__list">
        {WORKSPACE_DESTINATION_DEFINITIONS.filter((destination) => canOpenWorkspaceDestination(destination.id, permissions)).map((destination) => {
          const label = t(destination.labelKey)
          const active = current === destination.id
          const target = resolveWorkspaceDestinationTarget(destination.id, permissions)
          const count = destination.id === 'home' && needsYouCount ? needsYouCount : 0
          return (
            <li key={destination.id}>
              <button
                type="button"
                className="shell-sidebar__item"
                data-active={active ? 'true' : 'false'}
                aria-current={active ? 'page' : undefined}
                aria-label={label}
                aria-keyshortcuts={`Meta+${destination.shortcut.slice(1)} Control+${destination.shortcut.slice(1)}`}
                aria-describedby={count > 0 ? countId : undefined}
                onClick={() => { if (target) onOpenTab(target) }}
                data-mobile-nav-close="true"
                data-testid={`shell-nav-${destination.id}`}
                title={`${label} — ${t(destination.helperKey)}`}
              >
                <span className="shell-sidebar__icon" aria-hidden="true">{DESTINATION_ICONS[destination.id]}</span>
                <span className="shell-sidebar__label">{label}</span>
                {count > 0 ? (
                  <span className="shell-sidebar__count" data-testid="shell-nav-home-count">
                    <span className="shell-sidebar__count-value" data-count={count} aria-hidden="true" />
                    <span id={countId} className="we-sr-only">{t('topbar.needsYou', { count })}</span>
                  </span>
                ) : (
                  <kbd className="shell-sidebar__shortcut" data-shortcut={destination.shortcut} aria-hidden="true" />
                )}
              </button>
            </li>
          )
        })}
      </ul>
      </nav>
      {footer && <div className="shell-sidebar__footer">{footer}</div>}
    </div>
  )
}
