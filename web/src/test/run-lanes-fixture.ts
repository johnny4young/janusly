import type { RunMap } from '../run-map'

type MapNode = RunMap['nodes'][number]

/** A manifest-complete run map node from the fields a lanes or steps test cares about. */
export function mapNode(nodeId: string, type: string, writeLease: MapNode['writeLease'] = null, patch: Partial<MapNode> = {}): MapNode {
  return {
    nodeId, type, writeLease, attempts: 1, childRunId: null, costUsd: 0, elapsedMs: null, finishedAt: null,
    needsYou: false, startedAt: null, status: 'succeeded', stuck: false, tokens: 0, waitingKind: null, ...patch,
  }
}

/** The write lease of a step that waits for one of `deciders` people. */
export function waitingLease(deciders: number): NonNullable<MapNode['writeLease']> {
  return { attemptsAllowed: 1, attemptsLeft: 1, attemptsUsed: 0, deciders, waitingForPerson: true, asksPerson: true }
}
