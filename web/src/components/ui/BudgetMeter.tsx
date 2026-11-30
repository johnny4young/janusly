import { useT } from '../../i18n'
import { budgetBand, type BudgetEnvelope } from '../recovery-center/recovery-center-model'
import './BudgetMeter.css'

/** Monthly AI spend against its limit, with the warning tick. */
export function BudgetMeter({ envelope, compact = false, testId }: { envelope: BudgetEnvelope; compact?: boolean; testId: string }) {
  const { t } = useT()
  const spent = envelope.monthlyUsdSpent ?? 0
  const limit = envelope.monthlyUsdLimit ?? 0
  const warnPercent = envelope.warningPercent ?? 80
  const value = t('budget.meter.value', { spent: spent.toFixed(2), limit: limit.toFixed(2) })
  const status = envelope.allowed === false ? t('budget.status.blocking')
    : envelope.exceededAt ? t('budget.status.over')
      : envelope.warningThresholdCrossed ? t('budget.status.warn') : null
  return (
    <div className={compact ? 'we-budget-meter we-budget-meter--compact' : 'we-budget-meter'} data-band={budgetBand(envelope)} data-testid={testId}>
      <div className="we-budget-meter__row">
        <strong>{compact ? `$${spent.toFixed(2)}` : value}</strong>
        <span>{Math.round((spent / limit) * 100)}%</span>
        {status && <span className="we-budget-meter__status">{status}</span>}
        {!compact && <span className="we-budget-meter__warn">{t('budget.meter.warnAt', { percent: warnPercent })}</span>}
      </div>
      <div
        className="we-budget-meter__bar"
        role='meter'
        aria-label={t('budget.meter.label')}
        aria-valuemin={0}
        aria-valuemax={limit}
        aria-valuenow={Math.min(spent, limit)}
        aria-valuetext={value}
      >
        <span className="we-budget-meter__fill" style={{ width: `${Math.min(100, (spent / limit) * 100)}%` }} />
        <span className="we-budget-meter__tick" style={{ left: `${warnPercent}%` }} />
      </div>
    </div>
  )
}
