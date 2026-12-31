/**
 * Top-level chrome — the top bar over a sidebar, main area and optional right
 * panel. The Builder has no sidebar and uses the full width. The toast
 * renderer is mounted here so any component can dispatch toasts.
 */

import React, { useEffect, useRef, useState } from 'react'
import { Menu, X } from 'lucide-react'
import { ToastRenderer } from './components/ToastRenderer'
import { useDialogFocusTrap } from './hooks/useDialogFocusTrap'
import { MOBILE_WORKSPACE_QUERY, useMediaQuery } from './hooks/useMediaQuery'
import { useT } from './i18n'

/**
 * The optional `overlay` slot mounts above the workspace (modal dialogs,
 * full-screen confirms) without forcing each caller to portal into the
 * document body.
 */
export function Layout({ sidebar, main, panel, header, overlay }: {
  /** `null` hides the sidebar and its mobile drawer. */
  sidebar: React.ReactNode
  main: React.ReactNode
  /** When `null` / `undefined` / `false`, the right panel is hidden and
   *  the main area expands across its column. The Recovery Center relies
   *  on this to feel like a true hero landing page instead of a sidebar
   *  fragment. */
  panel: React.ReactNode | null
  header?: React.ReactNode
  overlay?: React.ReactNode
}) {
  const { t } = useT()
  const hasPanel = panel !== null && panel !== undefined && panel !== false
  const hasSidebar = sidebar !== null && sidebar !== undefined && sidebar !== false
  const isMobile = useMediaQuery(MOBILE_WORKSPACE_QUERY)
  const [mobileNavOpen, setMobileNavOpen] = useState(false)
  const mobileNavRef = useRef<HTMLDivElement | null>(null)
  useDialogFocusTrap(mobileNavRef, { active: isMobile && mobileNavOpen, initialFocus: true })

  useEffect(() => {
    if (!isMobile || !hasSidebar) setMobileNavOpen(false)
  }, [isMobile, hasSidebar])

  useEffect(() => {
    if (!isMobile || !mobileNavOpen) return
    const previousOverflow = document.body.style.overflow
    document.body.style.overflow = 'hidden'
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault()
        setMobileNavOpen(false)
      }
    }
    document.addEventListener('keydown', onKeyDown)
    return () => {
      document.removeEventListener('keydown', onKeyDown)
      document.body.style.overflow = previousOverflow
    }
  }, [isMobile, mobileNavOpen])

  const closeMobileNavigation = () => setMobileNavOpen(false)

  return (
    <div className={hasSidebar ? 'app-shell' : 'app-shell app-shell--no-sidebar'}>
      {(header || hasSidebar) && (
        <header className="top-bar">
          {/* Phones open the sidebar as a drawer from the bar itself; wider screens hide the trigger. */}
          {hasSidebar && (
            <button
              type="button"
              className="mobile-nav-trigger"
              aria-controls="workspace-sidebar"
              aria-expanded={mobileNavOpen}
              aria-label={t('layout.mobileNav.open')}
              title={t('layout.mobileNav.open')}
              onClick={() => setMobileNavOpen(true)}
              data-testid="mobile-nav-trigger"
            >
              <Menu size={18} aria-hidden="true" />
            </button>
          )}
          {header}
        </header>
      )}

      {isMobile && mobileNavOpen && (
        <div
          className="mobile-nav-backdrop"
          aria-hidden="true"
          data-testid="mobile-nav-backdrop"
          onMouseDown={closeMobileNavigation}
        />
      )}

      <div className={[
        'workspace-grid',
        !hasPanel && 'workspace-grid--no-panel',
        !hasSidebar && 'workspace-grid--no-sidebar',
      ].filter(Boolean).join(' ')}>
        {hasSidebar && <div
          ref={mobileNavRef}
          id="workspace-sidebar"
          className={`workspace-sidebar ${mobileNavOpen ? 'workspace-sidebar--mobile-open' : ''}`}
          role={isMobile ? 'dialog' : undefined}
          aria-modal={isMobile && mobileNavOpen ? true : undefined}
          aria-label={isMobile ? t('layout.mobileNav.label') : undefined}
          aria-hidden={isMobile && !mobileNavOpen ? true : undefined}
          inert={isMobile && !mobileNavOpen}
          onClick={(event) => {
            if (!isMobile || !mobileNavOpen) return
            const target = event.target as HTMLElement
            if (target.closest('[data-mobile-nav-close="true"]')) closeMobileNavigation()
          }}
        >
          <div className="mobile-nav-drawer-header">
            <strong>{t('layout.mobileNav.label')}</strong>
            <button
              type="button"
              className="mobile-nav-close"
              onClick={closeMobileNavigation}
              aria-label={t('layout.mobileNav.close')}
            >
              <X size={16} aria-hidden="true" />
            </button>
          </div>
          {sidebar}
        </div>}

        <main className="workspace-main">
          {main}
        </main>

        {hasPanel && (
          <aside className="workspace-panel">
            {panel}
          </aside>
        )}
      </div>

      {overlay}
      <ToastRenderer />
    </div>
  )
}
