import { useEffect, useState } from 'react'
import { useT } from '../i18n'
import { currentSessionOrganization } from '../identity-context'
import { readToolApprovalList, setToolApprovalRequired } from '../lib/tool-approval-policy'
import { canUseGate } from '../settings-sections'
import { useWorkflowStore } from '../store'
import { SwitchField } from './ui/SwitchField'

/** The workspace rule that makes every call of a tool wait for a person. */
export function ToolApprovalPolicy({ tool }: { tool: string }) {
  const { t } = useT()
  const canEdit = useWorkflowStore(state =>
    canUseGate(currentSessionOrganization(state.identityContext), 'admin', 'org.config.write'))
  const addToast = useWorkflowStore(state => state.addToast)
  const [listed, setListed] = useState<string[] | null>(null)
  const [saving, setSaving] = useState(false)

  useEffect(() => {
    let cancelled = false
    readToolApprovalList()
      .then(tools => { if (!cancelled) setListed(tools) })
      .catch(() => { if (!cancelled) setListed([]) })
    return () => { cancelled = true }
  }, [])

  if (listed === null) return null
  const required = listed.includes(tool)
  if (!canEdit) {
    return required
      ? <span className="we-pill" data-tone="warning" data-testid="tool-approval-policy">{t('rightPanel.quickConfig.toolApprovalPolicy')}</span>
      : null
  }
  return (
    <SwitchField
      checked={required}
      disabled={saving}
      label={t('rightPanel.quickConfig.toolApprovalPolicySwitch')}
      data-testid="tool-approval-policy-switch"
      onChange={async event => {
        setSaving(true)
        try {
          setListed(await setToolApprovalRequired(tool, event.target.checked) ?? listed)
        } catch (error) {
          addToast(error instanceof Error ? error.message : t('rightPanel.quickConfig.toolApprovalPolicyFailed'), 'error')
        } finally {
          setSaving(false)
        }
      }}
    />
  )
}
