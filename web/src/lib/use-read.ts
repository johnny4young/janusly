import { useEffect, useState, type Dispatch, type SetStateAction } from 'react'

import { isForbiddenApiError } from '../api'
import { tApiError, useT } from '../i18n'
import { useResourceRefresh, type ResourceTag } from './query-cache'

export type ReadState<T> = { kind: 'loading' } | { kind: 'forbidden' } | { kind: 'error'; message: string } | { kind: 'ready'; data: T }

export type Read<T> = { state: ReadState<T>; reload: () => void; setState: Dispatch<SetStateAction<ReadState<T>>> }

/**
 * One read that follows its invalidation tags and an explicit reload. A null
 * `read` stays idle; a new `read` (memoize it) reads again. A refused read is
 * `forbidden`, not an error, and a reload keeps the last data on screen.
 */
export function useRead<T>(read: (() => Promise<T>) | null, tags: readonly ResourceTag[], errorKey: string): Read<T> {
  const { t } = useT()
  const [nonce, reload] = useResourceRefresh(tags)
  const [state, setState] = useState<ReadState<T>>({ kind: 'loading' })
  useEffect(() => {
    if (!read) return
    let cancelled = false
    setState((current) => (current.kind === 'ready' ? current : { kind: 'loading' }))
    read()
      .then((data) => { if (!cancelled) setState({ kind: 'ready', data }) })
      .catch((error: unknown) => {
        if (cancelled) return
        setState(isForbiddenApiError(error) ? { kind: 'forbidden' } : { kind: 'error', message: tApiError(error) || t(errorKey) })
      })
    return () => { cancelled = true }
  }, [read, nonce, errorKey, t])
  return { state, reload, setState }
}
