/**
 * RecoveryCenterHero — the header at the top of Home.
 *
 * Leads with how many decisions wait on the viewer and which approvals lapse
 * soon; health, priorities and the inbox sit below it. Presentational: the
 * composer (`../RecoveryCenterPanel.tsx`) computes every string it shows.
 */

import type { ReactNode } from 'react'
import { Award, Clock3, Flame } from 'lucide-react'
import { useNow } from '../../hooks/useNow'
import { useT } from '../../i18n'
import type { NeedsYouItem } from '../../lib/api-types.generated'
import { CelebrationBurst } from './CelebrationBurst'
import { expiringApprovals as countExpiring } from './decision-inbox-model'
import { formatDowntime, type HomeEvidenceStatus, type OperatorWins, type StreakSummary } from './recovery-center-model'
import { Button } from '@/components/ui/Button'

export function RecoveryCenterHero({
  salutation,
  subline,
  displayName = null,
  decisions = null,
  healthScore,
  openFailures,
  metricsStatus,
  streak,
  allClear,
  allClearDowntimeMs,
  celebrationTrigger,
  personalWins = null,
  memoryPurgeCountdown = null,
  operator,
  onOpenMemoryGovernance,
}: {
  /** Shown while the decision count is unknown. */
  salutation: string
  subline: string
  displayName?: string | null
  /** Decisions waiting on the viewer; null until the inbox read lands or when it fails. */
  decisions?: readonly NeedsYouItem[] | null
  healthScore: number | null
  openFailures: number
  metricsStatus: HomeEvidenceStatus
  streak: StreakSummary
  allClear?: boolean
  allClearDowntimeMs?: number | null
  celebrationTrigger?: number
  personalWins?: OperatorWins | null
  memoryPurgeCountdown?: string | null
  /** The Ask Janusly entry point. */
  operator?: ReactNode
  onOpenMemoryGovernance?: () => void
}) {
  const { t } = useT()
  // Only a decision with a deadline can start lapsing, so only then does the hero follow the clock.
  const now = useNow(Boolean(decisions?.some((item) => item.expiresAt)))
  const decisionCount = decisions ? decisions.length : null
  const expiringApprovals = decisions ? countExpiring(decisions, now) : 0
  const hasEvidence = metricsStatus === 'available' && healthScore !== null
  const effectiveAllClear = Boolean(allClear && openFailures === 0 && hasEvidence)
  const showStreak = hasEvidence && streak.current >= 3
  const allClearDuration = typeof allClearDowntimeMs === 'number' && allClearDowntimeMs > 0
    ? formatDowntime(allClearDowntimeMs)
    : ''
  const allClearSummary = allClearDuration && showStreak
    ? t('recoveryCenter.hero.allClearSubline', { duration: allClearDuration, count: streak.current })
    : allClearDuration
      ? t('recoveryCenter.hero.allClearDurationOnly', { duration: allClearDuration })
      : showStreak
        ? t('recoveryCenter.hero.allClearStreakOnly', { count: streak.current })
        : t('recoveryCenter.hero.allClearFallback')
  const counted = decisionCount !== null
  const title = counted
    ? t(displayName ? 'home.hero.waiting' : 'home.hero.waitingBare', { count: decisionCount, name: displayName })
    : salutation
  return (
    <header
      className="we-recovery-center-hero we-home-header"
      role="region"
      aria-labelledby="recovery-center-hero-title"
      data-testid="recovery-center-hero"
      data-all-clear={effectiveAllClear ? 'true' : undefined}
    >
      {effectiveAllClear && <CelebrationBurst trigger={celebrationTrigger ?? 0} />}
      {counted && !effectiveAllClear && (
        <span
          className="we-home-header__count we-numeral"
          data-zero={decisionCount === 0 ? 'true' : undefined}
          aria-hidden="true"
          data-testid="home-hero-count"
        >
          {decisionCount}
        </span>
      )}
      <div className="we-recovery-center-hero__copy">
        {effectiveAllClear ? (
          <div className="we-recovery-center-hero__all-clear" role="status" aria-live="polite">
            <h1 id="recovery-center-hero-title" className="we-recovery-center-hero__greeting" data-testid="recovery-center-greeting">
              {t('recoveryCenter.hero.allClearTitle')}
            </h1>
            <p className="we-recovery-center-hero__subline" data-testid="recovery-center-all-clear-summary">
              {allClearSummary}
            </p>
          </div>
        ) : (
          <>
            <h1 id="recovery-center-hero-title" className="we-recovery-center-hero__greeting" data-testid="recovery-center-greeting">
              {counted && <span className="we-sr-only">{decisionCount} </span>}
              {title}
            </h1>
            <p className="we-recovery-center-hero__subline">
              {expiringApprovals > 0 && (
                <>
                  <strong className="we-home-header__expiring" data-testid="home-hero-expiring">
                    {t('home.hero.expiring', { count: expiringApprovals })}
                  </strong>{' '}
                </>
              )}
              {subline}
            </p>
            {hasEvidence && !decisionCount && personalWins && personalWins.recovered > 0 && (
              <p className="we-recovery-center-hero__wins" data-testid="recovery-center-personal-wins">
                <Award size={14} aria-hidden="true" />
                {t('recoveryCenter.hero.personalWins', {
                  count: personalWins.recovered,
                  days: personalWins.windowDays,
                })}
              </p>
            )}
            {showStreak && (
              <p
                className="we-recovery-center-hero__streak"
                title={t('recoveryCenter.hero.streakLongest', { count: streak.longest })}
                data-testid="recovery-center-clean-streak"
              >
                <Flame size={14} aria-hidden="true" />
                {t('recoveryCenter.hero.streak', { count: streak.current })}
              </p>
            )}
          </>
        )}
        {memoryPurgeCountdown && onOpenMemoryGovernance && (
          <div className="we-recovery-center-hero__memory-purge" data-testid="memory-purge-countdown">
            <Clock3 size={16} aria-hidden="true" />
            <div role="status">
              <strong>{t('recoveryCenter.hero.memoryPurgeTitle')}</strong>
              <span>{memoryPurgeCountdown}</span>
            </div>
            <Button variant="secondary" type="button" onClick={onOpenMemoryGovernance}>
              {t('recoveryCenter.hero.memoryPurgeCta')}
            </Button>
          </div>
        )}
      </div>
      {operator && <div className="we-home-header__actions">{operator}</div>}
    </header>
  )
}
