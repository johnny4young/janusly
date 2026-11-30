import { requestOperationsSection } from './operations-section-bus'

export type AuditActorFilter = { actor: string; label: string }

let pending: AuditActorFilter | null = null

/** Open the audit log filtered to one actor; the log takes the filter on mount. */
export function openAuditLogFor(filter: AuditActorFilter): void {
  pending = filter
  requestOperationsSection('organization')
}

export function takeAuditActorFilter(): AuditActorFilter | null {
  const filter = pending
  pending = null
  return filter
}
