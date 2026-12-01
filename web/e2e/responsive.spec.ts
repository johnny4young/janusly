import { addCanvasStep, openWorkspaceSection } from './_helpers/workspace-navigation'
import { expect, test } from '@playwright/test'

test.use({ viewport: { width: 390, height: 844 } })

async function openMobileNavigation(page: import('@playwright/test').Page) {
  await page.getByRole('button', { name: 'Navigation' }).click()
  await expect(page.locator('#workspace-sidebar')).toBeVisible()
}

test('mobile workspace remains usable without horizontal overflow', async ({ page }) => {
  await page.goto('/')

  await expect(page.locator('.we-recovery-center-hero')).toBeVisible()
  await openMobileNavigation(page)
  await expect(page.getByRole('button', { name: 'Home', exact: true })).toBeVisible()
  await expect(page.getByRole('button', { name: 'Workflows', exact: true })).toBeVisible()
  await expect(
    page.locator('#workspace-sidebar').getByRole('button', { name: 'Activity', exact: true }),
  ).toBeVisible()
  await expect(page.getByRole('button', { name: 'Settings', exact: true })).toBeVisible()

  await openWorkspaceSection(page, 'Activity', 'Runs')
  await expect(page.getByRole('heading', { name: 'Runs', exact: true })).toBeVisible()
  await expect(page.getByTestId('activity-run-history')).toBeVisible()

  const overflow = await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth)
  expect(overflow).toBeLessThanOrEqual(2)
})

test('mobile node setup can be reached from the canvas', async ({ page }) => {
  await page.goto('/')

  await openMobileNavigation(page)
  await openWorkspaceSection(page, 'Workflows', 'Build')
  // Onboarding is contextual to Recovery Center, so it cannot obscure this
  // canvas or its setup panel after navigation.
  await expect(page.getByTestId('onboarding-banner')).toHaveCount(0)
  await addCanvasStep(page, 'Call an API')

  await expect(page.getByRole('heading', { name: 'Build', exact: true })).toBeVisible()
  await expect(page.getByLabel('Request URL')).toBeVisible()
})

test('narrow desktop keeps contextual navigation readable without overflow', async ({ page }) => {
  await page.setViewportSize({ width: 1024, height: 768 })
  await page.goto('/')

  await openWorkspaceSection(page, 'Settings', 'Connections')
  const sectionBar = page.getByTestId('settings-section-bar')
  await expect(sectionBar.getByRole('button', {
    name: 'Connections',
    exact: true,
  })).toHaveAttribute('aria-current', 'page')

  const overflow = await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth)
  expect(overflow).toBeLessThanOrEqual(2)
})

for (const locale of ['en', 'es'] as const) {
  test(`Build opens its panel on the inspector at full width under the Builder bar (${locale})`, async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 })
    await page.addInitScript((selectedLocale) => {
      window.localStorage.setItem('janusly:locale', selectedLocale)
    }, locale)
    await page.goto('/')

    const copy = locale === 'en'
      ? { workflows: 'Workflows', build: 'Build', all: 'All workflows', validate: 'Validate' }
      : { workflows: 'Flujos', build: 'Crear', all: 'Todos los flujos', validate: 'Validar' }
    await openWorkspaceSection(page, copy.workflows, copy.build)

    const topBar = page.locator('.top-bar')
    await expect(page.locator('#workspace-sidebar')).toHaveCount(0)
    await expect(page.getByTestId('workspace-section-nav')).toHaveCount(0)
    for (const id of ['builder-validate', 'builder-test-draft', 'builder-save', 'builder-run']) {
      await expect(topBar.getByTestId(id)).toBeVisible()
    }
    const canvas = await page.locator('.workspace-main').boundingBox()
    expect(canvas!.x).toBeLessThanOrEqual(1)

    await page.getByTestId('top-bar-workflow-name').focus()
    await page.keyboard.press('Tab')
    await expect(page.getByTestId('builder-validate')).toBeFocused()

    const panel = await page.locator('.workspace-panel').boundingBox()
    const scope = await page.locator('.authoring-scope-nav').boundingBox()
    const toolbar = page.getByTestId('authoring-ai-toolbar')
    const toolbarBox = await toolbar.boundingBox()
    // The rail's 22 px padding, then the scope tabs and the AI toolbar.
    expect(scope!.y - panel!.y).toBeLessThanOrEqual(24)
    expect(toolbarBox!.y + toolbarBox!.height - panel!.y).toBeLessThanOrEqual(120)
    for (const button of await toolbar.getByRole('button').all()) {
      expect(await button.evaluate((element) => element.scrollWidth <= element.clientWidth)).toBe(true)
    }

    await page.setViewportSize({ width: 1280, height: 800 })
    expect(await topBar.evaluate((element) => element.scrollWidth - element.clientWidth)).toBeLessThanOrEqual(2)

    await page.getByTestId('builder-breadcrumb-workflows').click()
    const sectionNav = page.getByTestId('workspace-section-nav')
    await expect(sectionNav.getByRole('button', { name: copy.all, exact: true })).toHaveAttribute('aria-current', 'page')
    await expect(topBar.getByTestId('workspace-section-nav')).toHaveCount(0)
    await expect(page.locator('#workspace-sidebar')).toBeVisible()
  })
}

