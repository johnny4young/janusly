import { renderHook } from '@testing-library/react'
import { afterEach, describe, expect, it } from 'vitest'
import { useWorkflowStore } from '../store'
import { useRouteSync } from './useRouteSync'

const initialStore = useWorkflowStore.getState()

afterEach(() => {
  useWorkflowStore.setState({ ...initialStore }, true)
  window.history.replaceState(null, '', '/')
})

describe('useRouteSync', () => {
  it('follows a hash that changed after the store was created but before it subscribed', () => {
    useWorkflowStore.setState({ activeTab: 'home' })
    window.history.replaceState(null, '', '/#/operations')

    renderHook(() => useRouteSync())

    expect(useWorkflowStore.getState().activeTab).toBe('operations')
    expect(window.location.hash).toBe('#/operations')
  })

  it('writes the restored tab when the cold load has no hash', () => {
    useWorkflowStore.setState({ activeTab: 'runs' })
    window.history.replaceState(null, '', '/')

    renderHook(() => useRouteSync())

    expect(window.location.hash).toBe('#/runs')
  })
})
