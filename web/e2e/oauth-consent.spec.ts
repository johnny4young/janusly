import { randomUUID } from 'node:crypto'
import { expect, test } from '@playwright/test'
import { expectNoBlockingAccessibilityViolations } from './_helpers/accessibility'
import { execPostgresSql } from './_helpers/postgres'

test.describe('oauth consent flow', () => {
  test('renders organization name and localized capabilities, passes axe, and approves with code redirect', async ({ page }) => {
    const stamp = `${Date.now()}-${Math.random().toString(36).slice(2, 8)}`
    const orgId = `oauth-consent-${stamp}`
    const userId = `oauth-admin-${stamp}`
    const clientId = `oauth-client-${stamp}`
    const requestId = randomUUID()
    const callbackUrl = 'http://127.0.0.1:49876/callback'

    await execPostgresSql(`
      INSERT INTO organizations (id, owner_user_id, name, plan)
      VALUES ('${orgId}', '${userId}', 'Northwind Ops', 'pro');
      INSERT INTO org_members (id, org_id, user_id, email, role)
      VALUES ('m-${userId}', '${orgId}', '${userId}', '${userId}@example.com', 'admin');
      INSERT INTO oauth_clients (id, client_name, redirect_uris, registered_from)
      VALUES ('${clientId}', 'Cursor IDE', ARRAY['${callbackUrl}'], '127.0.0.1');
      INSERT INTO oauth_authorization_requests (id, oauth_client_id, redirect_uri, code_challenge, scopes, state, resource, expires_at)
      VALUES ('${requestId}', '${clientId}', '${callbackUrl}',
        '1234567890123456789012345678901234567890123', ARRAY['read','propose','report'], 'st-${stamp}',
        'http://127.0.0.1:3001/mcp', now() + interval '15 minutes');
    `)

    await page.addInitScript((activeOrg) => {
      window.localStorage.setItem('janusly:activeOrg', activeOrg)
    }, orgId)
    await page.route('**/*', async (route) => {
      const url = route.request().url()
      if (url.startsWith(callbackUrl)) {
        return route.fulfill({ status: 200, contentType: 'text/html', body: '<html><body><p id="oauth-done">Connected</p></body></html>' })
      }
      const headers = route.request().headers()
      if (!headers['x-user-id'] && !headers['x-org-id']) return route.continue()
      return route.continue({ headers: { ...headers, 'x-org-id': orgId, 'x-user-id': userId } })
    })

    await page.goto(`/?oauth_request=${requestId}#/operations/agents`)
    const consent = page.getByTestId('oauth-consent')
    await expect(consent).toBeVisible({ timeout: 30_000 })
    await expect(consent).toContainText('Cursor IDE')
    await expect(consent.getByTestId('oauth-consent-org')).toHaveText('Northwind Ops')
    await expect(consent).toContainText('Report coding sessions and hold gated tool calls')
    await expect(consent).not.toContainText('oauthConsent.capability.')

    await expectNoBlockingAccessibilityViolations(page, 'OAuth consent screen')

    await consent.getByRole('checkbox', { name: 'Report coding sessions and hold gated tool calls' }).check()
    await consent.getByRole('button', { name: 'Connect' }).click()

    await expect(page.locator('#oauth-done')).toHaveText('Connected', { timeout: 15_000 })
    const landed = new URL(page.url())
    expect(landed.searchParams.get('code')).toBeTruthy()
    expect(landed.searchParams.get('state')).toBe(`st-${stamp}`)
  })
})
