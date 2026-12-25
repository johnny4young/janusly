import { fireEvent, render, screen } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import { initI18n } from '../i18n'
import { readSavedWorkflowPage } from '../lib/list-contract'
import { AgentTokenDialog, CreateAgentClientDialog, mcpSnippets } from './AgentClientDialogs'

vi.mock('../lib/list-contract', () => ({ readSavedWorkflowPage: vi.fn() }))

const catalog = {
  capabilities: [
    { name: 'read' as const, grantable: true, missingPermissions: [], writes: false },
    { name: 'propose' as const, grantable: true, missingPermissions: [], writes: false },
    { name: 'test' as const, grantable: true, missingPermissions: [], writes: false },
    { name: 'publish' as const, grantable: false, missingPermissions: ['workflows.write'], writes: true },
    { name: 'operate' as const, grantable: true, missingPermissions: [], writes: true },
    { name: 'report' as const, grantable: true, missingPermissions: [], writes: false },
  ],
  gateDeciders: [],
  limits: {
    defaultExpiryDays: 30,
    maxExpiryDays: 365,
    defaultRateLimitPerMinute: 120,
    maxRateLimitPerMinute: 600,
    maxActiveClients: 50,
    defaultEscalateAfterSeconds: 60,
    minEscalateAfterSeconds: 10,
    maxEscalateAfterSeconds: 270,
  },
}

beforeEach(() => {
  initI18n('en')
  vi.mocked(readSavedWorkflowPage).mockResolvedValue([
    { id: 'wf-1', orgId: 'org-1', name: 'Refund escalation', createdAt: '2026-01-01T00:00:00Z' },
    { id: 'wf-2', orgId: 'org-1', name: 'Billing sync', createdAt: '2026-01-01T00:00:00Z' },
    { id: 'wf-3', orgId: 'org-1', name: 'Lead triage', createdAt: '2026-01-01T00:00:00Z' },
    { id: 'wf-4', orgId: 'org-1', name: 'Onboarding checklist', createdAt: '2026-01-01T00:00:00Z' },
    { id: 'wf-5', orgId: 'org-1', name: 'Invoice follow-up', createdAt: '2026-01-01T00:00:00Z' },
    { id: 'wf-6', orgId: 'org-1', name: 'PagerDuty incident', createdAt: '2026-01-01T00:00:00Z' },
  ])
})

describe('AgentClientDialogs', () => {
  it('applies capability presets respecting grantable permissions and filters large workflow lists', async () => {
    render(<CreateAgentClientDialog catalog={catalog} onClose={vi.fn()} onCreated={vi.fn()} />)

    fireEvent.click(screen.getByTestId('agent-client-preset-full'))
    expect(screen.getByLabelText(/Propose/)).toBeChecked()
    expect(screen.getByLabelText(/Test/)).toBeChecked()
    expect(screen.getByLabelText(/Operate/)).toBeChecked()
    expect(screen.getByLabelText(/Report/)).toBeChecked()
    // Non-grantable capability stays unchecked even when selecting full preset.
    expect(screen.getByLabelText(/Publish/)).not.toBeChecked()

    fireEvent.click(screen.getByTestId('agent-client-preset-observe'))
    expect(screen.getByLabelText(/Report/)).toBeChecked()
    expect(screen.getByLabelText(/Propose/)).not.toBeChecked()

    const search = await screen.findByTestId('agent-client-workflow-search')
    fireEvent.change(search, { target: { value: 'refund' } })
    expect(screen.getByLabelText('Refund escalation')).toBeVisible()
    expect(screen.queryByLabelText('Billing sync')).toBeNull()
  })

  it('includes Claude Code, Codex, and Cursor MCP setup snippets in AgentTokenDialog', () => {
    const snippets = mcpSnippets('jly_agent_demo', 'https://app.janusly.test/mcp')
    const cursorConfig = JSON.parse(snippets.cursor) as { mcpServers: { janusly: { url: string; headers: { Authorization: string } } } }
    expect(cursorConfig.mcpServers.janusly.url).toBe('https://app.janusly.test/mcp')
    expect(cursorConfig.mcpServers.janusly.headers.Authorization).toBe('Bearer jly_agent_demo')

    render(<AgentTokenDialog clientName="Cursor IDE" token="jly_agent_demo" rotated={false} onClose={vi.fn()} />)
    expect(screen.getByTestId('agent-token-claude-copy')).toBeVisible()
    expect(screen.getByTestId('agent-token-codex-copy')).toBeVisible()
    expect(screen.getByTestId('agent-token-cursor-copy')).toBeVisible()
  })
})
