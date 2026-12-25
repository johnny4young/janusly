import { act, renderHook, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { contractApi } from '../api'
import { invalidateTags } from '../lib/query-cache'
import { useWorkflowStore } from '../store'
import { needsYouCount, useNeedsYou } from './useNeedsYou'

vi.mock('../api', () => ({ contractApi: vi.fn() }))

// The hook only counts items, so their shape is irrelevant here.
const inbox = (count: number) => ({ items: Array.from({ length: count }, (_, i) => ({ id: `d${i}` })), decidedToday: { byYou: 0, byOthers: 0, since: '' } }) as unknown as Awaited<ReturnType<typeof contractApi<'GET /needs-you'>>>

describe('useNeedsYou', () => {
  beforeEach(() => vi.mocked(contractApi).mockReset())
  afterEach(() => vi.useRealTimers())

  it('counts the decisions waiting on the viewer and reads again when runs change', async () => {
    vi.mocked(contractApi).mockResolvedValueOnce(inbox(3)).mockResolvedValueOnce(inbox(2))
    const { result } = renderHook(() => needsYouCount(useNeedsYou(true)))
    await waitFor(() => expect(result.current).toBe(3))
    expect(contractApi).toHaveBeenCalledWith('GET /needs-you', expect.stringMatching(/^\/v1\/needs-you\?dayStart=/), undefined, expect.objectContaining({ guard: expect.any(Function) }))

    act(() => invalidateTags(['runs']))
    await waitFor(() => expect(result.current).toBe(2))
  })

  it('reads again every minute while the page is visible', async () => {
    vi.useFakeTimers()
    vi.mocked(contractApi).mockResolvedValue(inbox(1))
    renderHook(() => needsYouCount(useNeedsYou(true)))
    await act(async () => { await Promise.resolve() })
    expect(contractApi).toHaveBeenCalledTimes(1)
    await act(async () => { vi.advanceTimersByTime(60_000) })
    expect(contractApi).toHaveBeenCalledTimes(2)
  })

  it('reads four times as often while an agent call is held', async () => {
    vi.useFakeTimers()
    vi.mocked(contractApi).mockResolvedValue({ ...inbox(0), items: [{ id: 'g', kind: 'agent_gate' }] } as unknown as Awaited<ReturnType<typeof contractApi<'GET /needs-you'>>>)
    renderHook(() => useNeedsYou(true))
    await act(async () => { await Promise.resolve() })
    await act(async () => { vi.advanceTimersByTime(15_000) })
    expect(contractApi).toHaveBeenCalledTimes(2)
  })

  it('never shows the previous workspace count after a switch', async () => {
    useWorkflowStore.setState({ orgId: 'org-a' })
    let resolveB: (value: ReturnType<typeof inbox>) => void = () => {}
    vi.mocked(contractApi)
      .mockResolvedValueOnce(inbox(4))
      .mockReturnValueOnce(new Promise((resolve) => { resolveB = resolve }) as ReturnType<typeof contractApi>)
    const { result, unmount } = renderHook(() => needsYouCount(useNeedsYou(true)))
    await waitFor(() => expect(result.current).toBe(4))
    act(() => useWorkflowStore.setState({ orgId: 'org-b' }))
    expect(result.current).toBeNull()
    await act(async () => { resolveB(inbox(1)) })
    expect(result.current).toBe(1)
    unmount()
    useWorkflowStore.setState({ orgId: null })
  })

  it('hides the count when the read fails and never reads while disabled', async () => {
    vi.mocked(contractApi).mockRejectedValueOnce(new Error('down'))
    const { result, rerender } = renderHook(({ on }) => needsYouCount(useNeedsYou(on)), { initialProps: { on: false } })
    expect(contractApi).not.toHaveBeenCalled()
    rerender({ on: true })
    await waitFor(() => expect(contractApi).toHaveBeenCalledOnce())
    expect(result.current).toBeNull()
  })

  it('asks for the viewer\'s day and reports a failed read as an error, not as zero', async () => {
    vi.mocked(contractApi).mockRejectedValueOnce(new Error('down'))
    const { result } = renderHook(() => useNeedsYou(true))
    expect(result.current.status).toBe('loading')
    await waitFor(() => expect(result.current.status).toBe('error'))
    const path = vi.mocked(contractApi).mock.calls[0]?.[1] as string
    const dayStart = new Date(decodeURIComponent(path.split('dayStart=')[1]!))
    const midnight = new Date()
    midnight.setHours(0, 0, 0, 0)
    expect(dayStart.getTime()).toBe(midnight.getTime())
  })
})
