import { mkdir } from 'node:fs/promises'
import { expect, test, type APIRequestContext, type Page } from '@playwright/test'
import { pollUntilTerminal, startRun } from './_helpers/demo-helpers'
import { execPostgresSql } from './_helpers/postgres'
import { openWorkspaceSection } from './_helpers/workspace-navigation'

const EVIDENCE_DIR = process.env.JANUSLY_EVIDENCE_DIR
const API_URL = process.env.E2E_API_URL ?? 'http://localhost:3001'

async function captureWorkspace(page: Page, filename: string): Promise<void> {
  const workspace = page.locator('.workspace-main')
  await expect(workspace).toBeVisible()
  if (!EVIDENCE_DIR) return
  await mkdir(EVIDENCE_DIR, { recursive: true })
  await workspace.screenshot({
    path: `${EVIDENCE_DIR}/${filename}.png`,
    animations: 'disabled',
    caret: 'hide',
  })
}

async function prepareEmptySession(page: Page): Promise<string> {
  const orgId = `home-layout-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`
  await page.addInitScript((activeOrg) => {
    window.localStorage.setItem('janusly:activeOrg', activeOrg)
    window.localStorage.setItem('janusly:locale', 'en')
  }, orgId)
  return orgId
}

// An empty workspace settles on the Recovery Lab entry; one finished run gives the caught-up work layout.
async function prepareCaughtUpSession(page: Page, request: APIRequestContext): Promise<void> {
  const orgId = await prepareEmptySession(page)
  const workflow = { id: `home-caught-up-${orgId}`, name: 'Caught up', nodes: [{ id: 'done', type: 'noop', config: {} }], edges: [] }
  const { runId } = await startRun(request, workflow, undefined, orgId)
  expect((await pollUntilTerminal(request, runId, 30_000, orgId)).status).toBe('succeeded')
}

test('Home leads with the decision inbox, health and Ask Janusly', async ({ page, request }) => {
  await page.setViewportSize({ width: 1440, height: 900 })
  await prepareCaughtUpSession(page, request)
  await page.goto('/')

  await expect(page.getByTestId('home-hero-count')).toHaveText('0')
  await expect(page.getByTestId('home-health-summary')).toBeVisible()
  await expect(page.getByTestId('home-decision-inbox')).toBeVisible()
  await expect(page.getByTestId('home-priority-clear')).toBeVisible()
  await expect(page.getByTestId('top-bar-needs-you')).toHaveCount(0)
  await expect(page.getByTestId('recovery-heatmap')).toHaveCount(0)
  await captureWorkspace(page, 'web-en-home-caught-up')

  await page.getByTestId('home-operator-open').click()
  await expect(page.getByTestId('home-operator-input')).toBeFocused()
  await expect(page.getByTestId('home-operator-suggestion-summarize')).toBeVisible()
  await page.getByTestId('home-operator-close').click()
  await expect(page.getByTestId('home-operator-panel')).toHaveCount(0)

  await page.getByTestId('home-priority-clear').getByRole('button', { name: 'Activity' }).click()
  await expect(page.getByRole('heading', { name: 'Activity', exact: true })).toBeVisible()

  const overflow = await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth)
  expect(overflow).toBeLessThanOrEqual(2)
})

test('Reports exposes calibration health without blocking an empty workspace', async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 })
  await prepareEmptySession(page)
  await page.goto('/#/reports')

  const calibration = page.getByTestId('recovery-center-tile-calibration')
  await expect(calibration).toBeVisible()
  await expect(calibration.getByRole('heading', { name: 'Model calibration' })).toBeVisible()
  await expect(calibration).toContainText(/No curve is ready yet|raw confidence/i)
  const box = await calibration.boundingBox()
  expect(box?.height ?? 0).toBeGreaterThan(0)
})

test('Recovery Center remains usable on mobile and the builder is one tap away', async ({ page, request }) => {
  await page.setViewportSize({ width: 390, height: 844 })
  await prepareCaughtUpSession(page, request)
  await page.goto('/')

  const hero = page.locator('.we-recovery-center-hero')
  await expect(page.getByTestId('home-hero-count')).toBeVisible()
  await expect(page.getByTestId('home-decision-inbox')).toBeVisible()
  await expect(page.getByTestId('home-priority-clear')).toBeVisible()
  const heroBox = await hero.boundingBox()
  expect(heroBox?.y ?? 9999).toBeLessThan(844)
  await captureWorkspace(page, 'web-en-home-mobile')

  const drawer = page.locator('#workspace-sidebar')
  await expect(drawer).toBeHidden()
  const navTrigger = page.getByRole('button', { name: 'Navigation' })
  await navTrigger.click()
  await expect(drawer).toBeVisible()
  await expect(page.getByRole('button', { name: 'Close navigation' })).toBeFocused()
  await page.keyboard.press('Escape')
  await expect(drawer).toBeHidden()
  await expect(navTrigger).toBeFocused()

  await openWorkspaceSection(page, 'Workflows', 'Build')
  await expect(drawer).toBeHidden()
  await expect(page.getByTestId('canvas-empty')).toBeVisible()
  await expect(page.locator('.workspace-main .workflow-node')).toHaveCount(0)

  const overflow = await page.locator('.workspace-main').evaluate((main) => main.scrollWidth - main.clientWidth)
  expect(overflow).toBeLessThanOrEqual(2)
})

