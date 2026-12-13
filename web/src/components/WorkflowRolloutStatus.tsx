import { ShieldCheck } from 'lucide-react'
import { useId, useState } from 'react'

import { useT } from '../i18n'
import type { WorkflowRollout } from '../lib/api-types.generated'
import { Button } from '@/components/ui/Button'

export type RolloutDecisionOptions = {
  force?: boolean
  reason?: string
}

export function WorkflowRolloutStatus({
  rollout,
  baselineVersion,
  canaryVersion,
  readOnly,
  mutating,
  onDecide,
}: {
  rollout: WorkflowRollout
  baselineVersion?: number
  canaryVersion?: number
  readOnly: boolean
  mutating: boolean
  onDecide: (decision: 'promote' | 'rollback', options?: RolloutDecisionOptions) => void
}) {
  const { t } = useT()
  const reasonId = useId()
  const [force, setForce] = useState(false)
  const [reason, setReason] = useState('')
  const { status, trafficPercent, minimumSampleSize: minSample, minimumSuccessRatePercent: minRate, decisionReason, canarySucceeded } = rollout
  const baselineRuns = rollout.baselineSucceeded + rollout.baselineFailed
  const canaryRuns = canarySucceeded + rollout.canaryFailed
  // wire-policy: ratio to percent, not a wire bound.
  const rateText = canaryRuns ? `${((canarySucceeded * 100) / canaryRuns).toFixed(1)}%` : '—'
  const evidenceMet = canaryRuns >= minSample && canaryRuns > 0 && canarySucceeded * 100 >= minRate * canaryRuns
  if (evidenceMet && force) setForce(false)
  const trimmedReason = reason.trim()
  const forceActive = !evidenceMet && force
  const reasonOpt = trimmedReason ? { reason: trimmedReason } : {}
  const canPromoteNow = evidenceMet || (force && trimmedReason.length > 0)

  return (
    <div className="we-rollout-panel__status" data-testid="workflow-rollout-status">
      <div className="we-rollout-panel__versions">
        <span>{t('workflowRollout.baselineVersion', { version: baselineVersion ?? '?' })}</span>
        <strong>{t('workflowRollout.trafficToCanary', { percent: trafficPercent, version: canaryVersion ?? '?' })}</strong>
      </div>
      <progress
        className="we-rollout-panel__progress"
        max={100}
        value={trafficPercent}
        aria-label={t('workflowRollout.trafficProgress')}
      />
      <div className="we-rollout-panel__metrics">
        <div><span>{t('workflowRollout.baselineRuns')}</span><strong>{baselineRuns}</strong></div>
        <div><span>{t('workflowRollout.canaryRuns')}</span><strong>{canaryRuns}</strong></div>
        <div>
          <span>{t('workflowRollout.canarySuccess')}</span>
          <strong>{rateText}</strong>
        </div>
        <div>
          <span>{t('workflowRollout.guardrail')}</span>
          <strong>≥ {minRate}% / {minSample}</strong>
        </div>
      </div>
      {!readOnly && status === 'active' && (
        <>
          {!evidenceMet && (
            <div className="we-rollout-panel__gate" data-testid="workflow-rollout-gate">
              <p>{t('workflowRollout.gate', { current: canaryRuns, min: minSample, rate: rateText, minRate })}</p>
              <label>
                <input type="checkbox" checked={force} disabled={mutating} onChange={e => setForce(e.target.checked)} />
                {t('workflowRollout.forcePromote')}
              </label>
            </div>
          )}
          {(evidenceMet || force) && (
            <div className="ui-field">
              <label className="ui-field__label" htmlFor={reasonId}>
                {evidenceMet ? `${t('publishRequests.decision.reason')} (${t('runInput.optional')})` : t('publishRequests.decision.reason')}
              </label>
              <input
                id={reasonId}
                className="ui-control"
                type="text"
                required={!evidenceMet}
                maxLength={500}
                value={reason}
                disabled={mutating}
                onChange={e => setReason(e.target.value)}
              />
            </div>
          )}
          <div className="we-rollout-panel__actions">
            <Button
              variant="primary"
              type="button"
              disabled={mutating || !canPromoteNow}
              onClick={() => onDecide('promote', forceActive ? { ...reasonOpt, force: true } : reasonOpt)}
            >
              {forceActive ? t('workflowRollout.forcePromote') : t('workflowRollout.promote')}
            </Button>
            <Button
              variant="danger"
              type="button"
              disabled={mutating}
              onClick={() => onDecide('rollback', forceActive ? {} : reasonOpt)}
            >
              {t('workflowRollout.rollback')}
            </Button>
          </div>
        </>
      )}
      {status !== 'active' && (
        <>
          <p className="we-rollout-panel__decision">
            <ShieldCheck size={15} aria-hidden="true" />
            {t(`workflowRollout.decision.${status}`)}
          </p>
          {decisionReason && <p className="helper-text">{t('audit.reason')} {decisionReason}</p>}
        </>
      )}
    </div>
  )
}
