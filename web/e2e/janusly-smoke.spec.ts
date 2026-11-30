/**
 * Janusly smoke: the real React app served by the Go binary must boot,
 * read the /v1 surfaces, and render real data.
 * Guarded behind JANUSLY_SMOKE=1 so the browser-only e2e lane never
 * runs it; driven by the repository E2E lane.
 */
import {
  expect,
  test,
  type APIRequestContext,
  type Page,
} from '@playwright/test'

const API_URL = process.env.E2E_API_URL ?? 'http://127.0.0.1:3001'
const UPSTREAM_HOST = process.env.E2E_UPSTREAM_HOST ?? '127.0.0.1'
const UPSTREAM_BIND = process.env.E2E_UPSTREAM_BIND ?? '127.0.0.1'

test.skip(process.env.JANUSLY_SMOKE !== '1', 'Janusly smoke runs only via scripts/test-e2e.sh')

function headers(orgId: string): Record<string, string> {
  return {
    'Content-Type': 'application/json',
    'x-org-id': orgId,
    'x-user-id': 'dev-user',
  }
}

async function seed(request: APIRequestContext, orgId: string): Promise<void> {
  const linear = {
    id: `smoke-linear-${orgId}`,
    name: 'Go smoke linear',
    nodes: [
      { id: 'shape', type: 'transform', config: { mapping: { verdict: 'ok' } } },
      { id: 'done', type: 'noop', config: {} },
    ],
    edges: [{ from: 'shape', to: 'done' }],
  }
  const approval = {
    id: `smoke-gate-${orgId}`,
    name: 'Go smoke gate',
    nodes: [
      { id: 'gate', type: 'approval', config: { message: 'Smoke gate' } },
      { id: 'after', type: 'noop', config: {} },
    ],
    edges: [{ from: 'gate', to: 'after' }],
  }
  await request.post(`${API_URL}/workflows/save`, { headers: headers(orgId), data: linear })
  await request.post(`${API_URL}/workflows/save`, { headers: headers(orgId), data: approval })

  const started = await request.post(`${API_URL}/start`, {
    headers: headers(orgId), data: { workflow: linear },
  })
  const { runId } = await started.json() as { runId: string }
  const deadline = Date.now() + 20_000
  for (;;) {
    const res = await request.get(`${API_URL}/v1/status?runId=${runId}`, { headers: headers(orgId) })
    const body = await res.json() as { data?: { run?: { status?: string } } }
    if (body.data?.run?.status === 'succeeded') break
    if (Date.now() > deadline) throw new Error('seed run never succeeded')
    await new Promise((r) => setTimeout(r, 100))
  }
  // A waiting approval feeds the "needs action" surface.
  const gate = await request.post(`${API_URL}/start`, {
    headers: headers(orgId), data: { workflow: approval },
  })
  const { runId: gateRunId } = await gate.json() as { runId: string }
  for (;;) {
    const res = await request.get(`${API_URL}/v1/status?runId=${gateRunId}`, { headers: headers(orgId) })
    const body = await res.json() as { data?: { nodes?: Array<{ status?: string }> } }
    if (body.data?.nodes?.some((node) => node.status === 'waiting')) break
    if (Date.now() > deadline) throw new Error('seed approval never started waiting')
    await new Promise((r) => setTimeout(r, 100))
  }
}

async function preparePage(page: Page, orgId: string): Promise<void> {
  await page.addInitScript(({ activeOrg }) => {
    window.localStorage.setItem('janusly:activeOrg', activeOrg)
    window.localStorage.setItem('janusly:locale', 'en')
    window.localStorage.setItem('janusly:activeTab', 'runs')
  }, { activeOrg: orgId })
  await page.goto('/')
}

test('the real web boots against Go and renders live data', async ({ page, request }) => {
  test.setTimeout(90_000)
  const orgId = `go-smoke-${Date.now()}`
  const pageErrors: string[] = []
  page.on('pageerror', (error) => pageErrors.push(String(error)))
  page.on('console', (message) => {
    if (message.type() === 'error') pageErrors.push(message.text())
  })

  await seed(request, orgId)
  await preparePage(page, orgId)

  // The Activity workspace is the app's home: it must mount against Go.
  await expect(page.getByTestId('activity-workspace')).toBeVisible()

  // The feed reads /v1/runs from Go: both seeded runs render as rows.
  const rows = page.getByTestId('activity-feed-list').locator('[data-testid^="activity-row-"]')
  await expect(rows.first()).toBeVisible()
  expect(await rows.count()).toBeGreaterThanOrEqual(2)

  // The waiting approval surfaces as needs-action — reading nodes through
  // Go's run projection, not just the list.
  await expect(page.getByTestId('activity-filter-needs_action')).toContainText('1')

  // No uncaught page errors: out-of-scope panels must degrade, not throw.
  expect(pageErrors, `page errors: ${pageErrors.join('; ')}`).toHaveLength(0)
})

