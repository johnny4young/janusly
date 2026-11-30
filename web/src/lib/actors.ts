import type { Translate } from '../i18n/resources'
import type { DecisionActor, RecoveryActorKind } from './api-types.generated'
import { monogramOf, nameWords } from './monogram'

export type ActorKind = 'person' | 'agent' | 'ai' | 'system'

/** Who did something, named for display; `name` is null when only the kind is known. */
export type Actor = { kind: ActorKind; name: string | null; monogram: string | null }

export type ActorNames = {
  userId: string | null
  emails: ReadonlyMap<string, string>
  agents?: ReadonlyMap<string, string>
}

const AGENT_PREFIX = 'agent:'
const SYSTEM_PREFIXES = ['system:', 'service-token:']

/** A stored actor id: a member's user id, `agent:<clientId>`, `ai:<name>` or an automation id. */
export function actorFromId(id: string, names: ActorNames, t: Translate): Actor {
  if (id.startsWith('ai:')) return JANUSLY_AI
  if (!id || SYSTEM_PREFIXES.some((prefix) => id.startsWith(prefix))) return SYSTEM_ACTOR
  if (id.startsWith(AGENT_PREFIX)) {
    const clientId = id.slice(AGENT_PREFIX.length)
    return clientActor(clientId, names.agents?.get(clientId), t)
  }
  return personActor(id, names.emails.get(id), names.userId, t)
}

function clientActor(clientId: string, name: string | null | undefined, t: Translate): Actor {
  return agentActor(name ?? `${t('actor.kind.agent')} ${clientId.slice(0, 8)}`)
}

function personActor(id: string, email: string | null | undefined, userId: string | null, t: Translate): Actor {
  return {
    kind: 'person',
    name: id === userId ? t('runExplain.you') : email ?? id,
    monogram: email ? monogramOf(email) : null,
  }
}

/** Who asked for a publish: the server's display name wins over the local lookup. */
export function requesterActor(
  request: { requestedBy: string; requesterName: string | null },
  names: ActorNames,
  t: Translate,
): Actor {
  const actor = actorFromId(request.requestedBy, names, t)
  return request.requesterName ? { ...actor, name: request.requesterName } : actor
}

/** An actor the server already named; the viewer reads as "You". */
export function actorFromView(view: DecisionActor, userId: string | null, t: Translate): Actor {
  if (view.kind === 'system' || view.kind === 'ai' || view.id === null) return { kind: view.kind, name: view.name, monogram: null }
  if (view.kind === 'agent') return clientActor(view.id.slice(AGENT_PREFIX.length), view.name, t)
  return personActor(view.id, view.name, userId, t)
}

/** An agent known only by its display name, such as an observed session's client. */
export function agentActor(name: string | null): Actor {
  return { kind: 'agent', name: name || null, monogram: null }
}

/** A recovery transition or artifact actor. */
export function actorFromRecovery(kind: RecoveryActorKind, id: string | null, names: ActorNames, t: Translate): Actor {
  if (kind === 'system') return { kind: 'system', name: null, monogram: null }
  if (kind === 'agent') {
    if (!id) return agentActor(null)
    return actorFromId(id.startsWith(AGENT_PREFIX) ? id : `${AGENT_PREFIX}${id}`, names, t)
  }
  return id ? actorFromId(id, names, t) : { kind: 'person', name: null, monogram: null }
}

/** The actor's name, or its kind when no name is known. */
export function actorName(actor: Actor, t: Translate): string {
  return actor.name ?? t(`actor.kind.${actor.kind}`)
}

/** A person's short name, "Ana R.", from "Ana Ruiz" or ana.ruiz@example.com. */
export function shortPersonName(name: string): string {
  const words = nameWords(name)
  if (words.length === 0) return name
  const first = name.includes('@') ? words[0].charAt(0).toUpperCase() + words[0].slice(1) : words[0]
  return words.length === 1 ? first : `${first} ${words[words.length - 1].charAt(0).toUpperCase()}.`
}

/** The name to show beside a glyph: people by their short name, everyone else in full. */
export function shortActorName(actor: Actor, t: Translate): string {
  return actor.kind === 'person' && actor.name ? shortPersonName(actor.name) : actorName(actor, t)
}

/** A stored actor id, named for display. */
export function actorLabel(id: string, names: ActorNames, t: Translate): string {
  return actorName(actorFromId(id, names, t), t)
}

export const JANUSLY_AI: Actor = { kind: 'ai', name: null, monogram: null }
export const SYSTEM_ACTOR: Actor = { kind: 'system', name: null, monogram: null }
export const PERSON_ACTOR: Actor = { kind: 'person', name: null, monogram: null }

/** A run event or run activity actor as the server names it. */
export type RunActorView = { kind: 'person' | 'agent' | 'agent_step' | 'ai' | 'system'; id: string | null; name: string | null }

/**
 * A run event actor: an agent step takes `stepName` when its agent is known,
 * and a system actor its own id ("scheduler"), never the engine's.
 */
export function actorFromRunView(view: RunActorView, userId: string | null, t: Translate, stepName?: string | null): Actor {
  switch (view.kind) {
    case 'ai': return JANUSLY_AI
    case 'agent_step': return agentActor(stepName ?? view.id?.replace(/^agent-step:/, '') ?? null)
    case 'system': {
      const name = view.id === 'service-token' ? t('actor.serviceToken')
        : view.id && view.id !== 'system:engine' ? view.id.replace(/^system:/, '') : null
      return { ...SYSTEM_ACTOR, name }
    }
    default: return actorFromView({ kind: view.kind, id: view.id, name: view.name }, userId, t)
  }
}
