import { useEffect, useRef } from 'react'

import { useT } from '../i18n'
import { listOpenSettingsSections, type SettingsAccess } from '../settings-sections'
import { requestOperationsSection, type OpsSection } from './operations-section-bus'
import './SettingsSectionBar.css'

/** Why a section carries an attention dot; no entry means no dot. */
export type SectionDots = Partial<Record<OpsSection, string>>

/** The one Settings navigation: every section the viewer may open, the current one filled. */
export function SettingsSectionBar({
  active,
  access,
  dots = {},
}: {
  /** Null when the page on screen belongs to no section the viewer may open. */
  active: OpsSection | null
  access?: SettingsAccess
  dots?: SectionDots
}) {
  const { t } = useT()
  const ref = useRef<HTMLElement>(null)
  const sections = listOpenSettingsSections(access)

  // A narrow pane scrolls the bar: keep the open section in view and fade the end while more follows.
  useEffect(() => {
    const bar = ref.current
    if (!bar) return
    const current = bar.querySelector<HTMLElement>('[aria-current="page"]')
    if (current && (current.offsetLeft < bar.scrollLeft || current.offsetLeft + current.offsetWidth > bar.scrollLeft + bar.clientWidth)) {
      bar.scrollLeft = current.offsetLeft - bar.clientWidth / 2 + current.offsetWidth / 2
    }
    const mark = () => bar.toggleAttribute('data-overflow', bar.scrollLeft + bar.clientWidth < bar.scrollWidth - 1)
    mark()
    bar.addEventListener('scroll', mark, { passive: true })
    const resize = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(mark)
    resize?.observe(bar)
    return () => {
      bar.removeEventListener('scroll', mark)
      resize?.disconnect()
    }
  }, [active, sections.length])

  if (sections.length === 0) return null
  return (
    <nav ref={ref} className="we-settings-bar" aria-label={t('operations.section.navLabel')} data-testid="settings-section-bar">
      {sections.map((section) => {
        const current = section === active
        const dot = dots[section]
        return (
          <button
            key={section}
            type="button"
            className="we-settings-bar__tab"
            aria-current={current ? 'page' : undefined}
            data-section={section}
            data-testid={`settings-section-${section}`}
            title={dot || undefined}
            onClick={() => requestOperationsSection(section)}
          >
            {t(`operations.section.${section}.label`)}
            {dot && (
              <span
                className="we-settings-bar__dot"
                data-severity={section === 'ai' ? 'danger' : 'warning'}
                data-testid={`settings-section-dot-${section}`}
                role="img"
                aria-label={dot}
              />
            )}
          </button>
        )
      })}
    </nav>
  )
}