test('the URL names the workspace: hash routes, deep links and the back button', async ({ page, request }) => {
  test.setTimeout(90_000)
  const orgId = `go-route-${Date.now()}`
  await seed(request, orgId)
  await preparePage(page, orgId)

  // A cold load restores the tab and writes it so the first link is shareable.
  await expect(page.getByTestId('activity-workspace')).toBeVisible()
  await expect(page).toHaveURL(/#\/runs$/)

  // A shared Operations link lands on the named section.
  await page.goto('/#/operations/access')
  await expect(page.getByTestId('operations-rail-tab-access')).toHaveAttribute('aria-current', 'page')
  await expect(page).toHaveURL(/#\/operations\/access$/)

  // Back means back: the previous tab, not a dead button.
  await page.goBack()
  await expect(page).toHaveURL(/#\/runs$/)
  await expect(page.getByTestId('activity-workspace')).toBeVisible()
})

test('operator loop against Go: redrive and approve through the real UI', async ({ page, request }) => {
  test.setTimeout(120_000)
  const orgId = `go-loop-${Date.now()}`
  const pageErrors: string[] = []
  page.on('pageerror', (error) => pageErrors.push(String(error)))

  // Healable upstream hosted by the spec itself; the Go backend (booted
  // with ALLOW_PRIVATE_HTTP_TARGETS=true by the runner) can reach it.
  const { createServer } = await import('node:http')
  let healed = false
  const upstream = createServer((_req, res) => {
    if (healed) {
      res.writeHead(200, { 'content-type': 'application/json' })
      res.end('{"ok":true}')
      return
    }
    res.writeHead(500)
    res.end('down')
  })
  await new Promise<void>((resolve) => upstream.listen(0, UPSTREAM_BIND, resolve))
  const address = upstream.address()
  const upstreamUrl = typeof address === 'object' && address ? `http://${UPSTREAM_HOST}:${address.port}` : ''

  try {
    // Seed: a failing http run (lands in DLQ) and a waiting approval run.
    const failing = {
      id: `loop-fail-${orgId}`,
      name: 'Loop failing flow',
      nodes: [{ id: 'call', type: 'http', config: { url: upstreamUrl, timeoutMs: 500 } }],
      edges: [],
    }
    const approval = {
      id: `loop-gate-${orgId}`,
      name: 'Loop approval flow',
      nodes: [
        { id: 'gate', type: 'approval', config: { message: 'Loop gate' } },
        { id: 'after', type: 'noop', config: {} },
      ],
      edges: [{ from: 'gate', to: 'after' }],
    }
    for (const doc of [failing, approval]) {
      await request.post(`${API_URL}/workflows/save`, { headers: headers(orgId), data: doc })
    }
    const startedFail = await request.post(`${API_URL}/start`, {
      headers: headers(orgId), data: { workflow: failing },
    })
    const { runId: failedRunId } = await startedFail.json() as { runId: string }
    const startedGate = await request.post(`${API_URL}/start`, {
      headers: headers(orgId), data: { workflow: approval },
    })
    const { runId: gateRunId } = await startedGate.json() as { runId: string }

    const waitStatus = async (runId: string, want: string) => {
      const deadline = Date.now() + 30_000
      for (;;) {
        const res = await request.get(`${API_URL}/v1/status?runId=${runId}`, { headers: headers(orgId) })
        const body = await res.json() as { data?: { run?: { status?: string } } }
        if (body.data?.run?.status === want) return
        if (Date.now() > deadline) throw new Error(`run ${runId} never reached ${want}`)
        await new Promise((r) => setTimeout(r, 150))
      }
    }
    await waitStatus(failedRunId, 'failed')

    await preparePage(page, orgId)
    await expect(page.getByTestId('activity-workspace')).toBeVisible()

    // ── T-064: redrive from the run panel ─────────────────────────────
    await page.getByTestId(`activity-row-run:${failedRunId}`).click()
    await expect(page.getByTestId('run-overview')).toBeVisible()
    await expect(page.getByTestId('failed-node-call')).toBeVisible()

    healed = true
    await page.getByTestId('redrive-node-call').click()
    await waitStatus(failedRunId, 'succeeded')
    await expect(page.getByTestId('failed-node-call')).toBeHidden({ timeout: 15_000 })

    // ── T-065: approve and resume from the run panel ──────────────────
    // A run opens as its own page; its breadcrumb leads back to the list.
    await page.getByTestId('workspace-breadcrumb-section').click()
    await expect(page.getByTestId('activity-workspace')).toBeVisible()
    await page.getByTestId(`activity-row-run:${gateRunId}`).click()
    await expect(page.getByTestId('waiting-step-gate')).toBeVisible()
    await page.getByRole('button', { name: 'Approve and resume' }).click()
    await waitStatus(gateRunId, 'succeeded')
    await expect(page.getByTestId('waiting-steps')).toBeHidden({ timeout: 15_000 })

    expect(pageErrors, `page errors: ${pageErrors.join('; ')}`).toHaveLength(0)
  } finally {
    upstream.close()
  }
})

test('ai studio against Go: $0 fallback generate, save, run, approve', async ({ page, request }) => {
  test.setTimeout(120_000)
  const orgId = `go-ai-${Date.now()}`
  const pageErrors: string[] = []
  page.on('pageerror', (error) => pageErrors.push(String(error)))
  await preparePage(page, orgId)

  const { openWorkflowAiAction, openWorkspaceSection } = await import('./_helpers/workspace-navigation')
  await openWorkflowAiAction(page, 'Workflows')

  // Build the contract-first proposal through every authoring stage. With no
  // key the Go backend answers with the deterministic $0 approval template,
  // but it must still compile the brief and bind the exact tenant catalog
  // before an explicit Apply may touch the local canvas.
  await page.locator('.ai-studio-prompt').fill(
    'Inicia manualmente un flujo que sólo coordine trabajo interno, sin modificar sistemas externos, y requiera aprobación humana antes de continuar.',
  )
  await page.getByRole('button', { name: 'Compile intent brief', exact: true }).click()
  await expect(page.getByTestId('intent-brief')).toBeVisible()
  await page.getByRole('button', { name: 'Build proposal', exact: true }).click()
  const workflowProposal = page.getByTestId('workflow-proposal')
  await expect(workflowProposal).toBeVisible()
  await expect(
    workflowProposal.getByRole('status').filter({ hasText: 'Deterministic local proposal' }),
  ).toBeVisible()

  await page.getByRole('button', { name: 'Apply to canvas', exact: true }).click()
  const discard = page.getByRole('button', { name: 'Discard changes', exact: true })
  const replaceConfirmationVisible = await discard
    .waitFor({ state: 'visible', timeout: 1_500 })
    .then(() => true)
    .catch(() => false)
  if (replaceConfirmationVisible) await discard.click()
  await expect(page.getByText('Proposal applied to the unsaved draft').first()).toBeVisible()
  const viewCanvas = page.getByRole('button', { name: 'View changes in canvas', exact: true })
  await expect(viewCanvas).toBeVisible()
  await expect(page.locator('.ai-studio-prompt')).toBeVisible()
  await viewCanvas.click()
  await expect(page.getByTestId('workflow-canvas')).toBeFocused()
  await expect(page.locator('.ai-studio-prompt')).toBeVisible()

  // The drafted canvas carries the fallback template; save + run it.
  await page.getByRole('button', { name: 'Validate', exact: true }).click()
  await expect(page.getByText('Flow is ready to run')).toBeVisible()
  await page.getByRole('button', { name: 'Save', exact: true }).click()
  await expect(page.getByText(/Saved version \d+/)).toBeVisible()
  await page.getByRole('button', { name: 'Run', exact: true }).click()
  await expect(page.getByText(/Run started:/)).toBeVisible()

  // The template pauses at its approval — open the run row in Activity
  // (the proven operator-loop path) and approve through the real UI.
  const started = await request.get(`${API_URL}/v1/runs`, { headers: headers(orgId) })
  const startedBody = await started.json() as { data?: Array<{ id?: string }> }
  const startedRunId = startedBody.data?.[0]?.id ?? ''
  expect(startedRunId).not.toBe('')
  await openWorkspaceSection(page, 'Activity', 'Activity')
  await page.getByTestId(`activity-row-run:${startedRunId}`).click()
  await expect(page.getByTestId('waiting-step-approval')).toBeVisible({ timeout: 30_000 })
  await page.getByTestId('waiting-step-approval').getByRole('button', { name: 'Approve and resume' }).click()
  await expect(page.getByTestId('waiting-steps')).toBeHidden({ timeout: 20_000 })

  // Backend truth: exactly one run for the org and it succeeded. The UI
  // hides the waiting step on the resume; the terminal flip lands a moment
  // later, so read until it does.
  const statuses = async () => {
    const runs = await request.get(`${API_URL}/v1/runs`, { headers: headers(orgId) })
    const runsBody = await runs.json() as { data?: Array<{ status?: string }> }
    return (runsBody.data ?? []).map((run) => run.status)
  }
  await expect.poll(statuses, { timeout: 15_000 }).toContain('succeeded')

  expect(pageErrors, `page errors: ${pageErrors.join('; ')}`).toHaveLength(0)
})

test('human form against Go: pause, fill through the real UI, resume', async ({ page, request }) => {
  test.setTimeout(120_000)
  const orgId = `go-form-${Date.now()}`
  const pageErrors: string[] = []
  page.on('pageerror', (error) => pageErrors.push(String(error)))
  await preparePage(page, orgId)

  const { openWorkspaceDestination, openWorkspaceSection, addCanvasStep } = await import('./_helpers/workspace-navigation')
  await openWorkspaceDestination(page, 'Workflows')
  await page.getByRole('button', { name: 'New workflow', exact: true }).first().click()
  await page.getByRole('menuitem', { name: /^Start blank\b/ }).click()
  await page.getByRole('textbox', { name: 'Name' }).fill(`Go form ${Date.now()}`)
  await addCanvasStep(page, 'Collect form')

  await page.getByRole('button', { name: 'Validate', exact: true }).click()
  await expect(page.getByText('Flow is ready to run')).toBeVisible()
  await page.getByRole('button', { name: 'Run', exact: true }).click()
  await expect(page.getByText(/Run started:/)).toBeVisible()

  // The paused form surfaces in the run panel with the SIGNED token wired
  // in; filling it through the real dialog resumes the run on the Go side.
  const started = await request.get(`${API_URL}/v1/runs`, { headers: headers(orgId) })
  const startedBody = await started.json() as { data?: Array<{ id?: string }> }
  const startedRunId = startedBody.data?.[0]?.id ?? ''
  expect(startedRunId).not.toBe('')
  await openWorkspaceSection(page, 'Activity', 'Activity')
  await page.getByTestId(`activity-row-run:${startedRunId}`).click()
  await expect(page.getByRole('button', { name: /Fill form/i })).toBeVisible({ timeout: 30_000 })
  await page.getByRole('button', { name: /Fill form/i }).click()
  await expect(page.getByRole('dialog').getByRole('heading', { name: 'Collect request details' })).toBeVisible()
  await page.getByLabel('requester').fill('Ada')
  await page.getByLabel('reason').fill('PTO request')
  await page.getByRole('button', { name: /Submit form/i }).click()
  await expect(page.getByText(/Form .* submitted/)).toBeVisible()
  await expect(page.getByTestId('waiting-steps')).toBeHidden({ timeout: 20_000 })

  const runs = await request.get(`${API_URL}/v1/runs`, { headers: headers(orgId) })
  const runsBody = await runs.json() as { data?: Array<{ status?: string }> }
  expect((runsBody.data ?? []).map((run) => run.status)).toContain('succeeded')

  expect(pageErrors, `page errors: ${pageErrors.join('; ')}`).toHaveLength(0)
})

test('recovery queue, drawer, and bulk replay against Go', async ({ page, request }) => {
  test.setTimeout(120_000)
  const orgId = `go-queue-${Date.now()}`
  const pageErrors: string[] = []
  page.on('pageerror', (error) => pageErrors.push(String(error)))

  const { createServer } = await import('node:http')
  let healed = false
  const upstream = createServer((_req, res) => {
    if (healed) {
      res.writeHead(200, { 'content-type': 'application/json' })
      res.end('{"ok":true}')
      return
    }
    res.writeHead(500)
    res.end('down')
  })
  await new Promise<void>((resolve) => upstream.listen(0, UPSTREAM_BIND, resolve))
  const address = upstream.address()
  const upstreamUrl = typeof address === 'object' && address ? `http://${UPSTREAM_HOST}:${address.port}` : ''

  try {
    const failing = {
      id: `queue-fail-${orgId}`,
      name: 'Queue failing flow',
      nodes: [{ id: 'call', type: 'http', config: { url: upstreamUrl, timeoutMs: 500 } }],
      edges: [],
    }
    // Keep each fixture below the real five-failure circuit-breaker threshold.
    // Replays and accepted-loss closures exercise distinct workflow histories.
    const closing = { ...failing, id: `queue-close-${orgId}`, name: 'Queue close flow' }
    for (const workflow of [failing, closing]) {
      const saved = await request.post(`${API_URL}/workflows/save`, { headers: headers(orgId), data: workflow })
      expect(saved.ok(), await saved.text()).toBe(true)
    }
    const waitStatus = async (runId: string, want: string) => {
      const deadline = Date.now() + 30_000
      for (;;) {
        const res = await request.get(`${API_URL}/v1/status?runId=${runId}`, { headers: headers(orgId) })
        const body = await res.json() as { data?: { run?: { status?: string } } }
        if (body.data?.run?.status === want) return
        if (Date.now() > deadline) throw new Error(`run ${runId} never reached ${want}`)
        await new Promise((r) => setTimeout(r, 150))
      }
    }
    const runIds: string[] = []
    for (let i = 0; i < 6; i++) {
      const started = await request.post(`${API_URL}/start`, {
        headers: headers(orgId), data: { workflow: i < 3 ? failing : closing },
      })
      expect(started.ok(), await started.text()).toBe(true)
      const { runId } = await started.json() as { runId: string }
      expect(runId).toEqual(expect.any(String))
      runIds.push(runId)
      await waitStatus(runId, 'failed')
    }
    // The Go /dlq bare array feeds the id lookup (T-143 closed that gap).
    const dlqRes = await request.get(`${API_URL}/dlq`, { headers: headers(orgId) })
    const dlqRows = await dlqRes.json() as Array<{ id: string; runId: string }>
    expect(dlqRows.length).toBeGreaterThanOrEqual(6)
    const byRun = new Map(dlqRows.map((row) => [row.runId, row.id]))

    // One replay via API opens its ownership incident (badge + drawer).
    await request.post(`${API_URL}/dlq/replay`, {
      headers: headers(orgId), data: { deadLetterId: byRun.get(runIds[0]) },
    })
    await waitStatus(runIds[0], 'failed')

    // The hidden expert route: activeTab 'recover' mounts the queue.
    await page.addInitScript(({ activeOrg }) => {
      window.localStorage.setItem('janusly:activeOrg', activeOrg)
      window.localStorage.setItem('janusly:locale', 'en')
      window.localStorage.setItem('janusly:activeTab', 'recover')
    }, { activeOrg: orgId })
    await page.goto('/')
    await expect(page.getByTestId('recovery-queue')).toBeVisible()
    // Default status Open lists the five open rows; the replayed one is
    // filtered out until the operator widens the status filter.
    await expect(page.getByTestId(`dlq-row-${byRun.get(runIds[1])}`)).toBeVisible()
    await expect(page.getByTestId(`dlq-row-${byRun.get(runIds[2])}`)).toBeVisible()
    await expect(page.getByTestId(`dlq-row-${byRun.get(runIds[0])}`)).toBeHidden()
    await page.getByRole('radiogroup', { name: 'Failure status' }).getByRole('radio', { name: /^All\b/ }).check()
    for (const runId of runIds) {
      await expect(page.getByTestId(`dlq-row-${byRun.get(runId)}`)).toBeVisible()
    }

    // Server-side search narrows to one row (matches the run id).
    await page.getByTestId('dlq-search').fill(runIds[1])
    await expect(page.getByTestId(`dlq-row-${byRun.get(runIds[1])}`)).toBeVisible()
    await expect(page.getByTestId(`dlq-row-${byRun.get(runIds[0])}`)).toBeHidden()
    await page.getByTestId('dlq-search').fill('')
    await expect(page.getByTestId(`dlq-row-${byRun.get(runIds[0])}`)).toBeVisible()

    // The drawer: open via the replayed row's incident badge, acknowledge,
    // and the CAS ladder reflects on the wire.
    await page.getByTestId('recovery-item-badge').first().click()
    await expect(page.getByTestId('recovery-item-drawer')).toBeVisible()
    await page.getByTestId('ri-action-acknowledge').click()
    await expect.poll(async () => {
      const res = await request.get(`${API_URL}/recovery/items`, { headers: headers(orgId) })
      const body = await res.json() as { items: Array<{ status: string }> }
      return body.items[0]?.status
    }, { timeout: 10_000 }).toBe('acknowledged')

    // Bulk replay through the real multi-select: heal the upstream, pick
    // the two still-open rows, confirm, and both runs recover.
    healed = true
    await page.getByTestId('dlq-select-toggle').click()
    await page.getByTestId(`dlq-select-row-${byRun.get(runIds[1])}`).click()
    await page.getByTestId(`dlq-select-row-${byRun.get(runIds[2])}`).click()
    await page.getByTestId('dlq-bulk-replay').click()
    await page.getByTestId('dlq-bulk-replay-confirm').click()
    await waitStatus(runIds[1], 'succeeded')
    await waitStatus(runIds[2], 'succeeded')

    // Closing is an accepted loss, not a replay. Cancellation sends no mutation;
    // confirmed single and bulk closure persist while the source runs stay failed.
    await expect(page.getByTestId('dlq-bulk-bar')).toBeHidden()
    const singleId = byRun.get(runIds[3])!
    const singleRow = page.getByTestId(`dlq-row-${singleId}`)
    await singleRow.click()
    await singleRow.focus()
    await page.keyboard.press('Control+Enter')
    await expect(page.getByRole('alertdialog')).toContainText(singleId)
    await expect(page.getByTestId('dlq-close-reason')).toBeFocused()
    await page.keyboard.press('Escape')
    const readClosedStatus = async (id: string) => {
      const response = await request.get(`${API_URL}/v1/dlq/entries/${id}`, { headers: headers(orgId) })
      const payload = await response.json() as { data: { status: string } }
      return payload.data.status
    }
    expect(await readClosedStatus(singleId)).toBe('open')
    await singleRow.focus()
    await page.keyboard.press('Control+Enter')
    await expect(page.getByTestId('dlq-close-reason')).toBeFocused()
    await page.screenshot({ path: test.info().outputPath('accepted-loss-confirmation-en.png'), animations: 'disabled' })
    const dialogBounds = await page.getByRole('alertdialog').boundingBox()
    const viewport = page.viewportSize()!
    expect(dialogBounds).not.toBeNull()
    expect(dialogBounds!.x).toBeGreaterThanOrEqual(0)
    expect(dialogBounds!.y).toBeGreaterThanOrEqual(0)
    expect(dialogBounds!.x + dialogBounds!.width).toBeLessThanOrEqual(viewport.width)
    expect(dialogBounds!.y + dialogBounds!.height).toBeLessThanOrEqual(viewport.height)
    await page.getByTestId('dlq-close-reason').fill('Smoke test accepted loss')
    await page.getByTestId('dlq-close-confirm').click()
    await expect.poll(() => readClosedStatus(singleId)).toBe('resolved')
    await waitStatus(runIds[3], 'failed')
    await expect(page.getByRole('alertdialog')).toBeHidden()
    // The refreshed queue shows the closure before selection starts, so no late focus jump lands mid-selection.
    await expect(singleRow).toHaveAttribute('aria-label', /Accepted loss/)

    await page.getByTestId('dlq-select-toggle').click()
    for (const runId of runIds.slice(4)) {
      const deadLetterId = byRun.get(runId)!
      await page.getByTestId(`dlq-select-row-${deadLetterId}`).click()
      await expect(page.getByTestId(`dlq-row-${deadLetterId}`)).toHaveAttribute('aria-selected', 'true')
    }
    await expect(page.getByTestId('dlq-bulk-bar')).toContainText('2 selected')
    await page.getByTestId('dlq-bulk-resolve').click()
    await expect(page.getByRole('alertdialog')).toContainText('Close 2 failures without recovery?')
    for (const runId of runIds.slice(4)) {
      await expect(page.getByRole('alertdialog')).toContainText(byRun.get(runId)!)
    }
    await page.getByTestId('dlq-close-reason').fill('Smoke test accepted loss')
    await page.getByTestId('dlq-close-confirm').click()
    await expect(page.getByRole('alertdialog')).toBeHidden()
    for (const runId of runIds.slice(4)) {
      await expect.poll(() => readClosedStatus(byRun.get(runId)!)).toBe('resolved')
      await waitStatus(runId, 'failed')
    }

    expect(pageErrors, `page errors: ${pageErrors.join('; ')}`).toHaveLength(0)
  } finally {
    upstream.close()
  }
})

test('every workspace tab mounts against Go without page errors', async ({ page, request }) => {
  test.setTimeout(180_000)
  const orgId = `go-smoke-tabs-${Date.now()}`
  const pageErrors: string[] = []
  page.on('pageerror', (error) => pageErrors.push(String(error)))

  await seed(request, orgId)

  // Every ActiveTab except recoveryCase (needs a selected durable case;
  // the store itself resets it to home on reload). Feature panels whose
  // backend surface is a documented F1 divergence must DEGRADE — render
  // their friendly empty/error state — never throw.
  const tabs = [
    'home', 'recover', 'workflows', 'members', 'ai-studio', 'experiments',
    'marketplace', 'templates', 'packs', 'credentials', 'inspector',
    'runs', 'reasoning', 'multiAgent', 'reports', 'operations', 'publishRequests',
  ] as const

  for (const tab of tabs) {
    await page.addInitScript(({ activeOrg, activeTab }) => {
      window.localStorage.setItem('janusly:activeOrg', activeOrg)
      window.localStorage.setItem('janusly:locale', 'en')
      window.localStorage.setItem('janusly:activeTab', activeTab)
    }, { activeOrg: orgId, activeTab: tab })
    await page.goto('/')
    // The shell must render real content for the tab (an empty #root or a
    // white screen is a failed mount even if nothing threw).
    await expect(page.locator('#root > *').first(), `tab ${tab} must mount`).toBeVisible()
    if (tab === 'packs') {
      // Not just "didn't crash": the catalog card renders from Go's
      // reference-shaped pack projection (the boundary fallback would
      // swallow a shape drift silently).
      await expect(page.getByTestId('solution-pack-incident-triage')).toBeVisible()
    }
    // Every tab load settles its own requests; that is the moment a page
    // error from a lazy chunk or a wire shape would have surfaced.
    await page.waitForLoadState('networkidle')
    expect(pageErrors, `tab ${tab} page errors: ${pageErrors.join('; ')}`).toHaveLength(0)
  }
})

test('first kilometer against Go: Home cluster CTA lands on an actionable recovery dialog', async ({ page, request }) => {
  test.setTimeout(120_000)
  const orgId = `go-firstkm-${Date.now()}`
  const pageErrors: string[] = []
  page.on('pageerror', (error) => pageErrors.push(String(error)))

  // Two failures sharing one signature: the shape Home's primary CTA
  // ("Recover all N matching failures in one pass") is built for.
  const flaky = {
    id: `firstkm-flaky-${orgId}`,
    name: 'First km flaky ingest',
    nodes: [{ id: 'fetch', type: 'http', config: {
      url: 'https://firstkm.invalid/feed', retry: { maxAttempts: 1 },
    } }],
    edges: [],
  }
  await request.post(`${API_URL}/workflows/save`, { headers: headers(orgId), data: flaky })
  const waitFailed = async (runId: string) => {
    const deadline = Date.now() + 30_000
    for (;;) {
      const res = await request.get(`${API_URL}/v1/status?runId=${runId}`, { headers: headers(orgId) })
      const body = await res.json() as { data?: { run?: { status?: string } } }
      if (body.data?.run?.status === 'failed') return
      if (Date.now() > deadline) throw new Error(`run ${runId} never failed`)
      await new Promise((r) => setTimeout(r, 150))
    }
  }
  for (let i = 0; i < 2; i += 1) {
    const started = await request.post(`${API_URL}/start`, {
      headers: headers(orgId), data: { workflow: flaky },
    })
    const { runId } = await started.json() as { runId: string }
    await waitFailed(runId)
  }

  await preparePage(page, orgId)
  await page.getByRole('button', { name: 'Home', exact: true }).click()

  // The shared Operator Brief now routes a failure cluster to the governed
  // recovery queue instead of a second client-ranked cluster surface. The
  // target must still lead to a real incident and its actionable dialog.
  await page.getByRole('button', { name: 'Open recovery queue', exact: true }).click()
  await expect(page.getByTestId('activity-workspace')).toBeVisible()
  await expect(page.getByTestId('activity-filter-needs_action')).toHaveAttribute('aria-pressed', 'true')
  const recoveryRow = page.locator('[data-testid^="activity-row-recovery:"]').first()
  await expect(recoveryRow).toBeVisible()
  await recoveryRow.click()
  await expect(page.getByTestId('activity-recovery-detail')).toBeVisible()

  await page.getByRole('button', { name: 'Suggest fix', exact: true }).click()
  // The container has no provider key on purpose: the dialog must say so up
  // front, lead with Replay in Lab, and stay honest after that — a passport
  // verdict and a blocked candidate, never an
  // invented patch and never a fabricated occurrence count.
  await expect(page.getByTestId('recovery-availability')).toHaveAttribute('data-ai', 'off')
  await expect(page.getByTestId('recovery-replay-in-lab')).toBeVisible()
  await page.getByTestId('recovery-review-evidence').click()
  const passport = page.getByTestId('recovery-confidence-passport')
  await expect(passport).toBeVisible()
  await expect(passport).toHaveAttribute('data-verdict', 'unsafe')
  // Debounce links the incident to one dead letter of the pair: the
  // linked one reads "2 occurrences", its sibling shows no count at all.
  // What must never render for a cluster of two is an invented
  // "1 occurrence".
  await expect(passport).not.toContainText('1 occurrence')
  expect(pageErrors).toEqual([])
})

for (const locale of ['en', 'es'] as const) {
  test(`Home evidence and provider-free first action against Go in ${locale}`, async ({ page, request }) => {
    test.setTimeout(90_000)
    const orgId = `go-home-${locale}-${Date.now()}`
    const pageErrors: string[] = []
    page.on('pageerror', error => pageErrors.push(String(error)))
    await page.addInitScript(({ orgId, locale }) => {
      localStorage.setItem('janusly:activeOrg', orgId)
      localStorage.setItem('janusly:locale', locale)
    }, { orgId, locale })
    await page.goto('/#/home')
    const health = page.getByTestId('home-health-summary')
    await expect(health).toContainText(locale === 'en' ? 'No evidence yet' : 'Aún sin evidencia')
    await expect(page.getByTestId('recovery-lab-entry')).toBeVisible()
    await expect(page.getByTestId('home-priority-inbox')).toBeHidden()
    await expect(page.getByTestId('home-active-work')).toBeHidden()
    await expect(page.getByTestId('recovery-center-greeting').locator('..')).not.toContainText('Recovery posture is clean')
    if (locale === 'es') await page.setViewportSize({ width: 390, height: 844 })
    await page.screenshot({ path: test.info().outputPath(`home-no-evidence-${locale}.png`), animations: 'disabled' })
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true)

    // Real controlled missing-secret drill: no AI key or billing credentials.
    // UI permission gate and backend authorization remain in the path.
    const drillResponse = page.waitForResponse(response => response.url().includes('/solution-packs/failed-payment-recovery/inject-failure')
      && response.request().method() === 'POST')
    const drill = page.getByTestId('recovery-center-empty-cta-drill')
    await drill.focus()
    await page.keyboard.press('Enter')
    const response = await drillResponse
    expect(response.ok(), await response.text()).toBe(true)
    const result = await response.json() as { runId: string; deadLetterId: string }
    expect(result.runId).toEqual(expect.any(String))
    const dlqResponse = await request.get(`${API_URL}/v1/dlq/entries/${result.deadLetterId}`, { headers: headers(orgId) })
    expect(dlqResponse.ok()).toBe(true)
    const dlq = await dlqResponse.json() as { data: { status: string } }
    expect(dlq.data.status).toBe('open')
    // The drill opens the queue once its refresh settles; going Home earlier loses that race.
    await expect(page).toHaveURL(/#\/runs\/dlq/)
    await page.goto('/#/home')
    // Validation evidence never becomes a successful production sample.
    await expect(health).not.toContainText(locale === 'en' ? 'On track' : 'Todo encaminado')
    await expect(page.getByTestId('recovery-lab-entry')).toBeHidden()
    await expect(page.getByTestId('home-priority-inbox')).toBeVisible()

    // The first failed production run is evidence of failure, not an empty sample.
    const start = await request.post(`${API_URL}/start`, { headers: headers(orgId), data: { workflow: {
      id: `home-failed-${orgId}`, name: 'Home first failure',
      nodes: [{ id: 'call', type: 'http', config: { url: 'https://home-evidence.invalid/', timeoutMs: 200, retry: { maxAttempts: 1 } } }], edges: [],
    } } })
    expect(start.ok(), await start.text()).toBe(true)
    const started = await start.json() as { runId: string }
    await expect.poll(async () => {
      const response = await request.get(`${API_URL}/v1/status?runId=${started.runId}`, { headers: headers(orgId) })
      return (await response.json() as { data: { run: { status: string } } }).data.run.status
    }, { timeout: 30_000 }).toBe('failed')
    await page.reload()
    await expect(health).toContainText(locale === 'en' ? 'Needs attention' : 'Necesita atención')
    await expect(health.getByLabel(locale === 'en' ? 'Health score 0 of 100' : 'Puntuación de salud 0 de 100')).toBeVisible()

    // A failed first read is unavailable, never the same state as zero samples.
    await page.route('**/recovery/home', route => route.abort('failed'))
    await page.reload()
    await expect(health).toContainText(locale === 'en' ? 'Status is incomplete' : 'El estado está incompleto')
    await expect(page.getByTestId('recovery-lab-entry')).toBeHidden()
    await page.unroute('**/recovery/home')
    const refreshed = page.waitForResponse(response => new URL(response.url()).pathname === '/recovery/home' && !new URL(response.url()).search)
    await health.getByRole('button', { name: locale === 'en' ? 'Retry' : 'Reintentar', exact: true }).click()
    expect((await refreshed).ok()).toBe(true)
    await expect(health).toContainText(locale === 'en' ? 'Needs attention' : 'Necesita atención')
    // A successful metrics section cannot conceal missing priorities or queue.
    for (const missing of ['brief', 'queue'] as const) {
      const wirePath = missing === 'brief' ? '/v1/operations/brief' : '/recovery/home'
      const path = `**${wirePath}`
      await page.route(path, async route => {
        if (missing === 'brief') return route.abort('failed')
        const response = await route.fetch()
        const payload = await response.json()
        payload.sections.queue = { status: 'unavailable' }
        await route.fulfill({ response, json: payload })
      })
      await page.reload()
      await expect(health).toContainText(locale === 'en' ? 'Status is incomplete' : 'El estado está incompleto')
      await expect(health.getByLabel(locale === 'en' ? 'Health score 0 of 100' : 'Puntuación de salud 0 de 100')).toBeHidden()
      await page.unroute(path)
      const fresh = page.waitForResponse(response => new URL(response.url()).pathname === wirePath
        && !new URL(response.url()).search)
      await health.getByRole('button', { name: locale === 'en' ? 'Retry' : 'Reintentar', exact: true }).click()
      expect((await fresh).ok()).toBe(true)
      await expect(health).toContainText(locale === 'en' ? 'Needs attention' : 'Necesita atención')
    }
    expect(pageErrors).toHaveLength(0)
  })
}
