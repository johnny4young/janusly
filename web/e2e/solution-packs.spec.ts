import { openTemplatePacks, openWorkspaceDestination } from './_helpers/workspace-navigation'
import { mkdir } from 'node:fs/promises'
import { expect, test, type APIRequestContext, type Locator, type Page } from '@playwright/test'

const EVIDENCE_DIR = process.env.JANUSLY_EVIDENCE_DIR
const API_URL = process.env.E2E_API_URL ?? 'http://localhost:3001'

function installConsoleErrorGuards(page: Page) {
  const errors: string[] = []
  page.on('console', (message) => {
    if (message.type() === 'error') errors.push(message.text())
  })
  page.on('pageerror', (error) => errors.push(error.message))
  page.on('response', (response) => {
    if (response.status() >= 400) {
      errors.push(`${response.status()} ${new URL(response.url()).pathname}`)
    }
  })
  return errors
}

async function captureEvidence(locator: Locator, name: string): Promise<void> {
  await expect(locator).toBeVisible()
  if (!EVIDENCE_DIR) return
  await mkdir(EVIDENCE_DIR, { recursive: true })
  await locator.screenshot({ path: `${EVIDENCE_DIR}/${name}.png` })
}

async function dismissToasts(page: Page): Promise<void> {
  const toasts = page.locator('.toast-stack .toast')
  while ((await toasts.count()) > 0) await toasts.first().click()
  await expect(toasts).toHaveCount(0)
}

async function prepareSession(page: Page, locale: 'en' | 'es'): Promise<string> {
  const orgId = `solution-packs-${locale}-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`
  await page.addInitScript(({ activeOrg, selectedLocale }) => {
    window.localStorage.setItem('janusly:activeOrg', activeOrg)
    window.localStorage.setItem('janusly:locale', selectedLocale)
  }, { activeOrg: orgId, selectedLocale: locale })
  return orgId
}

async function pollRun(request: APIRequestContext, orgId: string, runId: string) {
  const deadline = Date.now() + 30_000
  while (Date.now() < deadline) {
    const response = await request.get(`${API_URL}/run?runId=${encodeURIComponent(runId)}`, {
      headers: { 'x-org-id': orgId, 'x-user-id': 'dev-user' },
    })
    expect(response.ok(), await response.text()).toBe(true)
    const snapshot = await response.json() as {
      run: { status: string }
      nodes: Array<{ nodeId: string; status: string }>
    }
    if (['succeeded', 'failed', 'cancelled', 'skipped'].includes(snapshot.run.status)) return snapshot
    await new Promise(resolve => setTimeout(resolve, 250))
  }
  throw new Error(`Run ${runId} did not reach a terminal status`)
}

