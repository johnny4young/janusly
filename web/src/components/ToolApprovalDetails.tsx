import { useT } from '../i18n'
import type { ToolApprovalRequest } from '../run-observability'
import { ExactCall } from './ExactCall'

/** The exact call a person decides on: its parameters, hidden values and decision rules. */
export function ToolApprovalDetails({ nodeId, request, requireSecondPerson }: {
  nodeId: string
  request: ToolApprovalRequest
  /** The org's dual-control policy; null hides the row until the run map has read it. */
  requireSecondPerson: boolean | null
}) {
  const { t } = useT()
  return (
    <div className="we-run-overview__payload">
      <strong>{t('rightPanel.runs.toolApproval.params')}</strong>
      <ExactCall label={t('rightPanel.runs.toolApproval.params')} tool={request.tool} params={request.params} masked={request.maskedPaths} testId={`tool-approval-params-${nodeId}`} />
      <dl className="we-run-overview__facts" data-testid={`tool-approval-policy-${nodeId}`}>
        <div>
          <dt>{t('rightPanel.runs.toolApproval.approvers')}</dt>
          <dd>{request.requiredApprovals}</dd>
        </div>
        {requireSecondPerson !== null && (
          <div>
            <dt>{t('rightPanel.runs.toolApproval.selfApproval')}</dt>
            <dd>{t(requireSecondPerson ? 'rightPanel.runs.toolApproval.selfApprovalOff' : 'rightPanel.runs.toolApproval.selfApprovalOn')}</dd>
          </div>
        )}
        <div>
          <dt>{t('rightPanel.runs.toolApproval.onDeny')}</dt>
          <dd>{t('rightPanel.runs.toolApproval.onDenyValue')}</dd>
        </div>
        <div>
          <dt>{t('rightPanel.runs.toolApproval.onTimeout')}</dt>
          <dd>{t('rightPanel.runs.toolApproval.onTimeoutValue')}</dd>
        </div>
      </dl>
    </div>
  )
}
