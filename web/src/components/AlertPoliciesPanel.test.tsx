import { fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import { api } from '../api'
import { ALERT_DESTINATIONS, ALERT_TRIGGERS } from '../lib/alert-policy-values'
import wire from '../test/alerts-wire.json'
import { AlertPoliciesPanel } from './AlertPoliciesPanel'
import { RecentAlertsCard } from './RecentAlertsCard'

vi.mock('../api', () => ({
  api: vi.fn(),
}))

const slackInteractionId = 'f36c0018-ae36-4d96-96c2-c7ed81669e9e'

/** Serves saved policies and records every write. */
function mockPolicies(policies: unknown[]): Array<{ path: string; body: Record<string, unknown> }> {
  const writes: Array<{ path: string; body: Record<string, unknown> }> = []
  vi.mocked(api).mockImplementation(async (path: string, init?: RequestInit) => {
    if (init?.method === 'POST') {
      writes.push({ path, body: JSON.parse(String(init.body)) as Record<string, unknown> })
      return { policy: {} }
    }
    if (path === '/alerts/policies') return { policies }
    if (path === '/credentials') return [{ id: 'c1', name: 'ops-slack-hook', kind: 'slack_webhook' }]
    return null
  })
  return writes
}

const optionValues = (select: HTMLElement): string[] =>
  within(select).getAllByRole('option').map((option) => (option as HTMLOptionElement).value)

const saveChanges = (): void => {
  fireEvent.click(within(screen.getByTestId('alert-policy-form')).getByRole('button', { name: /Save changes/i }))
}

beforeEach(() => {
  vi.mocked(api).mockReset()
})

describe('<AlertPoliciesPanel />', () => {
  it('renders the empty state when no policies exist', async () => {
    vi.mocked(api).mockImplementation(async (path: string) => {
      if (path === '/alerts/policies') return { policies: [] }
      if (path === '/credentials') return []
      return null
    })

    render(<AlertPoliciesPanel />)

    await waitFor(() => {
      expect(
        screen.getByText(/No alert policies yet/i),
      ).toBeInTheDocument()
    })
  })

  it('renders a populated list of policies with trigger pill + cooldown hint', async () => {
    vi.mocked(api).mockImplementation(async (path: string) => {
      if (path === '/alerts/policies') {
        return {
          policies: [
            {
              id: 'p1',
              name: 'DLQ alarm',
              trigger: 'dlq.entry_created',
              parameters: {},
              channels: [{ destination: 'slack', credentialName: 'Ops Slack' }],
              cooldownSeconds: 600,
              enabled: true,
            },
          ],
        }
      }
      if (path === '/credentials') return []
      return null
    })

    render(<AlertPoliciesPanel />)

    await waitFor(() => {
      expect(screen.getByText('DLQ alarm')).toBeInTheDocument()
    })
    expect(screen.getByText('DLQ entry created')).toBeInTheDocument()
    expect(screen.getByText(/Cooldown 600s/)).toBeInTheDocument()
  })

  it('offers only the triggers and destinations that work', async () => {
    mockPolicies([])
    render(<AlertPoliciesPanel />)

    fireEvent.click(await screen.findByRole('button', { name: /New policy/i }))

    expect(optionValues(screen.getByLabelText('Trigger'))).toEqual([...ALERT_TRIGGERS])
    expect(optionValues(screen.getByLabelText('Destination'))).toEqual([...ALERT_DESTINATIONS])
    expect(ALERT_TRIGGERS).toHaveLength(7)
    expect(ALERT_DESTINATIONS).toEqual(['slack', 'webhook'])
  })

  it('marks a saved policy that cannot alert and still lets it be deleted', async () => {
    mockPolicies([...wire.policies, { ...wire.policies[1], id: 'policy-off', enabled: false }])
    render(<AlertPoliciesPanel />)

    const [live, dead, off] = (await screen.findAllByTestId('alert-policy-row')).map((row) => within(row))
    expect(live.queryByText('Unsupported')).not.toBeInTheDocument()
    expect(live.getByRole('button', { name: 'Edit' })).toBeEnabled()

    expect(dead.getByText('Unsupported')).toBeInTheDocument()
    expect(dead.getByText('Credential expiring')).toBeInTheDocument()
    expect(dead.getByRole('button', { name: 'Edit' })).toBeDisabled()
    expect(dead.getByRole('button', { name: 'Disable' })).toBeEnabled()
    expect(dead.getByRole('button', { name: 'Delete' })).toBeEnabled()

    expect(off.getByRole('button', { name: 'Enable' })).toBeDisabled()
  })

  it('keeps the saved filters the form has no field for', async () => {
    const writes = mockPolicies([{
      ...wire.policies[0], trigger: 'recovery_item.created', parameters: { severities: ['p1'] },
    }])
    render(<AlertPoliciesPanel />)

    fireEvent.click(await screen.findByRole('button', { name: 'Edit' }))
    expect(screen.getByLabelText('Trigger')).toBeDisabled()
    saveChanges()

    await waitFor(() => expect(writes).toHaveLength(1))
    expect(writes[0].path).toBe('/alerts/policies/policy-live')
    expect(writes[0].body).not.toHaveProperty('parameters')
  })

  it('sends every saved channel, so the server refuses one that cannot deliver', async () => {
    const email = { type: 'email', params: { to: 'ops@example.com' } }
    const slack = { type: 'slack', params: { channel: '#ops' } }
    const writes = mockPolicies([{ ...wire.policies[0], channels: [...wire.policies[0].channels, email, slack] }])
    render(<AlertPoliciesPanel />)

    fireEvent.click(await screen.findByRole('button', { name: 'Edit' }))
    const destination = screen.getAllByLabelText('Destination')[1]
    expect(destination).toHaveValue('email')
    expect(within(destination).getByRole('option', { name: 'Email' })).toBeDisabled()
    saveChanges()

    await waitFor(() => expect(writes).toHaveLength(1))
    expect(writes[0].body.channels).toEqual([
      expect.objectContaining({ type: 'slack' }),
      expect.objectContaining(email),
      expect.objectContaining(slack),
    ])
  })

  it('flags an out-of-range cooldown inline and gates save', async () => {
    vi.mocked(api).mockImplementation(async (path: string) => {
      if (path === '/alerts/policies') return { policies: [] }
      if (path === '/credentials') return []
      return null
    })

    render(<AlertPoliciesPanel />)
    fireEvent.click(await screen.findByRole('button', { name: /New policy/i }))

    // Name filled so the gate isolates the cooldown range check.
    fireEvent.change(screen.getByLabelText('Name'), { target: { value: 'My alert' } })
    const cooldown = screen.getByLabelText('Cooldown seconds')
    const save = within(screen.getByTestId('alert-policy-form')).getByRole('button', { name: /Save policy/i })

    fireEvent.change(cooldown, { target: { value: '10' } }) // below the 60s floor
    expect(screen.getByText(/between 60 and 86400/i)).toBeInTheDocument()
    expect(cooldown).toHaveAttribute('aria-invalid', 'true')
    expect(save).toBeDisabled()

    fireEvent.change(cooldown, { target: { value: '600' } })
    expect(screen.queryByText(/between 60 and 86400/i)).not.toBeInTheDocument()
    expect(save).toBeEnabled()
  })

  it('offers an enabled interaction connection for recovery Slack alerts', async () => {
    vi.mocked(api).mockImplementation(async (path: string) => {
      if (path === '/alerts/policies') return { policies: [] }
      if (path === '/credentials') return [{ id: 'c1', name: 'Ops Slack', kind: 'slack_webhook' }]
      if (path === '/integrations/slack/interactions') {
        return { connections: [{ id: slackInteractionId, name: 'Recovery operations', enabled: true }] }
      }
      return null
    })

    render(<AlertPoliciesPanel />)
    fireEvent.click(await screen.findByRole('button', { name: /New policy/i }))
    fireEvent.change(screen.getByLabelText('Trigger'), { target: { value: 'recovery_item.created' } })

    const interaction = screen.getByLabelText('Interactive Slack connection')
    expect(within(interaction).getByRole('option', { name: 'Recovery operations' })).toBeInTheDocument()
    fireEvent.change(interaction, { target: { value: slackInteractionId } })
    expect(interaction).toHaveValue(slackInteractionId)
  })

  it('preserves a disabled interaction selection while preventing new selection', async () => {
    vi.mocked(api).mockImplementation(async (path: string) => {
      if (path === '/alerts/policies') {
        return { policies: [{
          id: 'p-disabled',
          name: 'Recovery alert',
          trigger: 'recovery_item.created',
          parameters: {},
          channels: [{
            destination: 'slack',
            credentialName: 'Ops Slack',
            params: { interactionConnectionId: slackInteractionId },
          }],
          cooldownSeconds: 600,
          enabled: true,
        }] }
      }
      if (path === '/credentials') return [{ id: 'c1', name: 'Ops Slack', kind: 'slack_webhook' }]
      if (path === '/integrations/slack/interactions') {
        return { connections: [{ id: slackInteractionId, name: 'Recovery operations', enabled: false }] }
      }
      return null
    })
    render(<AlertPoliciesPanel />)
    fireEvent.click(await screen.findByRole('button', { name: 'Edit' }))
    const interaction = screen.getByLabelText('Interactive Slack connection')
    expect(interaction).toHaveValue(slackInteractionId)
    expect(within(interaction).getByRole('option', { name: 'Recovery operations (disabled)' })).toBeDisabled()
  })

  it('creates a tool_approval.requested policy with workflowIds and a slack_webhook credential', async () => {
    const postCalls: Array<{ path: string; body: Record<string, unknown> }> = []
    vi.mocked(api).mockImplementation(async (path: string, init?: RequestInit) => {
      if (init?.method === 'POST') {
        postCalls.push({ path, body: JSON.parse(String(init.body)) as Record<string, unknown> })
        return { policy: { id: 'p-new' } }
      }
      if (path === '/alerts/policies') return { policies: [] }
      if (path === '/credentials') {
        return [
          { id: 'c1', name: 'ops-slack-hook', kind: 'slack_webhook' },
          { id: 'c2', name: 'gh-prod', kind: 'github_token' },
        ]
      }
      if (path === '/integrations/slack/interactions') return { connections: [] }
      return null
    })

    render(<AlertPoliciesPanel />)
    fireEvent.click(await screen.findByRole('button', { name: /New policy/i }))

    fireEvent.change(screen.getByLabelText('Name'), { target: { value: 'Tool approvals to Slack' } })
    fireEvent.change(screen.getByLabelText('Trigger'), { target: { value: 'tool_approval.requested' } })
    fireEvent.change(screen.getByLabelText(/Workflow ids/i), { target: { value: 'wf_deploy, wf_billing' } })

    const credSelect = screen.getByLabelText('Slack webhook credential')
    expect(within(credSelect).getByRole('option', { name: 'ops-slack-hook' })).toBeInTheDocument()
    expect(within(credSelect).queryByRole('option', { name: 'gh-prod' })).not.toBeInTheDocument()
    fireEvent.change(credSelect, { target: { value: 'ops-slack-hook' } })

    fireEvent.click(within(screen.getByTestId('alert-policy-form')).getByRole('button', { name: /Save policy/i }))

    await waitFor(() => {
      expect(postCalls).toHaveLength(1)
    })
    expect(postCalls[0]).toEqual({
      path: '/alerts/policies',
      body: {
        name: 'Tool approvals to Slack',
        trigger: 'tool_approval.requested',
        parameters: { workflowIds: ['wf_deploy', 'wf_billing'] },
        channels: [
          {
            type: 'slack',
            destination: 'slack',
            credentialName: 'ops-slack-hook',
            params: { credential: 'ops-slack-hook' },
          },
        ],
        cooldownSeconds: 900,
        enabled: true,
      },
    })
  })

  it('hydrates and edits agent_gate.opened Slack policies while preserving existing channel params', async () => {
    const postCalls: Array<{ path: string; body: Record<string, unknown> }> = []
    vi.mocked(api).mockImplementation(async (path: string, init?: RequestInit) => {
      if (init?.method === 'POST') {
        postCalls.push({ path, body: JSON.parse(String(init.body)) as Record<string, unknown> })
        return { policy: { id: 'p-gate' } }
      }
      if (path === '/alerts/policies') {
        return {
          policies: [
            {
              id: 'p-gate',
              name: 'Agent gates',
              trigger: 'agent_gate.opened',
              parameters: {},
              channels: [
                {
                  type: 'slack',
                  params: {
                    credential: 'ops-slack-hook',
                    channel: '#agent-approvals',
                    interactionConnectionId: slackInteractionId,
                  },
                },
              ],
              cooldownSeconds: 300,
              enabled: true,
            },
          ],
        }
      }
      if (path === '/credentials') {
        return [
          { id: 'c1', name: 'ops-slack-hook', kind: 'slack_webhook' },
          { id: 'c2', name: 'sec-slack-hook', kind: 'slack_webhook' },
        ]
      }
      if (path === '/integrations/slack/interactions') {
        return { connections: [{ id: slackInteractionId, name: 'Decisions', enabled: true }] }
      }
      return null
    })

    render(<AlertPoliciesPanel />)
    fireEvent.click(await screen.findByRole('button', { name: 'Edit' }))

    expect(screen.getByLabelText('Trigger')).toHaveValue('agent_gate.opened')
    expect(screen.queryByLabelText(/Workflow ids/i)).toBeNull()
    const credSelect = screen.getByLabelText('Slack webhook credential')
    expect(credSelect).toHaveValue('ops-slack-hook')

    fireEvent.change(credSelect, { target: { value: 'sec-slack-hook' } })
    fireEvent.click(within(screen.getByTestId('alert-policy-form')).getByRole('button', { name: /Save changes/i }))

    await waitFor(() => {
      expect(postCalls).toHaveLength(1)
    })
    expect(postCalls[0]).toEqual({
      path: '/alerts/policies/p-gate',
      body: {
        name: 'Agent gates',
        trigger: 'agent_gate.opened',
        parameters: {},
        channels: [
          {
            type: 'slack',
            destination: 'slack',
            credentialName: 'sec-slack-hook',
            params: {
              credential: 'sec-slack-hook',
              channel: '#agent-approvals',
              interactionConnectionId: slackInteractionId,
            },
          },
        ],
        cooldownSeconds: 300,
        enabled: true,
      },
    })
  })
})

describe('<RecentAlertsCard />', () => {
  it('renders the empty state when no dispatches exist', async () => {
    vi.mocked(api).mockResolvedValue({ dispatches: [] })

    render(<RecentAlertsCard />)

    expect(await screen.findByTestId('recent-alerts-empty')).toBeInTheDocument()
  })

  it('renders what the API sends: policy, outcome and per-channel results', async () => {
    vi.mocked(api).mockResolvedValue({ dispatches: wire.dispatches })

    render(<RecentAlertsCard />)

    const rows = await screen.findAllByTestId('recent-alert-row')
    expect(rows.map((row) => row.dataset.outcome)).toEqual(['delivered', 'failed', 'failed', 'failed'])
    const [delivered, failed, orphan] = rows.map((row) => within(row))

    expect(delivered.getByText('Payment failures')).toBeInTheDocument()
    expect(delivered.getByText('DLQ entry created')).toBeInTheDocument()
    expect(delivered.getByText('Delivered')).toBeInTheDocument()
    expect(delivered.getByText('Slack')).toBeInTheDocument()

    expect(failed.getByText('Delivery failed')).toBeInTheDocument()
    expect(failed.getByText('credential_not_found')).toBeInTheDocument()

    expect(orphan.getByText('Deleted policy')).toBeInTheDocument()
    expect(orphan.queryByText('Channel results')).not.toBeInTheDocument()
  })
})
