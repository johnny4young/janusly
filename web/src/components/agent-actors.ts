import { useEffect, useMemo, useState } from 'react'
import { api } from '../api'
import { isRecord } from '../lib/guards'
import { currentSessionOrganization } from '../identity-context'
import type { ActorNames } from '../lib/actors'
import { useWorkflowStore } from '../store'
import { getResolvedLocale } from '../i18n/runtime'

/** The signed-in person as the agent routes see them. */
export function useViewer(): { userId: string | null; isAdmin: boolean; isEditor: boolean } {
  const context = useWorkflowStore((state) => state.identityContext)
  const roleBase = currentSessionOrganization(context)?.roleBase
  return {
    userId: context?.identity.userId ?? null,
    isAdmin: roleBase === 'admin',
    isEditor: roleBase === 'admin' || roleBase === 'editor',
  }
}

/** Member emails by user id; empty when the viewer cannot read members. */
export function useMemberEmails(enabled: boolean): ReadonlyMap<string, string> {
  const [emails, setEmails] = useState<ReadonlyMap<string, string>>(() => new Map())
  useEffect(() => {
    if (!enabled) return
    let cancelled = false
    api('/members')
      .then((rows) => {
        if (cancelled || !Array.isArray(rows)) return
        const next = new Map<string, string>()
        for (const row of rows) {
          if (isRecord(row) && typeof row.userId === 'string' && typeof row.email === 'string' && row.email) {
            next.set(row.userId, row.email)
          }
        }
        setEmails(next)
      })
      .catch(() => undefined)
    return () => { cancelled = true }
  }, [enabled])
  return emails
}

/** Display names for stored actor ids; emails load only when the viewer may read members. */
export function useActorNames(canReadMembers: boolean): ActorNames {
  const userId = useWorkflowStore((state) => state.identityContext?.identity.userId ?? null)
  const emails = useMemberEmails(canReadMembers)
  return useMemo(() => ({ userId, emails }), [userId, emails])
}

export function formatWhen(iso: string | null): string | null {
  if (!iso) return null
  const date = new Date(iso)
  return Number.isNaN(date.getTime()) ? null : date.toLocaleString(getResolvedLocale(), { dateStyle: 'medium', timeStyle: 'short' })
}
