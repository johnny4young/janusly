import { act, renderHook, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { useWorkflowStore } from '../store'
import type { ActiveTab } from '../types'
import { useRunPageRoute } from './useRunPageRoute'

function go(hash: string) {
  window.history.pushState(null, '', `/${hash}`)
  window.dispatchEvent(new PopStateEvent('popstate'))
}

function setup(initial: { ready?: boolean; activeTab?: ActiveTab; runId?: string | null } = {}) {
  const openRun = vi.fn()
  const clearActiveRun = vi.fn()
  const hook = renderHook(
    (props: { ready: boolean; activeTab: ActiveTab; runId: string | null }) => useRunPageRoute({ ...props, openRun, clearActiveRun }),
    { initialProps: { ready: true, activeTab: 'runs' as ActiveTab, runId: null as string | null, ...initial } },
  )
  return { ...hook, openRun, clearActiveRun }
}

beforeEach(() => {
  useWorkflowStore.setState({ runId: null })
})

afterEach(() => {
  window.history.replaceState(null, '', '/')
})

describe('useRunPageRoute', () => {
  it('opens a linked run once the tenant is ready, not before', () => {
    window.history.replaceState(null, '', '/#/runs/run-a')
    const { openRun, rerender } = setup({ ready: false })
    expect(openRun).not.toHaveBeenCalled()
    rerender({ ready: true, activeTab: 'runs', runId: null })
    expect(openRun).toHaveBeenCalledExactlyOnceWith('run-a')
  })

  it('follows Back and Forward between a run page and the list', () => {
    const { openRun, clearActiveRun } = setup()
    act(() => go('#/runs/run-a'))
    expect(openRun).toHaveBeenLastCalledWith('run-a')

    useWorkflowStore.setState({ runId: 'run-a' })
    act(() => go('#/runs/run-a'))
    expect(openRun).toHaveBeenCalledTimes(1)

    act(() => go('#/runs'))
    expect(clearActiveRun).toHaveBeenCalledOnce()
    // The recovery queue and a day filter keep the run they were opened with.
    act(() => go('#/runs/dlq'))
    act(() => go('#/runs/day/2026-11-30'))
    act(() => go('#/home'))
    expect(clearActiveRun).toHaveBeenCalledOnce()
  })

  it('names an open run in the hash on Activity and drops it when the run closes', () => {
    window.history.replaceState(null, '', '/#/runs')
    const { rerender } = setup()
    rerender({ ready: true, activeTab: 'runs', runId: 'run-b' })
    expect(window.location.hash).toBe('#/runs/run-b')

    rerender({ ready: true, activeTab: 'runs', runId: null })
    expect(window.location.hash).toBe('#/runs')
  })

  it('gives focus back to the list when Back closes a run page', async () => {
    const heading = document.createElement('h2')
    heading.id = 'activity-feed-heading'
    heading.tabIndex = -1
    document.body.append(heading)
    useWorkflowStore.setState({ runId: 'run-a' })
    const { clearActiveRun } = setup({ runId: 'run-a' })
    act(() => go('#/runs'))
    expect(clearActiveRun).toHaveBeenCalledOnce()
    await waitFor(() => expect(heading).toHaveFocus())
    heading.remove()
  })

  it('adds a history entry when a rerun or fork replaces the run on its page', () => {
    window.history.replaceState(null, '', '/#/runs/run-a')
    const before = window.history.length
    const { rerender } = setup({ runId: 'run-a' })
    rerender({ ready: true, activeTab: 'runs', runId: 'run-z' })
    expect(window.location.hash).toBe('#/runs/run-z')
    expect(window.history.length).toBe(before + 1)
  })

  it('leaves a pending recovery queue handoff for the list to consume', () => {
    window.history.replaceState(null, '', '/#/home')
    const { rerender } = setup({ activeTab: 'home', runId: 'run-b' })
    window.history.pushState(null, '', '/#/runs/dlq/dl-1')
    rerender({ ready: true, activeTab: 'runs', runId: 'run-b' })
    expect(window.location.hash).toBe('#/runs/dlq/dl-1')
  })

  it('follows a traversal that fires popstate and hashchange once', () => {
    const { openRun } = setup()
    act(() => {
      go('#/runs/run-a')
      window.dispatchEvent(new HashChangeEvent('hashchange'))
    })
    expect(openRun).toHaveBeenCalledExactlyOnceWith('run-a')
  })

  it('leaves the hash alone on other tabs and while a different run is still opening', () => {
    window.history.replaceState(null, '', '/#/reasoning')
    const { rerender } = setup({ activeTab: 'reasoning' })
    rerender({ ready: true, activeTab: 'reasoning', runId: 'run-b' })
    expect(window.location.hash).toBe('#/reasoning')

    window.history.replaceState(null, '', '/#/runs/run-c')
    rerender({ ready: true, activeTab: 'reasoning', runId: null })
    expect(window.location.hash).toBe('#/runs/run-c')
  })
})
