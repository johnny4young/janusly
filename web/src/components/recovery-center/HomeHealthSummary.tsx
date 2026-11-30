import { useId } from 'react'
import { useT } from '../../i18n'
import { Button } from '../ui/Button'
import { HealthRing } from './HealthRing'
import { formatDowntime, type DowntimeSeverity, type HomeEvidenceStatus } from './recovery-center-model'

/** Workspace health with the contributors behind the score, each opening where it can be acted on. */
export function HomeHealthSummary({
  healthScore,
  metricsStatus,
  openFailures,
  pendingWork,
  longestOpenMs,
  longestOpenSeverity,
  successRateDisplay = null,
  onOpenRuns,
  onOpenRecoveryQueue,
  onRefreshStatus,
}: {
  healthScore: number | null
  metricsStatus: HomeEvidenceStatus
  openFailures: number
  /** Decisions or ranked actions still open; any keeps the summary from reading "On track". */
  pendingWork: number
  longestOpenMs?: number | null
  longestOpenSeverity?: DowntimeSeverity
  successRateDisplay?: string | null
  onOpenRuns?: () => void
  onOpenRecoveryQueue?: () => void
  onRefreshStatus?: () => void
}) {
  const { t } = useT()
  const titleId = useId()
  const hasEvidence = metricsStatus === 'available' && healthScore !== null
  const title = metricsStatus === 'loading'
    ? t('common.loading')
    : metricsStatus === 'stale'
      ? t('home.health.stale')
      : metricsStatus === 'unavailable' || (metricsStatus === 'available' && healthScore === null)
        ? t('home.health.unavailable')
        : pendingWork > 0 || openFailures > 0
          ? t('home.health.attention')
          : !hasEvidence
            ? t('home.health.empty')
            : healthScore < 80
              ? t('home.health.attention')
              : t('home.health.clear')
  return (
    <section className="we-card we-home-health-summary" aria-labelledby={titleId} data-testid="home-health-summary">
      <HealthRing score={hasEvidence ? healthScore : null} />
      <div>
        <strong id={titleId} className="we-home-health-summary__title">{title}</strong>
        {(metricsStatus === 'unavailable' || metricsStatus === 'stale') && onRefreshStatus && (
          <Button variant="ghost" size="sm" type="button" onClick={() => onRefreshStatus()}>
            {t('common.retry')}
          </Button>
        )}
        {(hasEvidence || openFailures > 0) && (
          <ul className="we-home-contributors" aria-label={t('home.health.contributors')}>
            {hasEvidence && successRateDisplay && (
              <li>
                <button type="button" onClick={onOpenRuns} data-testid="home-contributor-success">
                  <span>{t('home.health.successRate')}</span>
                  <b>{successRateDisplay}</b>
                </button>
              </li>
            )}
            <li>
              <button type="button" onClick={onOpenRecoveryQueue} data-testid="home-contributor-failures">
                <span>{t('recoveryCenter.metric.failures.label')}</span>
                <b>{openFailures}</b>
              </button>
            </li>
            {typeof longestOpenMs === 'number' && longestOpenMs >= 0 && openFailures > 0 && (
              <li>
                <button
                  type="button"
                  onClick={onOpenRecoveryQueue}
                  data-severity={longestOpenSeverity ?? 'ok'}
                  data-testid="recovery-center-longest-downtime"
                >
                  <span>{t('home.health.downtime')}</span>
                  <b>{formatDowntime(longestOpenMs)}</b>
                </button>
              </li>
            )}
          </ul>
        )}
      </div>
    </section>
  )
}
