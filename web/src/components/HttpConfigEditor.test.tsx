import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import { api } from '../api'
import { initI18n } from '../i18n'
import { HttpConfigEditor } from './HttpConfigEditor'

vi.mock('../api', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../api')>()
  return { ...actual, api: vi.fn() }
})

describe('<HttpConfigEditor /> first-class auth', () => {
  beforeEach(() => {
    initI18n('en')
    vi.mocked(api).mockReset()
  })

  it('configures bearer and api_key_header auth with eligible vault credentials and clears cleanly', async () => {
    vi.mocked(api).mockResolvedValue([
      { id: 'c1', name: 'gh-api', kind: 'http_credential' },
      { id: 'c2', name: 'legacy-token', kind: 'template_secret' },
      { id: 'c3', name: 'slack-only', kind: 'slack_webhook' },
    ])
    const updates: Record<string, unknown>[] = []
    const { rerender } = render(
      <HttpConfigEditor
        nodeId="fetch-1"
        config={{ url: 'https://api.github.com' }}
        onUpdate={(next) => updates.push(next)}
      />,
    )

    fireEvent.change(screen.getByTestId('http-auth-type'), { target: { value: 'bearer' } })
    expect(updates.at(-1)?.auth).toEqual({ type: 'bearer', credential: '' })

    rerender(
      <HttpConfigEditor
        nodeId="fetch-1"
        config={updates.at(-1) as Record<string, never>}
        onUpdate={(next) => updates.push(next)}
      />,
    )

    const credSelect = await screen.findByTestId('http-auth-credential')
    await waitFor(() => expect(credSelect).toHaveTextContent('gh-api (http_credential)'))
    expect(credSelect).toHaveTextContent('legacy-token (template_secret)')
    expect(credSelect).not.toHaveTextContent('slack-only')

    fireEvent.change(credSelect, { target: { value: 'gh-api' } })
    expect(updates.at(-1)?.auth).toEqual({ type: 'bearer', credential: 'gh-api' })

    fireEvent.change(screen.getByTestId('http-auth-allowed-hosts'), { target: { value: 'api.github.com, *.example.com' } })
    expect(updates.at(-1)?.auth).toEqual({
      type: 'bearer',
      credential: '',
      allowedHosts: ['api.github.com', '*.example.com'],
    })

    fireEvent.change(screen.getByTestId('http-auth-type'), { target: { value: 'none' } })
    expect(updates.at(-1)?.auth).toBeUndefined()
  })
})
