import { page } from 'vitest/browser'
import { render, screen, waitFor } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { CreateAgentClientDialog } from './AgentClientDialogs'

vi.mock('../lib/list-contract', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../lib/list-contract')>()),
  readSavedWorkflowPage: async () => [],
}))

const capabilities = (['read', 'propose', 'test', 'publish', 'operate', 'report'] as const)
  .map((name) => ({ name, grantable: true, writes: false, missingPermissions: [] }))
const limits = {
  defaultExpiryDays: 30, maxExpiryDays: 90, defaultRateLimitPerMinute: 120, maxRateLimitPerMinute: 600,
  defaultEscalateAfterSeconds: 60, minEscalateAfterSeconds: 10, maxEscalateAfterSeconds: 270,
}

describe('<CreateAgentClientDialog /> in Chromium', () => {
  afterEach(() => page.viewport(1024, 768))

  it('scrolls its fields and keeps the footer actions on a laptop viewport', async () => {
    await page.viewport(1280, 800)
    render(
      <CreateAgentClientDialog
        catalog={{ capabilities, gateDeciders: [], limits }}
        onClose={vi.fn()}
        onCreated={vi.fn()}
      />,
    )
    const dialog = screen.getByRole('dialog')
    const body = dialog.querySelector('.run-input-dialog__body')!
    await waitFor(() => expect(body.scrollHeight).toBeGreaterThan(body.clientHeight))
    expect(dialog.querySelector('footer')!.getBoundingClientRect().bottom)
      .toBeLessThanOrEqual(dialog.getBoundingClientRect().bottom)
  })
})
