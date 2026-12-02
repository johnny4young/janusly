import { afterEach, describe, expect, it } from 'vitest'

import {
  buildInviteUrl,
  captureInviteFromLocation,
  clearPendingInvite,
  readPendingInvite,
} from './invite-link'

describe('invite-link', () => {
  afterEach(() => {
    clearPendingInvite()
    window.history.replaceState(null, '', '/')
  })

  it('builds a clean invite URL', () => {
    expect(buildInviteUrl('inv-123', 'https://app.janusly.dev/')).toBe('https://app.janusly.dev/?invite=inv-123')
  })

  it('captures a valid ?invite param into sessionStorage and strips it from the URL', () => {
    window.history.replaceState(null, '', '/?invite=inv_abc-123&keep=1#/home')
    expect(captureInviteFromLocation()).toBe('inv_abc-123')
    expect(readPendingInvite()).toBe('inv_abc-123')
    expect(window.location.search).toBe('?keep=1')
    expect(window.location.hash).toBe('#/home')
  })

  it('ignores malformed invite IDs', () => {
    window.history.replaceState(null, '', '/?invite=bad%20value!')
    expect(captureInviteFromLocation()).toBeNull()
    expect(readPendingInvite()).toBeNull()
  })
})
