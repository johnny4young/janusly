import { describe, expect, it } from 'vitest'
import { canOpenTab, firstOpenTab } from './tab-permissions'

describe('tab-permissions', () => {
  it('checks mapped permissions and allows tabs without a mapped gate', () => {
    expect(canOpenTab('workflows', ['workflows.read'])).toBe(true)
    expect(canOpenTab('workflows', ['runs.read'])).toBe(false)
    expect(canOpenTab('ai-studio', ['ai.write'])).toBe(true)
    expect(canOpenTab('ai-studio', ['workflows.read'])).toBe(false)
    expect(canOpenTab('credentials', ['credentials.read'])).toBe(true)
    expect(canOpenTab('members', ['members.read'])).toBe(true)
  })

  it('picks the first permitted tab in fallback order or null when none match', () => {
    expect(firstOpenTab(['recovery.read', 'workflows.read'])).toBe('home')
    expect(firstOpenTab(['workflows.read'])).toBe('workflows')
    expect(firstOpenTab(['runs.read'])).toBe('runs')
    expect(firstOpenTab(['members.read'])).toBe('members')
    expect(firstOpenTab([])).toBeNull()
  })
})