test('Solution Packs install, sample-run, and recovery-drill flows work from the UI', async ({ page, request }) => {
  const browserErrors = installConsoleErrorGuards(page)

  const orgId = await prepareSession(page, 'en')
  await page.goto('/')
  await expect(page.getByText('dev-user')).toBeVisible()

  await openTemplatePacks(page)
  await expect(page.getByRole('heading', { name: 'Templates', exact: true })).toBeVisible()

  const incidentPack = page.getByTestId('solution-pack-incident-triage')
  await expect(incidentPack).toBeVisible()
  await expect(incidentPack.getByLabel('ops_github (github_token): Credential missing')).toBeVisible()
  await expect(incidentPack.getByLabel('ops_slack (slack_webhook): Credential missing')).toBeVisible()
  const checklist = incidentPack.getByRole('region', { name: /^Before installing/ })
  await expect(checklist).toContainText('0 of 2 ready')

  await incidentPack.getByTestId('pack-connect-incident-triage-ops_slack').click()
  const connectDialog = page.getByRole('dialog')
  await expect(connectDialog.getByLabel(/^Connection name/)).toHaveValue('ops_slack')
  await expect(connectDialog.getByLabel(/^Connection kind/)).toHaveValue('slack_webhook')
  await connectDialog.getByLabel(/^Secret value/).fill('e2e-solution-pack-secret')
  await connectDialog.getByRole('button', { name: 'Add connection', exact: true }).click()
  await expect(incidentPack.getByLabel('ops_slack (slack_webhook): Connected')).toBeVisible()
  await expect(checklist).toContainText('1 of 2 ready')
  await expect(incidentPack.getByTestId('pack-connect-incident-triage-ops_github')).toBeFocused()
  await dismissToasts(page)

  const drillSelect = incidentPack.getByLabel('Failure scenario')
  await drillSelect.selectOption('github_secret_unbound')
  await expect(incidentPack.getByText('Credential unavailable', { exact: true })).toBeVisible()
  await expect(incidentPack.getByText('Real runtime path')).toBeVisible()
  await expect(incidentPack.getByText(/classifies a controlled missing GitHub secret/)).toBeVisible()
  await captureEvidence(incidentPack, 'solution-packs-en-runtime-failure-drill')

  await drillSelect.selectOption('worker_interrupted_during_page')
  await expect(incidentPack.getByText('Worker interrupted', { exact: true })).toBeVisible()
  await expect(incidentPack.getByText('Real reaper path')).toBeVisible()
  await expect(incidentPack.getByText(/real stalled-node reaper/)).toBeVisible()
  await captureEvidence(incidentPack, 'solution-packs-en-worker-interruption-drill')

  await incidentPack.getByRole('button', { name: 'Install', exact: true }).click()
  await expect(page.getByText(/Pack installed/)).toBeVisible()
  await expect(page.getByRole('heading', { name: 'Build', exact: true })).toBeVisible()
  await expect(page.getByRole('textbox', { name: 'Name', exact: true })).toHaveValue('Incident triage')
  await expect(page.locator('.workflow-node').filter({ hasText: 'Run a tool' })).toHaveCount(2)

  await openTemplatePacks(page)
  const sampleResponsePromise = page.waitForResponse(response => response.url().endsWith('/solution-packs/incident-triage/sample-run'))
  await incidentPack.getByRole('button', { name: 'Preview sample run', exact: true }).click()
  const sampleResponse = await sampleResponsePromise
  expect(sampleResponse.status()).toBe(200)
  const sampleBody = await sampleResponse.json() as { runId: string }
  await expect(page.getByText('Sample run started in the sandbox.')).toBeVisible()
  // The sample run opens as its own page on Activity.
  await openWorkspaceDestination(page, 'Activity')
  await expect(page.getByTestId('run-page')).toBeVisible()
  await expect(page.getByTestId('run-sheet-id')).toHaveAttribute('title', sampleBody.runId)
  await expect(page.getByTestId('run-overview').locator('.status-pill[data-status]')).toBeVisible({ timeout: 30_000 })
  const sampleRun = await pollRun(request, orgId, sampleBody.runId)
  expect(sampleRun.run.status).toBe('succeeded')
  expect(sampleRun.nodes).toEqual(expect.arrayContaining([
    expect.objectContaining({ nodeId: 'open_issue', status: 'skipped' }),
    expect.objectContaining({ nodeId: 'page_oncall', status: 'skipped' }),
  ]))

  await openTemplatePacks(page)
  await incidentPack.getByLabel('Failure scenario').selectOption('worker_interrupted_during_page')
  const requestPromise = page.waitForRequest((request) => request.url().endsWith('/solution-packs/incident-triage/inject-failure'))
  const responsePromise = page.waitForResponse((response) => response.url().endsWith('/solution-packs/incident-triage/inject-failure'))
  await incidentPack.getByRole('button', { name: 'Start recovery drill', exact: true }).click()
  expect((await requestPromise).postDataJSON()).toEqual({ fixtureId: 'worker_interrupted_during_page' })
  const drillResponse = await responsePromise
  expect(drillResponse.status()).toBe(200)
  const drillBody = await drillResponse.json()
  expect(drillBody).toMatchObject({
    failureMode: 'worker_stalled',
    recoveryPath: 'stalled_node_reaper',
    evidence: { recoveryPath: 'stalled_node_reaper', scanned: 1, reaped: 1, deadLettered: 1 },
  })
  expect(drillBody.evidence.thresholdMinutes).toBeGreaterThanOrEqual(15)
  expect(drillBody.evidence.thresholdMinutes).toBeLessThanOrEqual(1440)
  expect(drillBody.evidence.simulatedStallMs).toBe(drillBody.evidence.thresholdMinutes * 60_000 + 1_000)
  await expect(page.getByText('Recovery drill created')).toBeVisible()
  const activityRecovery = page.getByTestId('activity-recovery-detail')
  await expect(activityRecovery).toBeVisible()
  await expect(activityRecovery).toHaveAttribute('data-dead-letter-id', drillBody.deadLetterId)
  await expect(activityRecovery).toContainText('Incident triage')
  await expect(activityRecovery).toContainText('Run a tool')
  await expect(activityRecovery).toContainText('Failed by the stalled-node reaper')
  const drillContext = activityRecovery.getByTestId('dlq-recovery-drill-context')
  await expect(drillContext).toContainText('Recovery drill')
  await expect(drillContext).toContainText('Real reaper path')
  await dismissToasts(page)
  await captureEvidence(activityRecovery, 'solution-packs-en-worker-interruption-recovery-detail')

  expect(browserErrors).toEqual([])
})

