import { AlertTriangle, ArrowRight, OctagonAlert, Sparkles } from 'lucide-react'
import { useT } from '../../i18n'
import { Button } from '../ui/Button'
import { StatusSummary } from '../ui/StatusSummary'
import type { RecommendedAction } from './recovery-center-model'

function SeverityMark({ severity }: { severity: RecommendedAction['severity'] }) {
  const { t } = useT()
  if (severity !== 'warning' && severity !== 'danger') return null
  const Icon = severity === 'danger' ? OctagonAlert : AlertTriangle
  return <Icon className="we-home-priority__severity" size={13} role="img" aria-label={t(`home.priority.severity.${severity}`)} />
}

/** Failures with a run to read; recovery cases and approvals have their own flows. */
function canInvestigate(action: RecommendedAction): boolean {
  return Boolean(action.target.runId) && (action.kind === 'failure_cluster' || action.kind === 'routine_triage')
}

/** The ranked work that is not a decision: failures to recover and incidents to review, in server order. */
export function HomeActNow({
  actions,
  status,
  warnings,
  onSelectAction,
  onInvestigate,
}: {
  actions: RecommendedAction[]
  status: 'loading' | 'available' | 'unavailable'
  warnings: string[]
  onSelectAction: (action: RecommendedAction) => void
  onInvestigate?: (action: RecommendedAction) => void
}) {
  const { t } = useT()
  const degraded = status === 'available' && warnings.length > 0
  if (status === 'loading' || (status === 'available' && actions.length === 0 && !degraded)) return null
  return (
    <section className="we-home-priority we-card" aria-labelledby="we-home-priority-title" data-testid="home-priority-inbox">
      <header className="we-home-section-head">
        <h2 id="we-home-priority-title">{t('home.actNow.title')}</h2>
      </header>
      {status === 'unavailable' ? (
        <StatusSummary
          className="we-home-priority__status"
          role="status"
          tone="warning"
          icon={<AlertTriangle size={20} />}
          title={t('home.priority.unavailableTitle')}
          description={t('home.priority.unavailableBody')}
        />
      ) : actions.length > 0 && (
        <ol className="we-home-priority__list">
          {actions.map((action, index) => (
            <li
              key={action.id}
              data-severity={action.severity}
              data-investigable={onInvestigate && canInvestigate(action) ? '' : undefined}
              data-testid={`recovery-center-action-${action.id}`}
            >
              <span className="we-home-priority__order" aria-hidden="true">{index + 1}</span>
              <div className="we-home-priority__copy">
                <strong><SeverityMark severity={action.severity} />{action.title}</strong>
                <p>{action.body}</p>
              </div>
              {onInvestigate && canInvestigate(action) && (
                <Button
                  type="button"
                  size="sm"
                  leadingIcon={<Sparkles size={14} />}
                  aria-label={t('home.investigation.openAria', { title: action.title })}
                  onClick={() => onInvestigate(action)}
                  data-testid={`recovery-center-action-investigate-${action.id}`}
                >
                  {t('home.investigation.open')}
                </Button>
              )}
              <Button
                type="button"
                variant="secondary"
                size="sm"
                onClick={() => onSelectAction(action)}
                data-testid={`recovery-center-action-cta-${action.id}`}
                trailingIcon={<ArrowRight size={14} />}
              >
                {action.ctaLabel}
              </Button>
            </li>
          ))}
        </ol>
      )}
      {degraded && (
        <p className="we-home-priority__warning" role="status">{t('home.priority.degraded')}</p>
      )}
    </section>
  )
}
