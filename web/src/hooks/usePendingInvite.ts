import { useCallback, useEffect, useRef, useState } from 'react'

import type { SessionContext } from '../identity-context'
import { captureInviteFromLocation, clearPendingInvite, readInviteFromLocationOrStorage } from '../lib/invite-link'

/**
 * The `?invite=<id>` link this browser opened, matched against the signed-in
 * identity's pending invitations. A link that never matches is dropped and
 * reported once through `onMismatch`.
 */
export function usePendingInvite(context: SessionContext | null, ready: boolean, onMismatch: () => void) {
  const [inviteId, setInviteId] = useState<string | null>(() => readInviteFromLocationOrStorage())
  useEffect(() => {
    const captured = captureInviteFromLocation()
    if (captured) setInviteId(captured)
  }, [])
  const matches = Boolean(inviteId && context?.invitations.some(invitation => invitation.id === inviteId))
  // An invite that matched once and then left the context was accepted, not misaddressed.
  const matchedOnce = useRef(false)
  const notify = useRef(onMismatch)
  useEffect(() => {
    notify.current = onMismatch
  }, [onMismatch])
  useEffect(() => {
    if (matches) {
      matchedOnce.current = true
      return
    }
    if (!inviteId || !ready || !context) return
    clearPendingInvite()
    setInviteId(null)
    if (!matchedOnce.current) notify.current()
    matchedOnce.current = false
  }, [inviteId, ready, context, matches])
  const cancel = useCallback(() => setInviteId(null), [])
  return { inviteId, matches, cancel }
}
