/**
 * Product screenshots for the marketing site (website/public/screens).
 *
 * Opt-in: runs only when JANUSLY_MARKETING_SCREENS_DIR names an output
 * directory, against the seeded runtime stack (`scripts/test-e2e.sh` shape:
 * `JANUSLY_E2E_RUNTIME_BASE_URL`, `E2E_API_URL`). Every surface is the real
 * product over the seeded organization; the AI proposal is the one exception:
 * the runtime has no provider key in that stack, so the proposal endpoint is
 * answered with a representative workflow and the UI renders it for real.
 */
import { mkdir } from 'node:fs/promises'
import { join } from 'node:path'
import { expect, test, type Page } from '@playwright/test'
import { execPostgresSql } from './_helpers/postgres'
import { mockWorkflowProposal } from './_helpers/workflow-authoring'
import { openRecoveryAutomation, openWorkflowAiAction, openWorkspaceDestination } from './_helpers/workspace-navigation'

const OUT = process.env.JANUSLY_MARKETING_SCREENS_DIR
const API_URL = process.env.E2E_API_URL ?? 'http://localhost:3001'

test.describe('marketing screens', () => {
  test.describe.configure({ mode: 'serial' })
  test.skip(!OUT, 'JANUSLY_MARKETING_SCREENS_DIR is not set')
  test.use({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 2, colorScheme: 'light' })

  test.beforeAll(async () => {
    if (OUT) await mkdir(OUT, { recursive: true })
  })

  async function capture(page: Page, name: string) {
    await page.waitForTimeout(400)
    await page.screenshot({ path: join(OUT!, `${name}.png`), fullPage: false })
  }

  // Detail crops for the site's feature cards, in viewport CSS pixels.
  type Clip = { x: number; y: number; width: number; height: number }
  async function captureDetail(page: Page, name: string, clip: Clip) {
    await page.screenshot({ path: join(OUT!, `${name}.png`), clip })
  }

  test('recovery center with the seeded failure cluster', async ({ page }) => {
    await page.goto('/#/recover')
    await page.locator('.app-shell').waitFor({ state: 'visible' })
    await page.getByTestId('recovery-queue').waitFor({ state: 'visible' })
    await openRecoveryAutomation(page)
    await expect(page.getByTestId('recovery-automation')).toBeVisible()
    await capture(page, 'recovery-center')
    await captureDetail(page, 'detail-failure', { x: 724, y: 333, width: 640, height: 258 })

    await page.evaluate(() => {
      window.localStorage.setItem('janusly:theme', 'dark')
      document.documentElement.dataset.theme = 'dark'
    })
    await page.waitForTimeout(250)
    await captureDetail(page, 'detail-failure-dark', { x: 724, y: 333, width: 640, height: 258 })
  })

  test('ai studio with a compiled brief and a proposal', async ({ page }) => {
    await page.route('**/ai/health', (route) => route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ enabled: true, model: 'claude-haiku-4-5-20251001', timeoutMs: 30_000, maxRetries: 2 }),
    }))
    await mockWorkflowProposal(page, {
      dslVersion: '1.0',
      id: 'order-exceptions',
      name: 'Order exceptions to the on-call owner',
      nodes: [
        { id: 'fetch_order', type: 'http', config: { method: 'GET', url: 'https://erp.example.com/orders/latest' } },
        { id: 'classify', type: 'transform', config: { mapping: { exception: '{{context.fetch_order.output.status}}' } } },
        { id: 'owner_decision', type: 'approval', config: { message: 'An order needs a decision before it ships.' } },
        { id: 'notify_owner', type: 'http', config: { method: 'POST', url: 'https://hooks.example.com/orders-oncall' } },
        { id: 'done', type: 'noop', config: {} },
      ],
      edges: [
        { from: 'fetch_order', to: 'classify' },
        { from: 'classify', to: 'owner_decision' },
        { from: 'owner_decision', to: 'notify_owner' },
        { from: 'notify_owner', to: 'done' },
      ],
    }, {
      mode: 'ai',
      assumptions: ['The ERP exposes orders over HTTPS with the credential erp-api', 'Only exceptions reach the on-call owner'],
      risks: ['The on-call webhook writes to a shared channel: it runs only after the approval gate'],
    })
    await page.goto('/')
    await page.locator('.app-shell').waitFor({ state: 'visible' })
    // Open a seeded workflow first so the canvas shows a real graph next to
    // the proposal instead of an empty draft.
    await openWorkspaceDestination(page, 'Workflows')
    const pipelineRow = page.locator('[data-testid^="workflows-row-"]').filter({ hasText: 'Demo · order pipeline' }).first()
    await pipelineRow.waitFor({ state: 'visible' })
    await pipelineRow.getByRole('button', { name: /^Open/ }).first().click()
    await expect(page.locator('.workflow-node').first()).toBeVisible({ timeout: 20_000 })
    await openWorkflowAiAction(page, 'Workflows')
    const brief = page.locator('.ai-studio-prompt')
    await brief.waitFor({ state: 'visible' })
    await brief.fill('When an order is created in the ERP, fetch it, and if it is an exception ask the on-call owner for a decision, notify them through the orders webhook and record it in the exceptions sheet.')
    await page.getByRole('button', { name: 'Compile intent brief', exact: true }).click()
    await page.getByTestId('intent-brief').waitFor({ state: 'visible' })
    await page.getByRole('button', { name: 'Build proposal', exact: true }).click()
    await page.getByTestId('workflow-proposal').waitFor({ state: 'visible' })
    await page.locator('.workspace-panel').first().evaluate((panel) => panel.scrollTo({ top: 0 }))
    await page.waitForTimeout(600)
    await capture(page, 'ai-studio')
    await captureDetail(page, 'detail-proposal', { x: 40, y: 405, width: 960, height: 140 })

    await page.evaluate(() => {
      window.localStorage.setItem('janusly:theme', 'dark')
      document.documentElement.dataset.theme = 'dark'
    })
    await page.waitForTimeout(250)
    await captureDetail(page, 'detail-proposal-dark', { x: 40, y: 405, width: 960, height: 140 })
  })

  test('activity timeline over the seeded runs', async ({ page }) => {
    await page.goto('/#/runs')
    await page.locator('.app-shell').waitFor({ state: 'visible' })
    await page.getByText('Recent activity').waitFor({ state: 'visible' })
    await page.waitForLoadState('networkidle')
    await capture(page, 'activity')
    await captureDetail(page, 'detail-activity', { x: 257, y: 365, width: 900, height: 330 })
  })

  test('workflow list with health per workflow', async ({ page }) => {
    await page.goto('/#/workflows')
    await page.locator('[data-testid^="workflows-row-"]').first().waitFor({ state: 'visible' })
    await page.waitForLoadState('networkidle')
    await page.waitForTimeout(400)
    await captureDetail(page, 'detail-workflows', { x: 272, y: 281, width: 900, height: 270 })
  })

  test('run page with actor lanes and waiting tool approval', async ({ page, request }) => {
    const stamp = `${Date.now()}-${Math.random().toString(36).slice(2, 8)}`
    const orgId = `marketing-run-lanes-${stamp}`
    await execPostgresSql(`INSERT INTO org_members (id, org_id, user_id, email, role) VALUES
      ('${orgId}-viewer', '${orgId}', 'dev-user', 'ana.ruiz@acme.test', 'admin'),
      ('${orgId}-starter', '${orgId}', 'jon.lee', 'jon.lee@acme.test', 'editor')`)
    const as = (user: string) => ({ 'Content-Type': 'application/json', 'x-org-id': orgId, 'x-user-id': user })
    const policy = await request.post(`${API_URL}/org/tool-approval-policy`, {
      headers: as('dev-user'),
      data: { tool: 'slack.post', required: true },
    })
    expect(policy.ok(), await policy.text()).toBe(true)

    const workflow = {
      id: `order-triage-${stamp}`,
      name: 'Order exception triage',
      nodes: [
        {
          id: 'shape_order',
          type: 'transform',
          label: 'Normalize order payload',
          config: { mapping: { orderId: 'ORD-8421', amount: '49.00', tier: 'enterprise' } },
        },
        {
          id: 'triage_team',
          type: 'multi_agent',
          label: 'Policy review agents',
          config: {
            mode: 'sequential',
            aggregation: 'all',
            planner: 'rules',
            maxSteps: 1,
            reflection: true,
            agents: [
              { name: 'Analyst', goal: 'Validate refund eligibility', value: 'eligible' },
              { name: 'Reviewer', goal: 'Verify policy threshold', value: 'approved' },
            ],
          },
        },
        {
          id: 'notify_oncall',
          type: 'tool',
          label: 'Post refund notice',
          config: {
            tool: 'slack.post',
            input: { credential: 'ops-slack', text: 'Refund $49.00 for ORD-8421' },
          },
        },
      ],
      edges: [
        { from: 'shape_order', to: 'triage_team' },
        { from: 'triage_team', to: 'notify_oncall' },
      ],
    }
    const started = await request.post(`${API_URL}/start`, { headers: as('jon.lee'), data: workflow })
    expect(started.ok(), await started.text()).toBe(true)
    const { runId } = (await started.json()) as { runId: string }

    await expect.poll(async () => {
      const inbox = await request.get(
        `${API_URL}/v1/needs-you?dayStart=${encodeURIComponent(new Date(Date.now() - 3_600_000).toISOString())}`,
        { headers: as('dev-user') },
      )
      if (!inbox.ok()) return false
      const items = ((await inbox.json()) as { data: { items: Array<{ kind: string }> } }).data.items
      return items.some((item) => item.kind === 'tool_approval')
    }, { timeout: 30_000 }).toBe(true)

    await page.addInitScript((activeOrg) => {
      window.localStorage.setItem('janusly:activeOrg', activeOrg)
      window.localStorage.setItem('janusly:locale', 'en')
    }, orgId)
    await page.goto(`/#/runs/${runId}`)
    await expect(page.getByTestId('run-page')).toBeVisible({ timeout: 20_000 })
    await page.getByTestId('run-workspace-tab-timeline').click()
    await expect(page.getByTestId('run-actor-lanes')).toBeVisible()
    await capture(page, 'run-lanes')
  })

  test('agents and access with scoped clients and write gates', async ({ page, request }) => {
    const stamp = `${Date.now()}-${Math.random().toString(36).slice(2, 8)}`
    const orgId = `marketing-agents-${stamp}`
    await execPostgresSql(`INSERT INTO org_members (id, org_id, user_id, email, role) VALUES
      ('${orgId}-admin', '${orgId}', 'dev-user', 'ana.ruiz@acme.test', 'admin')`)
    const headers = { 'Content-Type': 'application/json', 'x-org-id': orgId, 'x-user-id': 'dev-user', 'x-janusly-csrf': '1' }

    for (const client of [
      { name: 'Claude Code · workflow author', capabilities: ['read', 'propose', 'test', 'publish'] },
      { name: 'Codex · recovery triage', capabilities: ['read', 'propose', 'test'] },
      { name: 'CI · fixture verifier', capabilities: ['read', 'test'] },
    ]) {
      const created = await request.post(`${API_URL}/v1/agent-clients`, { headers, data: client })
      expect(created.ok(), await created.text()).toBe(true)
    }

    const policy = await request.post(`${API_URL}/org/tool-approval-policy`, {
      headers,
      data: { tool: 'slack.post', required: true },
    })
    expect(policy.ok(), await policy.text()).toBe(true)

    await page.addInitScript((activeOrg) => {
      window.localStorage.setItem('janusly:activeOrg', activeOrg)
      window.localStorage.setItem('janusly:locale', 'en')
    }, orgId)
    await page.goto('/#/operations/agents')
    await expect(page.getByTestId('agent-clients-panel')).toBeVisible({ timeout: 20_000 })
    const listed = await request.get(`${API_URL}/v1/agent-clients`, { headers })
    const clients = ((await listed.json()) as { data: { clients: Array<{ id: string; name: string }> } }).data.clients
    const claude = clients.find((c) => c.name.startsWith('Claude Code'))
    if (claude) {
      await page.getByTestId(`agent-client-open-${claude.id}`).click()
      await expect(page.getByTestId(`agent-client-detail-${claude.id}`)).toBeVisible()
    }
    await capture(page, 'agents-access')
  })

  test('publish requests with qualification receipt and external effects', async ({ page }) => {
    const stamp = `${Date.now()}-${Math.random().toString(36).slice(2, 8)}`
    const orgId = `marketing-publish-${stamp}`
    const creator = `pr-creator-${stamp}`
    const agent = `agent:pr-agent-${stamp}`
    const suffix = `refunds-${stamp}`
    const workflowId = 'customer-refunds-v2'
    const digest = suffix.padEnd(64, '0').slice(0, 64)
    const document = JSON.stringify({
      id: workflowId,
      name: 'Customer refunds v2',
      dslVersion: '1.0',
      nodes: [
        { id: 'validate_claim', type: 'transform', config: { mapping: { eligible: 'true', currency: 'USD' } } },
        {
          id: 'notify_ops',
          type: 'http',
          config: {
            url: 'https://hooks.example.com/refunds',
            method: 'POST',
            headers: { Authorization: 'Bearer {{secret.refunds_token}}' },
          },
        },
      ],
      edges: [{ from: 'validate_claim', to: 'notify_ops' }],
    }).replaceAll("'", "''")

    await execPostgresSql(`
      INSERT INTO org_members (id, org_id, user_id, email, role) VALUES
        ('${orgId}-creator', '${orgId}', '${creator}', 'jon.lee@acme.test', 'editor'),
        ('${orgId}-decider', '${orgId}', 'dev-user', 'ana.ruiz@acme.test', 'admin');
      INSERT INTO agent_clients (id, org_id, name, capabilities, token_digest, token_last4, created_by, expires_at)
        VALUES ('pr-agent-${stamp}', '${orgId}', 'Claude Code · workflow author', ARRAY['read','propose','test','publish'],
          sha256(convert_to('pr-agent-${stamp}', 'UTF8')), '9f4a', '${creator}', now() + interval '7 days');
      INSERT INTO workflow_drafts (id, org_id, workflow_id, document, digest, created_by)
        VALUES ('draft-${suffix}', '${orgId}', '${workflowId}', '${document}'::jsonb, '${digest}', '${agent}');
      INSERT INTO draft_qualifications (id, org_id, draft_id, digest, status, checks, fixture_runs, created_by, completed_at)
        VALUES ('qual-${suffix}', '${orgId}', 'draft-${suffix}', '${digest}', 'passed',
          '[{"code":"static","status":"passed","message":"structure, readiness, contracts, credentials and literals passed"}]',
          '[{"fixture":"happy path","runId":"run-${suffix}","status":"passed"}]', '${agent}', now());
      INSERT INTO publish_requests (id, org_id, workflow_id, draft_id, qualification_id, reasons, requested_by, on_behalf_of, drafted_by, expires_at)
        VALUES ('pub-${suffix}', '${orgId}', '${workflowId}', 'draft-${suffix}', 'qual-${suffix}', '{first_publish,outbound}',
          '${agent}', '${creator}', '${agent}', now() + interval '1 day');`)

    await page.addInitScript((activeOrg) => {
      window.localStorage.setItem('janusly:activeOrg', activeOrg)
      window.localStorage.setItem('janusly:locale', 'en')
    }, orgId)
    await page.goto(`/#/publishRequests/pub-${suffix}`)
    await expect(page.getByTestId('publish-requests-panel')).toBeVisible({ timeout: 20_000 })
    const detail = page.getByTestId('publish-request-detail')
    await expect(detail.getByTestId('publish-request-effects')).toContainText('hooks.example.com')
    await capture(page, 'publish-requests')
  })

  test('home decision inbox over the seeded organization', async ({ page, request }) => {
    const as = (user: string) => ({ 'Content-Type': 'application/json', 'x-org-id': 'default', 'x-user-id': user })
    let runId = ''
    try {
      await execPostgresSql(`INSERT INTO org_members (id, org_id, user_id, email, role) VALUES
        ('default-viewer', 'default', 'dev-user', 'ana.ruiz@acme.test', 'admin'),
        ('default-starter', 'default', 'jon.lee', 'jon.lee@acme.test', 'editor')
        ON CONFLICT DO NOTHING`)
      const policy = await request.post(`${API_URL}/org/tool-approval-policy`, {
        headers: as('dev-user'),
        data: { tool: 'slack.post', required: true },
      })
      expect(policy.ok(), await policy.text()).toBe(true)

      const workflow = {
        id: 'demo-customer-refunds',
        name: 'Customer refunds',
        nodes: [
          {
            id: 'refund',
            type: 'tool',
            label: 'Refund $49.00',
            config: { tool: 'slack.post', input: { credential: 'demo-slack', text: 'Refund $49.00 for order ORD-8421' } },
          },
        ],
        edges: [],
      }
      const started = await request.post(`${API_URL}/start`, { headers: as('jon.lee'), data: workflow })
      expect(started.ok(), await started.text()).toBe(true)
      runId = ((await started.json()) as { runId: string }).runId

      await expect.poll(async () => {
        const inbox = await request.get(
          `${API_URL}/v1/needs-you?dayStart=${encodeURIComponent(new Date(Date.now() - 3_600_000).toISOString())}`,
          { headers: as('dev-user') },
        )
        if (!inbox.ok()) return false
        const items = ((await inbox.json()) as { data: { items: Array<{ kind: string }> } }).data.items
        return items.some((item) => item.kind === 'tool_approval')
      }, { timeout: 30_000 }).toBe(true)

      await page.addInitScript(() => {
        window.localStorage.setItem('janusly:activeOrg', 'default')
        window.localStorage.setItem('janusly:locale', 'en')
        window.localStorage.setItem('janusly:theme', 'light')
      })
      await page.goto('/')
      await expect(page.getByTestId('home-decision-inbox')).toBeVisible({ timeout: 20_000 })
      await expect(page.getByTestId('home-decision-detail')).toBeVisible()
      await capture(page, 'home')

      await page.evaluate(() => {
        window.localStorage.setItem('janusly:theme', 'dark')
        document.documentElement.dataset.theme = 'dark'
      })
      await page.waitForTimeout(300)
      await capture(page, 'home-dark')
    } finally {
      await request.post(`${API_URL}/org/tool-approval-policy`, {
        headers: as('dev-user'),
        data: { tool: 'slack.post', required: false },
      }).catch(() => undefined)
      if (runId) {
        await execPostgresSql(`DELETE FROM runs WHERE org_id = 'default' AND id = '${runId}'`).catch(() => undefined)
      }
    }
  })
})
