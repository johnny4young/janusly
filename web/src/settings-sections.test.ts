import { describe, expect, it } from 'vitest'
import { canRecoverFailures, canUseGate, hasPermission, listOpenSettingsSections } from './settings-sections'
import { ADMIN_ACCESS } from './test/admin-access'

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

  it('opens a section only when one of its panels passes its server gate', () => {
    expect(listOpenSettingsSections(undefined)).toEqual([])
    expect(listOpenSettingsSections({ roleBase: 'editor', permissions: ['org.config.write', 'org.permissions.write', 'credentials.write'] }))
      .toEqual([])
    expect(listOpenSettingsSections({ roleBase: 'admin', permissions: ['org.config.write'] }))
      .toEqual(['organization', 'access', 'agents', 'ai'])
    expect(listOpenSettingsSections({ roleBase: 'viewer', permissions: ['recovery.read'] })).not.toContain('usage')
    expect(listOpenSettingsSections({ roleBase: 'viewer', permissions: ['dlq.read'] })).toEqual(['reliability', 'usage'])
  })

  it('offers failure recovery only to an editor-rank role holding every recovery grant', () => {
    expect(canRecoverFailures(ADMIN_ACCESS)).toBe(true)
    expect(canRecoverFailures({ ...ADMIN_ACCESS, roleBase: 'editor' })).toBe(true)
    expect(canRecoverFailures({ ...ADMIN_ACCESS, roleBase: 'viewer' })).toBe(false)
    expect(canRecoverFailures(undefined)).toBe(false)
  })
})