test('200% logical zoom keeps the recovery workspace navigable in both locales', async ({ browser }) => {
  // A 1280x720 desktop at 200% browser zoom exposes approximately 640x360
  // CSS pixels. Chromium's 2x device scale exercises the corresponding
  // rasterization, but this automated check is not a physical zoom pass.
  for (const locale of ['en', 'es'] as const) {
    const context = await browser.newContext({
      baseURL: test.info().project.use.baseURL,
      viewport: { width: 640, height: 360 },
      deviceScaleFactor: 2,
      reducedMotion: 'reduce',
    })
    try {
      const page = await context.newPage()
      await page.addInitScript(selectedLocale => {
        window.localStorage.setItem('janusly:locale', selectedLocale)
      }, locale)
      await page.goto('/')
      await expect(page.locator('.we-recovery-center-hero')).toBeVisible()

      const activity = locale === 'en' ? 'Activity' : 'Actividad'
      const runs = locale === 'en' ? 'Runs' : 'Ejecuciones'
      await openWorkspaceSection(page, activity, runs)
      await expect(page.getByTestId('activity-run-history')).toBeVisible()
      const overflow = await page.evaluate(
        () => document.documentElement.scrollWidth - window.innerWidth,
      )
      expect(overflow, `${locale} page overflow at 200% logical zoom`).toBeLessThanOrEqual(2)
    } finally {
      await context.close()
    }
  }
})

test('tablet folds the sidebar to a rail and a phone opens it from the one-row top bar', async ({ page }) => {
  await page.setViewportSize({ width: 768, height: 1024 })
  await page.goto('/')
  const sidebar = page.locator('#workspace-sidebar')
  const rail = await sidebar.boundingBox()
  expect(rail!.width).toBeLessThanOrEqual(72)
  await expect(sidebar.getByTestId('shell-nav-activity').locator('kbd')).toBeVisible()
  await expect(page.getByRole('button', { name: 'Navigation' })).toBeHidden()

  // Shortcuts, Quick jump and the account menu keep working at every width.
  await page.keyboard.press('Meta+3')
  await expect(sidebar.getByTestId('shell-nav-activity')).toHaveAttribute('aria-current', 'page')
  await page.keyboard.press('/')
  await expect(page.getByRole('dialog').getByRole('combobox')).toBeFocused()
  await page.keyboard.press('Escape')

  await page.setViewportSize({ width: 375, height: 812 })
  const bar = page.locator('.top-bar')
  const trigger = bar.getByRole('button', { name: 'Navigation' })
  await expect(trigger).toBeVisible()
  expect((await bar.boundingBox())!.height).toBe(54)
  expect(await bar.evaluate((element) => element.scrollWidth - element.clientWidth)).toBeLessThanOrEqual(0)
  await bar.getByTestId('user-menu-trigger').click()
  await expect(page.getByRole('dialog', { name: /account/i })).toBeVisible()
  await page.keyboard.press('Escape')

  await trigger.click()
  await sidebar.getByTestId('shell-nav-settings').click()
  await expect(sidebar).toBeHidden()
  await expect(page.getByTestId('settings-section-bar')).toBeVisible()
  const overflow = await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth)
  expect(overflow).toBeLessThanOrEqual(2)
})
