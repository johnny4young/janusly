import { Search } from 'lucide-react'
import { useState } from 'react'

import type { AiHealth, ActiveTab } from '../types'
import { useT } from '../i18n'
import { canOpenSettingsSection, SETTINGS_AREAS } from '../settings-sections'
import { useMemoryConsentStatus } from '../hooks/useMemoryConsentStatus'
import type { OpsSection } from './operations-section-bus'
import { EmptyView } from './panel-primitives'
import { TextInput } from '@/components/ui/Form'
import './SettingsOverview.css'
import { Button } from './ui/Button'
import { useSettingsAreaCounts, type SettingsAreaCounts } from './useSettingsAreaCounts'

type CountedStatus = Exclude<keyof SettingsAreaCounts, 'mfaRequired'>

function joinStatus(parts: readonly (string | null)[]): string {
  return parts.filter(Boolean).join(' · ')
}

export function SettingsOverview({
  permissions,
  aiHealth,
  usageStatus,
  infrastructureStatus,
  onOpenSection,
  onOpenTab,
}: {
  permissions?: readonly string[]
  aiHealth: AiHealth | null
  usageStatus: string | null
  infrastructureStatus: string | null
  onOpenSection: (section: Exclude<OpsSection, 'overview'>) => void
  onOpenTab: (tab: ActiveTab) => void
}) {
  const { t } = useT()
  const counts = useSettingsAreaCounts(permissions)
  const { status: memory } = useMemoryConsentStatus()
  const [query, setQuery] = useState('')
  const can = (permission: string) => permissions === undefined || permissions.includes(permission)
  const normalizedQuery = query.trim().toLocaleLowerCase()
  const visibleAreas = SETTINGS_AREAS.filter((area) => {
    if (!canOpenSettingsSection(area, permissions)) return false
    if (!normalizedQuery) return true
    return [
      t(`operations.section.${area}.label`),
      t(`operations.section.${area}.helper`),
    ]
      .join(' ')
      .toLocaleLowerCase()
      .includes(normalizedQuery)
  })

  const counted = (key: CountedStatus) =>
    counts[key] === undefined ? null : t(`operations.status.${key}`, { count: counts[key] })
  const statusByArea: Record<Exclude<OpsSection, 'overview'>, string | null> = {
    ai: aiHealth === null
      ? t('badges.health.unavailable')
      : t(aiHealth.enabled ? 'aiStudio.healthOn' : 'aiStudio.healthOff'),
    usage: usageStatus,
    infrastructure: infrastructureStatus,
    organization: memory && t(memory.enabled ? 'memoryGovernance.enabled' : 'memoryGovernance.disabled'),
    access: joinStatus([
      counted('roles'),
      counts.mfaRequired === undefined
        ? null
        : t(counts.mfaRequired ? 'operations.status.mfaOn' : 'operations.status.mfaOff'),
    ]),
    agents: null,
    integrations: joinStatus([counted('credentials'), counted('mcpConnections')]),
    reliability: joinStatus([counted('alertPolicies'), counted('failurePatterns')]),
  }

  return (
    <section className="we-settings-index" aria-labelledby="settings-index-title">
      <div className="we-settings-index__heading">
        <div>
          <div className="section-kicker">{t('operations.kicker')}</div>
          <h3 id="settings-index-title">{t('operations.section.overview.label')}</h3>
          <p>{t('operations.section.overview.helper')}</p>
        </div>
        <label className="we-list-search we-settings-index__search">
          <Search size={15} aria-hidden="true" />
          <TextInput
            type="search"

            value={query}
            onChange={(event) => setQuery(event.target.value)}
            placeholder={t('settings.index.searchPlaceholder')}
            aria-label={t('settings.index.searchPlaceholder')}
          />
        </label>
      </div>

      {visibleAreas.length === 0 ? (
        <EmptyView
          icon={<Search size={22} />}
          title={t('settings.index.noMatches.title')}
          body={t('settings.index.noMatches.body')}
          cta={{ label: t('common.clearFilter'), onClick: () => setQuery('') }}
        />
      ) : (
        <div className="we-settings-index__grid">
          {visibleAreas.map((area) => {
            const status = statusByArea[area]
            return (
              <button
                key={area}
                type="button"
                className="we-card we-settings-index__card"
                onClick={() => onOpenSection(area)}
                data-testid={`settings-index-${area}`}
              >
                <span className="we-settings-index__card-copy">
                  <strong>{t(`operations.section.${area}.label`)}</strong>
                  <span>{t(`operations.section.${area}.helper`)}</span>
                  {status && <small data-testid={`settings-index-status-${area}`}>{status}</small>}
                </span>
              </button>
            )
          })}
        </div>
      )}

      <div className="we-settings-index__quick-paths" aria-label={t('operations.section.railLabel')}>
        {can('credentials.read') && (
          <Button size="sm" onClick={() => onOpenTab('credentials')}>
            {t('palette.group.open')} {t('workspace.section.credentials.label')}
          </Button>
        )}
        {can('members.read') && (
          <Button size="sm" onClick={() => onOpenTab('members')}>
            {t('workspace.section.members.label')}
          </Button>
        )}
      </div>
    </section>
  )
}