// A person other than the viewer starts a run whose write needs approval, so the viewer may decide it.
async function prepareToolApproval(page: Page, request: APIRequestContext): Promise<string> {
  const orgId = await prepareEmptySession(page)
  await execPostgresSql(`INSERT INTO org_members (id, org_id, user_id, email, role) VALUES
    ('${orgId}-viewer', '${orgId}', 'dev-user', 'ana.ruiz@acme.test', 'admin'),
    ('${orgId}-starter', '${orgId}', 'jon.lee', 'jon.lee@acme.test', 'editor')`)
  const as = (user: string) => ({ 'Content-Type': 'application/json', 'x-org-id': orgId, 'x-user-id': user })
  const policy = await request.post(`${API_URL}/org/tool-approval-policy`, { headers: as('dev-user'), data: { tool: 'slack.post', required: true } })
  expect(policy.ok(), await policy.text()).toBe(true)
  const dualControl = await request.post(`${API_URL}/org/config`, {
    headers: as('dev-user'),
    data: { key: 'approvals.requireSecondPerson', value: true },
  })
  expect(dualControl.ok(), await dualControl.text()).toBe(true)
  const workflow = {
    id: `home-refund-${orgId}`, name: 'Customer refunds',
    nodes: [{ id: 'refund', type: 'tool', label: 'Refund $49.00', config: { tool: 'slack.post', input: { credential: 'missing', text: 'Refund 49.00' } } }],
    edges: [],
  }
  const started = await request.post(`${API_URL}/start`, { headers: as('jon.lee'), data: workflow })
  expect(started.ok(), await started.text()).toBe(true)
  let approvalId = ''
  await expect.poll(async () => {
    const inbox = await request.get(`${API_URL}/v1/needs-you?dayStart=${encodeURIComponent(new Date(Date.now() - 3_600_000).toISOString())}`, { headers: as('dev-user') })
    const items = ((await inbox.json()) as { data: { items: Array<{ kind: string; id?: string }> } }).data.items
    approvalId = items.find((item) => item.kind === 'tool_approval')?.id ?? ''
    return approvalId
  }, { timeout: 30_000 }).not.toBe('')
  return approvalId
}

test('Home decides a tool approval in its pane with the keyboard', async ({ page, request }) => {
  await page.setViewportSize({ width: 1440, height: 1000 })
  const approvalId = await prepareToolApproval(page, request)
  await page.goto('/')

  const detail = page.getByTestId('home-decision-detail')
  await expect(detail.getByRole('heading', { name: 'Approve Refund $49.00?' })).toBeVisible()
  await expect(detail.getByTestId('home-detail-call')).toContainText('slack.post')
  await expect(detail.getByTestId('home-detail-deciders')).toContainText('You')
  await expect(detail.getByTestId('home-detail-deciders')).toContainText('not Jon L., who started this run')
  await expect(detail.getByTestId('home-detail-approve')).toHaveAttribute('aria-keyshortcuts', 'a')
  await captureWorkspace(page, 'web-en-home-decision-detail')

  // A key moves through the list first; A then decides the selected request once it has settled.
  const row = page.getByTestId(`home-inbox-row-tool_approval:${approvalId}`)
  await row.focus()
  await page.waitForTimeout(1_100)
  await page.keyboard.press('a')

  await expect(page.getByText('Approved: Refund $49.00')).toBeVisible()
  await expect(row).toHaveCount(0)
  const decided = await request.get(`${API_URL}/v1/needs-you/tool-approvals/${approvalId}`, {
    headers: { 'x-org-id': await page.evaluate(() => window.localStorage.getItem('janusly:activeOrg') ?? ''), 'x-user-id': 'dev-user' },
  })
  const view = ((await decided.json()) as { data: { approval: { status: string; decidedBy: { id: string } | null } } }).data.approval
  expect(view.status).toBe('approved')
  expect(view.decidedBy?.id).toBe('dev-user')
})
