import { ChartNoAxesCombined } from 'lucide-react'

import { getResolvedLocale, useT } from '../i18n'
import { longContextTierVars } from '../lib/llm-pricing'
import { EmptyView } from './panel-primitives'
import { Button } from './ui/Button'

import type { CacheEfficiency, CostProviderRow } from '../lib/recovery-metrics-model'
import './SettingsUsageSection.css'

export type { CacheEfficiency, CostProviderRow }

export function SettingsUsageSection({
  cost,
  windowDays,
  onOpenCostSteps,
}: {
  /** `undefined` while the read is pending, `null` once it failed. */
  cost: { providers: CostProviderRow[]; cache: CacheEfficiency } | null | undefined
  windowDays: number
  /** Absent when the operator cannot open Reports and its runs. */
  onOpenCostSteps?: () => void
}) {
  const { t } = useT()
  const locale = getResolvedLocale()
  const head = (
    <div className="split-row">
      <div className="section-kicker">{t('operations.cost.heading')}</div>
      {onOpenCostSteps && (
        <Button size="sm" data-testid="settings-usage-open-cost-steps" onClick={onOpenCostSteps}>
          {t('operations.cost.openSteps')}
        </Button>
      )}
    </div>
  )

  if (!cost) {
    return (
      <section className="we-card we-settings-usage">
        {head}
        {cost === undefined
          ? <p className="helper-text" role="status" data-testid="settings-usage-loading">{t('common.loading')}</p>
          : <p className="helper-text" role="alert" data-testid="settings-usage-unavailable">{t('operations.cost.unavailable')}</p>}
      </section>
    )
  }
  const { providers, cache } = cost
  if (providers.length === 0) {
    return (
      <section className="we-card we-settings-usage">
        {head}
        <EmptyView
          icon={<ChartNoAxesCombined size={22} />}
          title={t('operations.cost.empty.title', { days: windowDays })}
          body={t('operations.cost.empty.body')}
        />
      </section>
    )
  }

  return (
    <section className="we-card we-settings-usage">
      {head}
      <dl className="we-ops-cache-summary" aria-label={t('operations.cost.cache.summaryLabel')}>
        <div>
          <dt>{t('operations.cost.cache.readShare')}</dt>
          <dd>{cache.readSharePercent == null
            ? '—'
            : `${cache.readSharePercent.toLocaleString(locale, { maximumFractionDigits: 1 })}%`}</dd>
        </div>
        <div>
          <dt>{t('operations.cost.cache.readTokens')}</dt>
          <dd>{cache.readTokens.toLocaleString(locale)}</dd>
        </div>
        <div>
          <dt>{t('operations.cost.cache.creationTokens')}</dt>
          <dd>{cache.creationTokens.toLocaleString(locale)}</dd>
        </div>
      </dl>
      <div
        className="we-ops-cost-table-wrap"
        data-testid="settings-usage-cost-table"
        role="region"
        aria-label={t('operations.cost.tableAria')}
        tabIndex={0}
      >
        <table className="we-ops-cost-table">
          <thead>
            <tr>
              <th>{t('operations.cost.col.provider')}</th>
              <th>{t('operations.cost.col.model')}</th>
              <th>{t('operations.cost.col.usd')}</th>
              <th>{t('operations.cost.col.tokens')}</th>
              <th>{t('operations.cost.col.cacheRead')}</th>
              <th>{t('operations.cost.col.cacheCreated')}</th>
              <th>{t('operations.cost.col.calls')}</th>
            </tr>
          </thead>
          <tbody>
            {providers.map((row) => {
              const tierVars = row.aggregated ? null : longContextTierVars(row.model)
              return (
              <tr key={`${row.aggregated ? 'aggregate' : 'detail'}::${row.provider}::${row.model}`}>
                <td>{row.aggregated ? t('operations.cost.otherProviderModel') : row.provider}</td>
                <td>
                  {row.aggregated ? '—' : tierVars ? (
                    <div className="we-ops-cost-model">
                      <code>{row.model}</code>
                      <span
                        className="we-pill"
                        data-tone="neutral"
                        data-testid="model-long-context-tier"
                        title={t('operations.cost.longContextTierTitle', tierVars)}
                      >
                        {t('operations.cost.longContextTier', tierVars)}
                      </span>
                    </div>
                  ) : <code>{row.model}</code>}
                </td>
                <td>${row.usd.toFixed(4)}</td>
                <td>{row.tokens.toLocaleString(locale)}</td>
                <td>{row.cachedInputTokens.toLocaleString(locale)}</td>
                <td>{row.cacheCreationInputTokens.toLocaleString(locale)}</td>
                <td>{row.calls.toLocaleString(locale)}</td>
              </tr>
              )
            })}
          </tbody>
        </table>
      </div>
    </section>
  )
}
