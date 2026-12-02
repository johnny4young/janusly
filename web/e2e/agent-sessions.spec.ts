import { randomUUID } from 'node:crypto'
import { expect, test } from '@playwright/test'
import { expectNoBlockingAccessibilityViolations } from './_helpers/accessibility'
import { execPostgresSql } from './_helpers/postgres'

test.describe('observed agent sessions', () => {
  test('lists sessions, converts MCP tool calls into a workflow draft, opens it in Builder, and passes axe', async ({ page }) => {
    const stamp = `${Date.now()}-${Math.random().toString(36).slice(2, 8)}`
    const orgId = `agent-sessions-${stamp}`
    const userId = `as-editor-${stamp}`
    const agentClientId = `ac-${stamp}`
    const sessionId = randomUUID()
    const event1 = `${stamp.replace(/[^a-f0-9]/g, '')}${'a'.repeat(64)}`.slice(0, 64)
    const event2 = `${stamp.replace(/[^a-f0-9]/g, '')}${'b'.repeat(64)}`.slice(0, 64)

    await execPostgresSql(`
      INSERT INTO organizations (id, owner_user_id, name, plan)
      VALUES ('${orgId}', '${userId}', 'Sessions Ops', 'pro');
      INSERT INTO org_members (id, org_id, user_id, email, role)
      VALUES ('m-${userId}', '${orgId}', '${userId}', '${userId}@example.com', 'editor');
      INSERT INTO agent_clients (id, org_id, name, capabilities, token_digest, token_last4, created_by, expires_at)
      VALUES ('${agentClientId}', '${orgId}', 'Claude Code', ARRAY['read','propose','report'],
        sha256(convert_to('${agentClientId}', 'UTF8')), '42ab', '${userId}', now() + interval '30 days');
      INSERT INTO agent_sessions (id, org_id, agent_client_id, external_session_id, runtime, project, model, status, event_count, last_seq, started_at, last_event_at, ended_at)
      VALUES ('${sessionId}', '${orgId}', '${agentClientId}', 'ext-${stamp}', 'claude-code', 'refund-triage', 'claude-sonnet-4-6', 'ended', 2, 2,
        now() - interval '10 minutes', now() - interval '2 minutes', now() - interval '2 minutes');
      INSERT INTO agent_session_events (id, org_id, agent_client_id, session_id, event_id, seq, outcome, type, agent_id, tool, tool_kind, mcp_server, status, duration_ms, occurred_at)
      VALUES
        ('ev1-${stamp}', '${orgId}', '${agentClientId}', '${sessionId}', '${event1}', 1, 'applied', 'io.janusly.agent.tool.completed', 'main', 'stripe.refund.list', 'mcp', 'stripe', 'ok', 210, now() - interval '8 minutes'),
        ('ev2-${stamp}', '${orgId}', '${agentClientId}', '${sessionId}', '${event2}', 2, 'applied', 'io.janusly.agent.tool.completed', 'main', 'slack.post_message', 'mcp', 'slack', 'ok', 145, now() - interval '6 minutes');
    `)

    await page.addInitScript((activeOrg) => {
      window.localStorage.setItem('janusly:activeOrg', activeOrg)
    }, orgId)
    await page.route('**/*', async (route) => {
      const headers = route.request().headers()
      if (!headers['x-user-id'] && !headers['x-org-id']) return route.continue()
      return route.continue({ headers: { ...headers, 'x-org-id': orgId, 'x-user-id': userId } })
    })

    await page.goto('/#/multiAgent/sessions')
    const list = page.getByTestId('agent-session-list')
    await expect(list).toBeVisible({ timeout: 30_000 })
    await list.getByRole('button', { name: 'refund-triage' }).click()

    await expect(page.getByTestId('agent-session-detail')).toBeVisible()
    await expect(page.getByTestId('agent-session-totals')).toContainText('MCP calls: 2')

    await expectNoBlockingAccessibilityViolations(page, 'Observed agent session detail')

    const convert = page.getByTestId('agent-session-convert')
    await convert.getByRole('button', { name: 'Save as workflow draft' }).click()
    await expect(convert.getByTestId('agent-session-draft')).toBeVisible()
    const openDraft = convert.getByTestId('agent-session-open-draft')
    await expect(openDraft).toBeVisible()
    await openDraft.click()

    await expect(page.getByTestId('workflow-canvas')).toBeVisible({ timeout: 15_000 })
    // The canvas alone would also show an empty or unrelated document.
    await expect(page.getByTestId('top-bar-workflow-name')).toHaveValue('Observed session in refund-triage')
  })
})
