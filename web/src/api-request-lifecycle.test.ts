import { afterEach, describe, expect, it } from 'vitest'
import {
  currentApiRequestLifecycle,
  resetApiRequestLifecycleForTests,
  resumeApiRequestLifecycle,
  rotateApiRequestLifecycle,
  suspendApiRequestLifecycle,
} from './api-request-lifecycle'

afterEach(() => {
  resetApiRequestLifecycleForTests()
})

describe('api-request-lifecycle', () => {
  it('aborts prior generation on rotate and increments generation', () => {
    const first = currentApiRequestLifecycle()
    expect(first.generation).toBe(0)
    expect(first.signal.aborted).toBe(false)

    rotateApiRequestLifecycle()
    expect(first.signal.aborted).toBe(true)

    const second = currentApiRequestLifecycle()
    expect(second.generation).toBe(1)
    expect(second.signal.aborted).toBe(false)
  })

  it('keeps channel aborted across suspend until resume', () => {
    const before = currentApiRequestLifecycle()
    suspendApiRequestLifecycle()
    expect(before.signal.aborted).toBe(true)

    const duringSuspend = currentApiRequestLifecycle()
    expect(duringSuspend.signal.aborted).toBe(true)
    const suspendedGen = duringSuspend.generation

    resumeApiRequestLifecycle()
    const resumed = currentApiRequestLifecycle()
    expect(resumed.generation).toBe(suspendedGen + 1)
    expect(resumed.signal.aborted).toBe(false)

    // Redundant resume while already active is a no-op.
    resumeApiRequestLifecycle()
    expect(currentApiRequestLifecycle().generation).toBe(resumed.generation)
  })

  it('combines caller abort signals with lifecycle abort', () => {
    const caller = new AbortController()
    const lifecycle = currentApiRequestLifecycle(caller.signal)
    expect(lifecycle.signal.aborted).toBe(false)

    caller.abort(new Error('caller cancelled'))
    expect(lifecycle.signal.aborted).toBe(true)
  })
})
