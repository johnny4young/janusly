import type { Translate } from '../i18n/resources'
import type { DecisionActor, RecoveryActorKind } from './api-types.generated'
import { monogramOf } from './monogram'

export type ActorKind = 'person' | 'agent' | 'ai' | 'system'

/** Who did something, named for display; `name` is null when only the kind is known. */
export type Actor = { kind: ActorKind; name: string | null; monogram: string | null }

export type ActorNames = {
  userId: string | null
  emails: ReadonlyMap<string, string>
  agents?: ReadonlyMap<string, string>
}

const AGENT_PREFIX = 'agent:'

/** A stored actor id: a member's user id or `agent:<clientId>`. */
export function actorFromId(id: string, names: ActorNames, t: Translate): Actor {
  if (id.startsWith(AGENT_PREFIX)) {
    const clientId = id.slice(AGENT_PREFIX.length)
    return agentActor(names.agents?.get(clientId) ?? `${t('actor.kind.agent')} ${clientId.slice(0, 8)}`)
  }
  const email = names.emails.get(id)
  return {
    kind: 'person',
    name: id === names.userId ? t('runExplain.you') : email ?? id,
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
  if (view.kind === 'agent') return agentActor(view.name)
  if (view.kind !== 'person') return { kind: view.kind, name: null, monogram: null }
  return {
    kind: 'person',
    name: view.id !== null && view.id === userId ? t('runExplain.you') : view.name ?? view.id,
    monogram: view.name ? monogramOf(view.name) : null,
  }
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

/** A stored actor id, named for display. */
export function actorLabel(id: string, names: ActorNames, t: Translate): string {
  return actorName(actorFromId(id, names, t), t)
}

export const JANUSLY_AI: Actor = { kind: 'ai', name: null, monogram: null }
