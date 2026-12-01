import { expect, type Locator, type Page } from '@playwright/test'

/**
 * Open one recovery artifact through the same bounded external deep link used
 * by alerts. Validation drills are intentionally absent from the operator
 * queue, so exact-id Activity detail is their truthful inspection surface.
 */
export async function openActivityRecoveryDetail(
  page: Page,
  deadLetterId: string,
): Promise<Locator> {
  await page.goto(`/?deadLetterId=${encodeURIComponent(deadLetterId)}`)
  const detail = page.getByTestId('activity-recovery-detail')
  await expect(detail).toBeVisible({ timeout: 30_000 })
  await expect(detail).toHaveAttribute('data-dead-letter-id', deadLetterId)
  return detail
}

export async function openReports(page: Page): Promise<void> {
  await page.goto('/#/reports')
  await expect(page.getByTestId('reports-panel')).toBeVisible()
}

/** The workspace the session is in, named by the account menu's trigger. */
export async function expectWorkspaceName(page: Page, name: string): Promise<void> {
  const escaped = name.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
  await expect(page.getByTestId('user-menu-trigger')).toHaveAttribute('title', new RegExp(`· ${escaped}$`))
}

/** The Builder has no sidebar; its Workflows crumb leads back to the list, where the sidebar shows. */
async function leaveBuilder(page: Page): Promise<void> {
  const crumb = page.getByTestId('builder-breadcrumb-workflows')
  if (!await crumb.isVisible().catch(() => false)) return
  await crumb.click()
  await page.locator('#workspace-sidebar:visible, .mobile-nav-trigger:visible').first().waitFor()
}

export async function openWorkspaceDestination(
  page: Page,
  destination: string,
  force = false,
): Promise<void> {
  await page.locator('.app-shell').waitFor({ state: 'visible' })
  await leaveBuilder(page)

  const sidebar = page.locator('#workspace-sidebar')
  let destinationButton = sidebar.getByRole('button', {
    name: destination,
    exact: true,
  })
  if (
    !force &&
    await destinationButton.isVisible().catch(() => false)
    && await destinationButton.getAttribute('aria-current') === 'page'
  ) return

  const mobileTrigger = page.locator('.mobile-nav-trigger')
  if (!await destinationButton.isVisible().catch(() => false)) {
    await mobileTrigger.waitFor({ state: 'visible' })
    await mobileTrigger.click()
    await sidebar.locator('.shell-sidebar').waitFor({ state: 'visible' })
    destinationButton = sidebar.getByRole('button', {
      name: destination,
      exact: true,
    })
  }
  await destinationButton.waitFor({ state: 'visible' })
  await destinationButton.click()
}

/** Settings pages with their own route, by label, and the bar section that opens them. */
const SETTINGS_PAGES: Record<string, { section: string; entry: string }> = {
  Connections: { section: 'integrations', entry: 'credentials' },
  Conexiones: { section: 'integrations', entry: 'credentials' },
  Tools: { section: 'integrations', entry: 'marketplace' },
  Herramientas: { section: 'integrations', entry: 'marketplace' },
  Team: { section: 'access', entry: 'members' },
  Equipo: { section: 'access', entry: 'members' },
}

/** Settings has one section bar: "Workspace" lands on it, a page with its own route opens from its section's entry. */
async function openSettingsSection(page: Page, destination: string, section: string): Promise<void> {
  const bar = page.getByTestId('settings-section-bar')
  if (!await bar.isVisible().catch(() => false)) await openWorkspaceDestination(page, destination)
  await bar.waitFor({ state: 'visible' })
  if (section === 'Workspace' || section === 'Espacio de trabajo') return
  const target = SETTINGS_PAGES[section]
  if (!target) {
    await bar.getByRole('button', { name: section, exact: true }).click()
    return
  }
  await bar.getByTestId(`settings-section-${target.section}`).click()
  await page.getByTestId(`settings-entry-${target.entry}`).getByRole('button').click()
}

export async function openWorkspaceSection(
  page: Page,
  destination: string,
  section: string,
): Promise<void> {
  if (destination === 'Settings' || destination === 'Configuración') {
    await openSettingsSection(page, destination, section)
    return
  }
  const activity = destination === 'Activity' || destination === 'Actividad'
  const recover = section === 'Recover' || section === 'Recuperar'

  const runPage = page.getByTestId('run-page')
  const sectionNav = page.getByTestId('workspace-section-nav')
  const sectionButton = sectionNav.getByRole('button', {
    name: section,
    exact: true,
  })
  if (section === 'Build' || section === 'Crear') {
    await openBuilder(page, destination, sectionButton)
    return
  }
  if (await sectionButton.count() === 0) await openWorkspaceDestination(page, destination)
  if (activity) {
    // A run's page hides the section tabs. Recover lists the open run's waits, so it is
    // reached by its route without closing the run; other sections start from the list.
    await page.locator('[data-testid="run-page"]:visible, [data-testid="workspace-section-nav"]:visible').first().waitFor()
    if (await runPage.isVisible()) {
      if (recover) {
        await page.evaluate(() => { window.location.hash = '#/recover' })
        await page.getByTestId('recovery-queue').waitFor({ state: 'visible' })
        return
      }
      await leaveRunPage(page)
    }
  }
  await sectionNav.waitFor({ state: 'visible' })
  // Permissions can leave Activity with a single section and no tabs to click.
  if (
    (!activity || await sectionButton.count() > 0)
    && await sectionButton.getAttribute('aria-current') !== 'page'
  ) {
    await sectionButton.click()
  }
  if (!activity) return
  if (recover) {
    await page.getByTestId('recovery-queue').waitFor({ state: 'visible' })
  } else if (section === 'Runs' || section === 'Ejecuciones') {
    // Detailed run history is a disclosure inside the Runs tab, not its own tab.
    const runHistory = page.getByTestId('activity-run-history')
    if (await runHistory.isVisible().catch(() => false)) return
    // Reasoning also highlights Runs, so the click above may not have left it.
    if (await sectionButton.isVisible().catch(() => false)) await sectionButton.click()
    // Runs with a run open shows that run's page.
    await page.getByTestId('run-page').or(page.getByTestId('activity-workspace')).first().waitFor({ state: 'visible' })
    await leaveRunPage(page)
    await page.getByTestId('activity-open-run-history').click()
    await runHistory.waitFor({ state: 'visible' })
  }
}

