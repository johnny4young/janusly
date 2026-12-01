import { describe, expect, it } from 'vitest'

import { compactAgo, relativeTime } from './relative-time'

describe('relativeTime', () => {
  const now = Date.parse('2026-11-30T12:00:00Z')
  it('uses the largest unit under the next one', () => {
    expect(relativeTime('2026-11-30T11:59:30Z', 'en', now)).toBe('30 seconds ago')
    expect(relativeTime('2026-11-30T11:57:00Z', 'en', now)).toBe('3 minutes ago')
    expect(relativeTime('2026-11-30T10:00:00Z', 'en', now)).toBe('2 hours ago')
    expect(relativeTime('2026-11-28T12:00:00Z', 'en', now)).toBe('2 days ago')
    expect(relativeTime('not a date', 'en', now)).toBe('not a date')
  })
})

describe('compactAgo', () => {
  const now = Date.parse('2026-11-30T12:00:00Z')
  it('drops the ago words so a narrow column keeps the number in both locales', () => {
    expect(compactAgo('2026-11-30T11:59:30Z', 'en', now)).toBe('now')
    expect(compactAgo('2026-11-30T12:00:30Z', 'es', now)).toBe('ahora')
    expect(compactAgo('2026-11-30T11:57:00Z', 'en', now)).toBe('3 min')
    expect(compactAgo('2026-11-30T11:57:00Z', 'es', now)).toBe('3 min')
    expect(compactAgo('2026-11-30T09:50:00Z', 'es', now)).toBe('2 h')
    expect(compactAgo('2026-11-28T12:00:00Z', 'en', now)).toBe('2 days')
    expect(compactAgo('not a date', 'en', now)).toBe('not a date')
  })
})
