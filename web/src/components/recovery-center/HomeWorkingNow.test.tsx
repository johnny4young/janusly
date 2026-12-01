import { fireEvent, render, screen, within } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { contractApi } from '../../api'
import { HomeWorkingNow, workingAgents } from './HomeWorkingNow'

vi.mock('../../api', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../api')>()),
  contractApi: vi.fn(),
}))

const NOW = Date.parse('2026-11-30T12:00:00Z')
const ago = (minutes: number) => new Date(NOW - minutes * 60_000).toISOString()
const client = (id: string, name: string, lastUsedAt: string | null, capabilities: string[], status = 'active') => ({ id, name, lastUsedAt, capabilities, status })
const list = {
  capabilities: [
    { name: 'read', writes: false }, { name: 'operate', writes: true }, { name: 'propose', writes: false },
  ],
  clients: [
    client('a', 'support-bot', ago(40), ['read']),
    client('b', 'ops-claude', ago(3), ['read', 'operate']),
    client('c', 'old-bot', ago(60 * 30), ['read']),
    client('d', 'revoked-bot', ago(1), ['read'], 'revoked'),
    client('e', 'never-called', null, ['read']),
  ],
} as never

describe('workingAgents', () => {
  it('keeps live agents that called in the last day, newest first, marking those that cannot write', () => {
    expect(workingAgents(list, NOW)).toEqual([
      { id: 'b', name: 'ops-claude', lastUsedAt: ago(3), readOnly: false },
      { id: 'a', name: 'support-bot', lastUsedAt: ago(40), readOnly: true },
    ])
  })
})

describe('<HomeWorkingNow />', () => {
  beforeEach(() => vi.mocked(contractApi).mockReset())

  it('lists working agents and the runs in flight, each opening where it is watched', async () => {
    // Labels follow the clock a minute at a time, so the call sits on a minute boundary.
    const minute = Math.floor(Date.now() / 60_000) * 60_000
    vi.mocked(contractApi).mockResolvedValue({ ...(list as object), clients: [client('b', 'ops-claude', new Date(minute - 180_000).toISOString(), ['read', 'operate']), client('a', 'support-bot', new Date(minute).toISOString(), ['read']), client('c', 'fresh-bot', new Date(Date.now() - 1_000).toISOString(), ['read', 'operate'])] } as never)
    const onOpenAgents = vi.fn()
    const onOpenRuns = vi.fn()
    render(<HomeWorkingNow canReadAgents activeRunCount={2} onOpenAgents={onOpenAgents} onOpenRuns={onOpenRuns} />)
    const agent = await screen.findByTestId('home-working-agent-b')
    expect(agent).toHaveTextContent('ops-claude')
    // 4m only if the minute turns between the fixture and the render.
    expect(within(agent).getByText(/^[34] min$/)).toHaveClass('we-home-working__meta')
    expect(agent).toHaveAccessibleName(/^ops-claude, last call [34] minutes ago$/)
    expect(screen.getByTestId('home-working-agent-a')).toHaveTextContent('read-only')
    expect(screen.getByTestId('home-working-agent-a')).toHaveAccessibleName('support-bot, last call now · read-only')
    // A call later in the current minute than the clock's floor still reads as past.
    expect(screen.getByTestId('home-working-agent-c')).not.toHaveTextContent(/in \d/)
    fireEvent.click(agent)
    expect(onOpenAgents).toHaveBeenCalledOnce()
    const runs = screen.getByTestId('home-working-runs')
    expect(runs).toHaveAccessibleName('2 runs active')
    fireEvent.click(runs)
    expect(onOpenRuns).toHaveBeenCalledOnce()
  })

  it('says now in the title too when the last call is under a minute before the clock', async () => {
    const minute = Math.floor(Date.now() / 60_000) * 60_000
    vi.mocked(contractApi).mockResolvedValue({ ...(list as object), clients: [client('b', 'ops-claude', new Date(minute - 10_000).toISOString(), ['read', 'operate'])] } as never)
    render(<HomeWorkingNow canReadAgents activeRunCount={0} onOpenAgents={vi.fn()} onOpenRuns={vi.fn()} />)
    const agent = await screen.findByTestId('home-working-agent-b')
    expect(within(agent).getByText('now')).toHaveClass('we-home-working__meta')
    expect(agent).toHaveAccessibleName('ops-claude, last call now')
  })

  it('never reads agents without agents.read and hides when nothing is working', () => {
    const { container } = render(<HomeWorkingNow canReadAgents={false} activeRunCount={0} onOpenAgents={vi.fn()} onOpenRuns={vi.fn()} />)
    expect(contractApi).not.toHaveBeenCalled()
    expect(container).toBeEmptyDOMElement()
  })
})