/** The Builder shows no sections (AI Studio is Build too); a workflow being opened lands there on its own. */
async function openBuilder(page: Page, destination: string, buildButton: Locator): Promise<void> {
  const crumb = page.getByTestId('builder-breadcrumb-workflows')
  if (await crumb.isVisible().catch(() => false)) return
  if (await buildButton.count() === 0) await openWorkspaceDestination(page, destination)
  await crumb.or(buildButton).first().waitFor()
  if (!await crumb.isVisible()) await buildButton.click({ timeout: 5_000 }).catch(() => undefined)
  await crumb.waitFor()
}

/** A run's page hides the section tabs; its breadcrumb leads back to the Activity list. */
async function leaveRunPage(page: Page): Promise<void> {
  if (!await page.getByTestId('run-page').isVisible().catch(() => false)) return
  await page.getByTestId('workspace-breadcrumb-section').click()
  await page.getByTestId('activity-workspace').waitFor({ state: 'visible' })
}

/** Solution packs live in the Packs view of the Templates section. */
export async function openTemplatePacks(page: Page, spanish = false): Promise<void> {
  await openWorkspaceSection(page, spanish ? 'Flujos' : 'Workflows', spanish ? 'Plantillas' : 'Templates')
  await page.getByTestId('template-view-packs').click()
}

export async function openWorkflowAiAction(
  page: Page,
  destination: 'Workflows' | 'Flujos',
  action: 'generate' | 'explain' | 'review' | 'fix' = 'generate',
): Promise<void> {
  const spanish = destination === 'Flujos'
  await page.locator('.app-shell').waitFor({ state: 'visible' })
  const aiStudio = page.locator('.ai-studio-hero')
  const directLabels = spanish
    ? {
        generate: 'Crear borrador',
        explain: 'Explicar este flujo',
        review: 'Revisar este flujo',
        fix: 'Sugerir una corrección',
      }
    : {
        generate: 'Draft flow',
        explain: 'Explain this flow',
        review: 'Review this flow',
        fix: 'Suggest a fix',
      }
  if (await aiStudio.isVisible().catch(() => false)) {
    if (action !== 'generate') {
      await page.getByRole('button', { name: directLabels[action], exact: true }).click()
    }
    return
  }

  await openWorkspaceSection(page, destination, spanish ? 'Crear' : 'Build')
  const labels = spanish
    ? { generate: 'Generar', explain: 'Explicar', review: 'Revisar', fix: 'Corregir' }
    : { generate: 'Generate', explain: 'Explain', review: 'Review', fix: 'Fix' }
  const panelAction = page
    .locator('.workspace-panel')
    .getByRole('button', { name: labels[action], exact: true })
  // The AI panel renders lazily; decide only once one of the two layouts is on screen.
  await aiStudio.or(panelAction).first().waitFor({ state: 'visible' })
  if (await aiStudio.isVisible()) {
    if (action !== 'generate') {
      await page.getByRole('button', { name: directLabels[action], exact: true }).click()
    }
    return
  }
  await panelAction.click()
}

export async function openWorkflowOperation(page: Page, label: string): Promise<void> {
  const operation = page
    .locator('.authoring-workflow-tools')
    .getByRole('button', { name: label, exact: true })
  await operation.waitFor({ state: 'visible' })
  if (await operation.getAttribute('aria-pressed') !== 'true') {
    await operation.click()
  }
}

export async function openWorkflowCreation(page: Page): Promise<void> {
  const trigger = page.locator('button[aria-controls="workflow-creation-choices"]')
  await trigger.waitFor({ state: 'visible' })
  if (await trigger.getAttribute('aria-expanded') !== 'true') {
    await trigger.click()
  }
  await page.getByTestId('workflow-creation-choices').waitFor({ state: 'visible' })
}

export async function openRecoveryAutomation(page: Page): Promise<void> {
  const automation = page.getByTestId('recovery-automation')
  const toggle = page.getByTestId('recovery-automation-toggle')
  await toggle.waitFor({ state: 'visible' })
  if (await toggle.getAttribute('aria-expanded') !== 'true') {
    await toggle.click()
  }
  await automation.locator('.we-recovery-automation__content').waitFor({ state: 'visible' })
}

export async function openCanvasStepPicker(page: Page): Promise<void> {
  const picker = page.locator('.canvas-step-picker')
  const menu = picker.locator('.canvas-step-picker__menu')
  if (!await menu.isVisible().catch(() => false)) {
    await picker.locator('.canvas-step-picker__trigger').click()
  }
  await menu.waitFor({ state: 'visible' })
}

export async function addCanvasStep(page: Page, label: string): Promise<void> {
  await openCanvasStepPicker(page)
  await page
    .locator('.canvas-step-picker__menu')
    .getByRole('button', { name: new RegExp(`^${escapeRegex(label)}(?:\\s|$)`) })
    .click()
}

function escapeRegex(value: string): string {
  return value.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
}
