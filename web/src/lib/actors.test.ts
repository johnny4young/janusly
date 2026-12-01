import { describe, expect, it } from 'vitest'

import { t as translate } from '../i18n/runtime'
import { actorFromId, actorFromRecovery, actorFromView, agentActor, actorName, shortPersonName } from './actors'
import { monogramOf } from './monogram'

const names = {
  userId: 'u-1',
  emails: new Map([['u-1', 'ana.ruiz@example.com'], ['u-2', 'marco@example.com']]),
  agents: new Map([['c-1', 'ops-claude']]),
}

describe('actors', () => {
  it('derives initials from names and email local parts', () => {
    expect(monogramOf('Ana Ruiz')).toBe('AR')
    expect(monogramOf('ana.ruiz@example.com')).toBe('AR')
    expect(monogramOf('marco@example.com')).toBe('MA')
    expect(monogramOf('42')).toBeNull()
  })

  it('maps stored ids to people and agents', () => {
    expect(actorFromId('agent:c-1', names, translate)).toEqual({ kind: 'agent', name: 'ops-claude', monogram: null })
    expect(actorFromId('agent:c-unknown-id', names, translate)).toMatchObject({ kind: 'agent', name: 'Agent c-unknow' })
    expect(actorFromId('u-1', names, translate)).toEqual({ kind: 'person', name: 'You', monogram: 'AR' })
    expect(actorFromId('u-2', names, translate)).toEqual({ kind: 'person', name: 'marco@example.com', monogram: 'MA' })
    expect(actorFromId('u-9', names, translate)).toEqual({ kind: 'person', name: 'u-9', monogram: null })
  })

  it('never shows Janusly AI or an automation as a person', () => {
    expect(actorFromId('ai:janusly', names, translate)).toEqual({ kind: 'ai', name: null, monogram: null })
    expect(actorName(actorFromId('ai:janusly', names, translate), translate)).toBe('Janusly AI')
    for (const id of ['system:scheduler', 'service-token:ab12', '']) {
      expect(actorFromId(id, names, translate)).toEqual({ kind: 'system', name: null, monogram: null })
    }
  })

  it('keeps the server-resolved name and reads the viewer as You', () => {
    expect(actorFromView({ kind: 'person', id: 'u-2', name: 'marco@example.com' }, 'u-1', translate)).toEqual({ kind: 'person', name: 'marco@example.com', monogram: 'MA' })
    expect(actorFromView({ kind: 'person', id: 'u-1', name: 'ana.ruiz@example.com' }, 'u-1', translate)).toEqual({ kind: 'person', name: 'You', monogram: 'AR' })
    expect(actorFromView({ kind: 'person', id: 'u-9', name: null }, 'u-1', translate)).toEqual({ kind: 'person', name: 'u-9', monogram: null })
    expect(actorFromView({ kind: 'agent', id: 'agent:c-1', name: 'ops-claude' }, 'u-1', translate)).toEqual({ kind: 'agent', name: 'ops-claude', monogram: null })
    expect(actorFromView({ kind: 'system', id: null, name: null }, 'u-1', translate)).toEqual({ kind: 'system', name: null, monogram: null })
    expect(actorFromView({ kind: 'agent', id: 'agent:c-unknown-id', name: null }, 'u-1', translate)).toEqual(actorFromId('agent:c-unknown-id', names, translate))
    expect(actorFromView({ kind: 'ai', id: 'ai:janusly', name: 'Janusly AI' }, 'u-1', translate)).toEqual({ kind: 'ai', name: 'Janusly AI', monogram: null })
  })

  it('maps recovery actor kinds through the same helper', () => {
    expect(actorFromRecovery('system', null, names, translate)).toEqual({ kind: 'system', name: null, monogram: null })
    expect(actorFromRecovery('agent', 'c-1', names, translate).name).toBe('ops-claude')
    expect(actorFromRecovery('agent', 'agent:c-1', names, translate).name).toBe('ops-claude')
    expect(actorFromRecovery('user', 'u-2', names, translate).kind).toBe('person')
    expect(actorName(actorFromRecovery('user', null, names, translate), translate)).toBe('A person')
    expect(actorName(agentActor(''), translate)).toBe('Agent')
  })
})

describe('shortPersonName', () => {
  it.each([
    ['ana.ruiz@demo.test', 'Ana R.'],
    ['Ana Ruiz', 'Ana R.'],
    ['María José Pérez', 'María P.'],
    ['ops@example.com', 'Ops'],
    ['You', 'You'],
  ])('%s reads as %s', (name, short) => {
    expect(shortPersonName(name)).toBe(short)
  })
})
