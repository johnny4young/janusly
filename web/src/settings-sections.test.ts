import { describe, expect, it } from 'vitest'
import { canUseGate, hasPermission } from './settings-sections'

describe('settings permission checks', () => {
  it('grants nothing while the permission list is unknown', () => {
    expect(hasPermission(undefined, 'org.config.write')).toBe(false)
    expect(hasPermission(['org.config.write'], 'org.config.write')).toBe(true)
  })

  it('requires both the role rank and the permission, like the server gate', () => {
    const permissions = ['org.config.write', 'runs.start']

    expect(canUseGate({ roleBase: 'admin', permissions }, 'admin', 'org.config.write')).toBe(true)
    expect(canUseGate({ roleBase: 'editor', permissions }, 'admin', 'org.config.write')).toBe(false)
    expect(canUseGate({ roleBase: 'admin', permissions }, 'editor', 'runs.start')).toBe(true)
    expect(canUseGate({ roleBase: 'viewer', permissions }, 'editor', 'runs.start')).toBe(false)
    expect(canUseGate({ roleBase: 'admin', permissions: [] }, 'admin', 'org.config.write')).toBe(false)
  })

  it('denies an unresolved role and an unloaded session', () => {
    expect(canUseGate({ roleBase: null, permissions: ['org.config.write'] }, 'viewer', 'org.config.write')).toBe(false)
    expect(canUseGate(null, 'viewer', 'org.config.write')).toBe(false)
    expect(canUseGate(undefined, 'viewer', 'org.config.write')).toBe(false)
  })
})
