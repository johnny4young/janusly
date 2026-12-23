import { useCallback } from 'react'
import { useConfirm } from '../components/ConfirmDialog'
import { useT } from '../i18n'
import { parseLoopReplayConfirmationError, remainingLoopItems, type LoopReplayConfirmFlags } from '../lib/loop-replay'

export type LoopReplayResult<T> = { declined: true } | { declined: false; value: T }

/**
 * Sends a replay and, when the server answers that a for_each loop needs an
 * explicit confirmation, asks the operator and sends it once more with it.
 */
export function useLoopReplayConfirm() {
  const confirm = useConfirm()
  const { t } = useT()

  return useCallback(async <T,>(
    request: (flags: LoopReplayConfirmFlags) => Promise<T>,
    given: LoopReplayConfirmFlags = {},
  ): Promise<LoopReplayResult<T>> => {
    try {
      return { declined: false, value: await request(given) }
    } catch (error) {
      const required = parseLoopReplayConfirmationError(error)
      if (!required) throw error
      const { reason, loopProgress } = required
      const bodyKey = reason === 'both'
        ? 'loopReplayConfirm.bodyBoth'
        : reason === 'unknown_items'
          ? 'loopReplayConfirm.bodyUnknown'
          : 'loopReplayConfirm.bodyInputs'
      const confirmed = await confirm({
        title: t('loopReplayConfirm.title'),
        body: t(bodyKey, {
          succeeded: loopProgress.succeededCount,
          total: loopProgress.totalCount,
          unknown: loopProgress.unknownCount,
          remaining: remainingLoopItems(loopProgress),
        }),
        confirmLabel: t('loopReplayConfirm.confirm'),
        tone: 'danger',
      })
      if (!confirmed) return { declined: true }
      // The reason names only what was still missing; keep what was already given.
      return {
        declined: false,
        value: await request({
          confirmChangedInputs: given.confirmChangedInputs === true || reason !== 'unknown_items',
          confirmUnknownItems: given.confirmUnknownItems === true || reason !== 'inputs_changed',
        }),
      }
    }
  }, [confirm, t])
}
