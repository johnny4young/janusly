import type { ApiResponses } from './api-types.generated'

export type LoopProgress = NonNullable<ApiResponses['GET /dlq/entries/{deadLetterId}']['loopProgress']>

export type LoopReplayConfirmReason = 'unknown_items' | 'inputs_changed' | 'both'

export type LoopReplayConfirmRequired = {
  reason: LoopReplayConfirmReason
  loopProgress: LoopProgress
}

export type LoopReplayConfirmFlags = {
  confirmChangedInputs?: boolean
  confirmUnknownItems?: boolean
}

function isNonNegativeInt(value: unknown): value is number {
  return typeof value === 'number' && Number.isInteger(value) && value >= 0
}

export function isLoopProgress(value: unknown): value is LoopProgress {
  if (typeof value !== 'object' || value === null) return false
  const record = value as Record<string, unknown>
  return (
    isNonNegativeInt(record.totalCount)
    && isNonNegativeInt(record.succeededCount)
    && isNonNegativeInt(record.failedCount)
    && isNonNegativeInt(record.unknownCount)
    && isNonNegativeInt(record.notAttemptedCount)
    && typeof record.tool === 'string'
    && typeof record.writeSide === 'boolean'
  )
}

/**
 * Strictly extracts the structured 409 confirmation payload from an ApiError
 * emitted when replaying a for_each loop with unknown outcomes or changed inputs.
 */
export function parseLoopReplayConfirmationError(error: unknown): LoopReplayConfirmRequired | null {
  if (typeof error !== 'object' || error === null) return null
  const record = error as { statusCode?: unknown; code?: unknown; params?: unknown }
  if (record.statusCode !== 409 || record.code !== 'loop_replay_confirmation_required') {
    return null
  }
  if (typeof record.params !== 'object' || record.params === null) return null
  const params = record.params as Record<string, unknown>
  const reason = params.reason
  if (reason !== 'unknown_items' && reason !== 'inputs_changed' && reason !== 'both') {
    return null
  }
  if (!isLoopProgress(params.loopProgress)) return null
  return { reason, loopProgress: params.loopProgress }
}

export function remainingLoopItems(progress: LoopProgress): number {
  return progress.failedCount + progress.unknownCount + progress.notAttemptedCount
}

export function isLoopInputsChangedError(errorJson: unknown): boolean {
  if (typeof errorJson !== 'object' || errorJson === null) return false
  return (errorJson as { code?: unknown }).code === 'LOOP_INPUTS_CHANGED'
}

function canonicalize(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(canonicalize)
  if (typeof value === 'object' && value !== null) {
    const sorted: Record<string, unknown> = {}
    for (const key of Object.keys(value as Record<string, unknown>).sort()) {
      sorted[key] = canonicalize((value as Record<string, unknown>)[key])
    }
    return sorted
  }
  return value
}

function extractLoopPayloadConfig(workflow: unknown, nodeId: string): string | null {
  if (typeof workflow !== 'object' || workflow === null) return null
  const nodes = (workflow as { nodes?: unknown }).nodes
  if (!Array.isArray(nodes)) return null
  const node = nodes.find(
    (entry): entry is { id?: unknown; type?: unknown; config?: Record<string, unknown> } =>
      typeof entry === 'object' && entry !== null && (entry as { id?: unknown }).id === nodeId,
  )
  if (!node || node.type !== 'loop') return null
  const config = node.config ?? {}
  return JSON.stringify(canonicalize({
    tool: config.tool ?? null,
    items: config.items ?? null,
    input: config.input ?? null,
  }))
}

/**
 * Mirrors domain.LoopConfigDigest: compares only tool/items/input so edits to
 * retry, timeoutMs, concurrency, or failure budgets do not prompt unnecessarily.
 */
export function loopNodeConfigChanged(beforeWorkflow: unknown, afterWorkflow: unknown, nodeId: string): boolean {
  const before = extractLoopPayloadConfig(beforeWorkflow, nodeId)
  const after = extractLoopPayloadConfig(afterWorkflow, nodeId)
  if (before === null || after === null) return false
  return before !== after
}
