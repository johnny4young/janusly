import { act, renderHook } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import { api } from '../api'
import type { RunMap } from '../run-map'
import { RUN_ORIGIN } from '../test/run-lanes-fixture'
import { useRunActivity } from './useRunActivity'

vi.mock('../api', async () => {
  const { contractApiOver } = await import('../test/contract-api-mock')
  const api = vi.fn()
  return { api, contractApi: contractApiOver(api) }
})

const map: RunMap = {
  run: { id: 'run-1', status: 'running', workflowVersionId: 'v', parentRunId: null, ...RUN_ORIGIN },
  nodes: [], lanes: [], sessions: [], requireSecondPerson: false, totals: { costUsd: 0, tokens: 0 },
}

beforeEach(() => {
  vi.mocked(api).mockReset()
  vi.mocked(api).mockImplementation(async (path: string) => path.endsWith('/map') ? map : { entries: [], truncated: false })
})

describe('useRunActivity', () => {
  it('shares one fresh read between the readers of a refresh', async () => {
    renderHook(() => [useRunActivity('run-1'), useRunActivity('run-1')])
    await act(async () => {
      await new Promise(resolve => setTimeout(resolve, 0))
    })
    const reads = vi.mocked(api).mock.calls.filter(([path]) => String(path).endsWith('/activity'))
    expect(reads).toHaveLength(1)
    // A signal keeps api() from answering a later refresh with this settled read.
    expect(reads[0]?.[1]).toHaveProperty('signal')
  })
})
