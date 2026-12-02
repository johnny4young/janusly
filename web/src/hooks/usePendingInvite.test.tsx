import { act, renderHook } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'

import type { SessionContext } from '../identity-context'
import { clearPendingInvite, readPendingInvite } from '../lib/invite-link'
import { usePendingInvite } from './usePendingInvite'

function context(invitationIds: string[]): SessionContext {
  return {
    identity: { userId: 'user-1', email: 'ada@example.com', mode: 'supabase', source: 'web' },
    profile: { name: 'Ada', email: 'ada@example.com' },
    organizations: [],
    invitations: invitationIds.map(id => ({ id, organizationId: 'org-b', organizationName: 'Beta', role: 'viewer' })),
    currentOrganizationId: 'org-a',
    selectionRequired: false,
    needsOrganization: false,
    truncated: false,
    invitationsTruncated: false,
  }
}

describe('usePendingInvite', () => {
  afterEach(() => {
    clearPendingInvite()
    window.history.replaceState(null, '', '/')
  })

  it('focuses a link invite addressed to the signed-in identity', () => {
    window.history.replaceState(null, '', '/?invite=inv-1')
    const onMismatch = vi.fn()
    const { result } = renderHook(() => usePendingInvite(context(['inv-1']), true, onMismatch))
    expect(result.current).toMatchObject({ inviteId: 'inv-1', matches: true })
    expect(readPendingInvite()).toBe('inv-1')
    expect(window.location.search).toBe('')
    expect(onMismatch).not.toHaveBeenCalled()
  })

  it('drops and reports a link invite for another account', () => {
    window.history.replaceState(null, '', '/?invite=inv-2')
    const onMismatch = vi.fn()
    const { result } = renderHook(() => usePendingInvite(context(['inv-1']), true, onMismatch))
    expect(result.current).toMatchObject({ inviteId: null, matches: false })
    expect(readPendingInvite()).toBeNull()
    expect(onMismatch).toHaveBeenCalledOnce()
  })

  it('waits for identity before judging the invite', () => {
    window.history.replaceState(null, '', '/?invite=inv-1')
    const onMismatch = vi.fn()
    const { result } = renderHook(() => usePendingInvite(null, false, onMismatch))
    expect(result.current.inviteId).toBe('inv-1')
    expect(onMismatch).not.toHaveBeenCalled()
  })

  it('does not report an invite that left the context after it matched', () => {
    window.history.replaceState(null, '', '/?invite=inv-1')
    const onMismatch = vi.fn()
    const { result, rerender } = renderHook(
      ({ ids }) => usePendingInvite(context(ids), true, onMismatch),
      { initialProps: { ids: ['inv-1'] } },
    )
    expect(result.current.matches).toBe(true)
    act(() => rerender({ ids: [] }))
    expect(result.current.inviteId).toBeNull()
    expect(onMismatch).not.toHaveBeenCalled()
  })
})
