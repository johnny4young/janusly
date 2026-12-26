import { describe, expect, it } from 'vitest'
import {
  isLoopInputsChangedError,
  isLoopProgress,
  loopNodeConfigChanged,
  parseLoopReplayConfirmationError,
  remainingLoopItems,
  type LoopProgress,
} from './loop-replay'

const sampleProgress: LoopProgress = {
  totalCount: 10,
  succeededCount: 4,
  failedCount: 2,
  unknownCount: 1,
  notAttemptedCount: 3,
  tool: 'webhook.send',
}

describe('loop-replay helpers', () => {
  it('validates LoopProgress shape strictly', () => {
    expect(isLoopProgress(sampleProgress)).toBe(true)
    expect(isLoopProgress(null)).toBe(false)
    expect(isLoopProgress({ ...sampleProgress, failedCount: -1 })).toBe(false)
    expect(isLoopProgress({ ...sampleProgress, totalCount: 1.5 })).toBe(false)
    expect(isLoopProgress({ ...sampleProgress, tool: 42 })).toBe(false)
  })

  it('extracts structured 409 confirmation errors and rejects malformed payloads', () => {
    const parsed = parseLoopReplayConfirmationError({
      statusCode: 409,
      code: 'loop_replay_confirmation_required',
      params: { reason: 'both', loopProgress: sampleProgress },
    })
    expect(parsed).toEqual({ reason: 'both', loopProgress: sampleProgress })

    expect(parseLoopReplayConfirmationError({
      statusCode: 400,
      code: 'loop_replay_confirmation_required',
      params: { reason: 'unknown_items', loopProgress: sampleProgress },
    })).toBeNull()

    expect(parseLoopReplayConfirmationError({
      statusCode: 409,
      code: 'other_conflict',
      params: { reason: 'unknown_items', loopProgress: sampleProgress },
    })).toBeNull()

    expect(parseLoopReplayConfirmationError({
      statusCode: 409,
      code: 'loop_replay_confirmation_required',
      params: { reason: 'unexpected_reason', loopProgress: sampleProgress },
    })).toBeNull()

    expect(parseLoopReplayConfirmationError({
      statusCode: 409,
      code: 'loop_replay_confirmation_required',
      params: { reason: 'inputs_changed', loopProgress: { totalCount: 1 } },
    })).toBeNull()
  })

  it('computes remaining items and recognizes LOOP_INPUTS_CHANGED errors', () => {
    expect(remainingLoopItems(sampleProgress)).toBe(6)
    expect(isLoopInputsChangedError({ code: 'LOOP_INPUTS_CHANGED' })).toBe(true)
    expect(isLoopInputsChangedError({ code: 'OTHER' })).toBe(false)
    expect(isLoopInputsChangedError(null)).toBe(false)
  })

  it('compares only canonical tool/items/input config and ignores operational settings', () => {
    const base = {
      nodes: [
        {
          id: 'batch',
          type: 'loop',
          config: {
            tool: 'webhook.send',
            items: '{{input.records}}',
            input: { b: 2, a: { y: 1, x: 0 } },
            concurrency: 4,
            timeoutMs: 5000,
          },
        },
      ],
    }
    const reorderedOperational = {
      nodes: [
        {
          id: 'batch',
          type: 'loop',
          config: {
            tool: 'webhook.send',
            items: '{{input.records}}',
            input: { a: { x: 0, y: 1 }, b: 2 },
            concurrency: 10,
            timeoutMs: 15000,
            failureBudget: { maxFailed: 2 },
          },
        },
      ],
    }
    const changedInput = {
      nodes: [
        {
          id: 'batch',
          type: 'loop',
          config: {
            tool: 'webhook.send',
            items: '{{input.records}}',
            input: { a: { x: 1, y: 1 }, b: 2 },
          },
        },
      ],
    }

    expect(loopNodeConfigChanged(base, reorderedOperational, 'batch')).toBe(false)
    expect(loopNodeConfigChanged(base, changedInput, 'batch')).toBe(true)
    expect(loopNodeConfigChanged(base, changedInput, 'missing')).toBe(false)
    expect(loopNodeConfigChanged(null, changedInput, 'batch')).toBe(false)
  })
})