test('Spanish recovery drills remain usable on mobile without horizontal overflow', async ({ page }) => {
  const browserErrors = installConsoleErrorGuards(page)
  await page.setViewportSize({ width: 390, height: 844 })
  await prepareSession(page, 'es')
  await page.goto('/')
  await page.getByRole('button', { name: 'Navegación' }).click()
  await openTemplatePacks(page, true)

  await expect(page.getByRole('heading', { name: 'Plantillas', exact: true })).toBeVisible()
  const incidentPack = page.getByTestId('solution-pack-incident-triage')
  await expect(incidentPack).toBeVisible()
  await incidentPack.getByLabel('Escenario de fallo').selectOption('github_secret_unbound')
  await expect(incidentPack.getByText('Credencial no disponible')).toBeVisible()
  await expect(incidentPack.getByText('Ruta real del runtime')).toBeVisible()
  await expect(incidentPack.getByText(/worker real clasifica un secreto GitHub/)).toBeVisible()
  await captureEvidence(incidentPack, 'solution-packs-es-runtime-failure-mobile')

  const overflow = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth)
  expect(overflow).toBeLessThanOrEqual(2)

  const drillResponsePromise = page.waitForResponse((response) => (
    response.url().endsWith('/solution-packs/incident-triage/inject-failure')
    && response.request().method() === 'POST'
  ))
  await incidentPack.getByRole('button', { name: 'Iniciar ejercicio de recuperación', exact: true }).click()
  const drillResponse = await drillResponsePromise
  const drillBody = await drillResponse.json() as { deadLetterId: string }
  await expect(page.getByText('Ejercicio de recuperación creado')).toBeVisible()
  const activityRecovery = page.getByTestId('activity-recovery-detail')
  await expect(activityRecovery).toBeVisible({ timeout: 30_000 })
  await expect(activityRecovery).toHaveAttribute('data-dead-letter-id', drillBody.deadLetterId)
  await expect(activityRecovery).toContainText('Ejecutar herramienta')
  await expect(activityRecovery).toContainText('JANUSLY_RUNTIME_DRILL_MISSING_SECRET')
  const drillContext = activityRecovery.getByTestId('dlq-recovery-drill-context')
  await expect(drillContext).toContainText('Ejercicio de recuperación')
  await dismissToasts(page)
  await expect(drillContext).toContainText('Ruta real del runtime')
  const recoveryOverflow = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth)
  expect(recoveryOverflow).toBeLessThanOrEqual(2)
  await captureEvidence(activityRecovery, 'solution-packs-es-runtime-failure-detail')
  await captureEvidence(drillContext, 'solution-packs-es-runtime-failure-context')

  expect(browserErrors).toEqual([])
})
