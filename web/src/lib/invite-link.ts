const STORAGE_KEY = 'janusly:pendingInvite'
const INVITE_ID_PATTERN = /^[A-Za-z0-9_-]{1,128}$/

function isValidInviteId(value: string | null | undefined): value is string {
  return typeof value === 'string' && INVITE_ID_PATTERN.test(value)
}

/** Build a shareable invitation link for the current workspace origin. */
export function buildInviteUrl(invitationId: string, origin?: string): string {
  const base = origin ?? (typeof window !== 'undefined' ? window.location.origin : '')
  const normalizedBase = base.replace(/\/+$/, '')
  return `${normalizedBase}/?invite=${encodeURIComponent(invitationId)}`
}

function readInviteParam(params: URLSearchParams): string | null {
  const raw = params.get('invite')?.trim()
  return isValidInviteId(raw) ? raw : null
}

/** Pure read of `?invite=<id>` from the current URL or sessionStorage without mutating state. */
export function readInviteFromLocationOrStorage(): string | null {
  if (typeof window === 'undefined') return null
  return readInviteParam(new URLSearchParams(window.location.search)) ?? readPendingInvite()
}

/** Capture `?invite=<id>` from the current URL into sessionStorage and strip it from the address bar. */
export function captureInviteFromLocation(): string | null {
  if (typeof window === 'undefined') return null
  const params = new URLSearchParams(window.location.search)
  const raw = readInviteParam(params)
  if (!raw) return readPendingInvite()
  try {
    window.sessionStorage.setItem(STORAGE_KEY, raw)
  } catch {
    // Storage may be unavailable in restricted contexts.
  }
  params.delete('invite')
  const remaining = params.toString()
  const nextUrl = `${window.location.pathname}${remaining ? `?${remaining}` : ''}${window.location.hash}`
  try {
    window.history.replaceState(window.history.state, '', nextUrl)
  } catch {
    // Ignore history restrictions in non-standard browsing contexts.
  }
  return raw
}

/** Read a captured pending invitation ID for this browser session. */
export function readPendingInvite(): string | null {
  if (typeof window === 'undefined') return null
  try {
    const raw = window.sessionStorage.getItem(STORAGE_KEY)
    return isValidInviteId(raw) ? raw : null
  } catch {
    return null
  }
}

/** Clear any captured pending invitation ID. */
export function clearPendingInvite(): void {
  if (typeof window === 'undefined') return
  try {
    window.sessionStorage.removeItem(STORAGE_KEY)
  } catch {
    // Ignore storage errors.
  }
}
