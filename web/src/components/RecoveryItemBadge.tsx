/**
 * Visual badge surfaced inside `DeadLettersPanel` rows: owner avatar +
 * severity pill (cobalt p4 → red p1) + status chip + SLA timer color
 * band. Operator-clickable: parent passes `onOpen()` to wire the drawer.
 *
 * Renders nothing when `item` is null — DLQ rows without a recovery
 * item (legacy tenants with `recovery.autoCreateItems: false`) keep
 * the unbadged row shape without an owner / severity chip.
 */

import React from 'react'
import { Clock, User } from 'lucide-react'
import type {
  RecoveryItemSeverity,
  RecoveryItemStatus,
} from '@/lib/recovery-item-values'
import { getResolvedLocale, useT } from '../i18n'
import './RecoveryItemBadge.css'

export type RecoveryItemBadgeData = {
  id: string
  owner: string | null
  severity: RecoveryItemSeverity
  status: RecoveryItemStatus
  slaTargetAtIso: string
  /** Number of DLQ failures collapsed into this incident by the debounce window. 1 means a single failure. */
  occurrenceCount: number
}

type Props = {
  item: RecoveryItemBadgeData | null
  onOpen?: () => void
}

const SEVERITY_TONE: Record<RecoveryItemSeverity, 'danger' | 'warning' | 'primary' | 'neutral'> = {
  p1: 'danger',
  p2: 'warning',
  p3: 'primary',
  p4: 'neutral',
}

function slaTone(slaTargetAtIso: string, status: RecoveryItemStatus): 'green' | 'amber' | 'red' | 'neutral' {
  if (status === 'resolved') return 'neutral'
  const target = new Date(slaTargetAtIso).getTime()
  if (Number.isNaN(target)) return 'neutral'
  const now = Date.now()
  if (now >= target) return 'red'
  const remaining = target - now
  // Tone bands are pragmatic — operators care about "do I have time".
  // 1h or less left → red, 4h or less → amber, otherwise green.
  if (remaining <= 60 * 60 * 1_000) return 'red'
  if (remaining <= 4 * 60 * 60 * 1_000) return 'amber'
  return 'green'
}

function formatRemaining(slaTargetAtIso: string, status: RecoveryItemStatus): string {
  if (status === 'resolved') return ''
  const target = new Date(slaTargetAtIso).getTime()
  if (Number.isNaN(target)) return ''
  const delta = target - Date.now()
  const minutes = Math.round(delta / 60_000)
  const absMinutes = Math.abs(minutes)
  const rtf = new Intl.RelativeTimeFormat(getResolvedLocale(), { numeric: 'always', style: 'narrow' })
  if (absMinutes < 60) return rtf.format(minutes, 'minute')
  if (absMinutes < 60 * 24) return rtf.format(Math.round(minutes / 60), 'hour')
  return rtf.format(Math.round(minutes / 60 / 24), 'day')
}

export function RecoveryItemBadge({ item, onOpen }: Props): React.ReactElement | null {
  const { t } = useT()
  if (!item) return null
  const severityTone = SEVERITY_TONE[item.severity]
  const slaToneClass = slaTone(item.slaTargetAtIso, item.status)
  const remaining = formatRemaining(item.slaTargetAtIso, item.status)
  const severityLabel = t(`recoveryItems.severity.${item.severity}`)
  const occurrences = t('recoveryItems.occurrences.badge', { count: item.occurrenceCount })

  // No aria-label: the name follows what is shown, and screen-reader-only words
  // add what colour alone cannot say (the SLA band).
  const slaTargetMs = new Date(item.slaTargetAtIso).getTime()
  const overdue = item.status !== 'resolved' && Date.now() >= slaTargetMs

  return (
    <button
      type="button"
      className="we-recovery-item-badge"
      data-testid="recovery-item-badge"
      data-severity={item.severity}
      data-status={item.status}
      onClick={(event) => {
        event.stopPropagation()
        onOpen?.()
      }}
    >
      <span className="we-sr-only">{t('recoveryItems.badge.open')}</span>
      {' '}
      <span
        className="we-pill we-recovery-item-badge__severity"
        data-tone={severityTone}
        data-testid="recovery-item-severity"
        title={severityLabel}
      >
        {severityLabel}
      </span>
      {' '}
      <span
        className="we-pill we-recovery-item-badge__status" data-tone="neutral"
        data-testid="recovery-item-status"
      >
        {t(`recoveryItems.status.${item.status}`)}
      </span>
      {' '}
      {item.occurrenceCount > 1 && (
        <span
          className="we-pill we-recovery-item-badge__occurrences" data-tone="warning"
          data-testid="recovery-item-occurrences"
          title={occurrences}
        >
          {occurrences}
        </span>
      )}
      {' '}
      {item.owner && (
        <span className="we-recovery-item-badge__owner" title={item.owner}>
          <User size={12} aria-hidden /> {item.owner}
        </span>
      )}
      {' '}
      {remaining && (
        <span
          className={`we-recovery-item-badge__sla we-recovery-item-badge__sla--${slaToneClass}`}
          data-testid="recovery-item-sla"
          data-tone={slaToneClass}
        >
          <span className="we-sr-only">{t('recoveryItems.sla.label')}</span>
          {' '}
          <Clock size={12} aria-hidden /> {remaining}
          {overdue && <>{' '}<span className="we-sr-only">{t('recoveryItems.sla.overdue')}</span></>}
        </span>
      )}
    </button>
  )
}
