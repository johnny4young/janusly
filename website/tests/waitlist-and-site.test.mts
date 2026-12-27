import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import { test } from 'node:test';
import { en } from '../src/i18n/en.ts';
import { es } from '../src/i18n/es.ts';
import { SITE } from '../src/lib/site.ts';

const WEBSITE_DIR = resolve(import.meta.dirname, '..');
const REPO_DIR = resolve(WEBSITE_DIR, '..');

test('WaitlistForm wires the subscribe API, accessibility attributes, lazy Turnstile, and zero left accent bars', async () => {
  const component = await readFile(resolve(WEBSITE_DIR, 'src/components/WaitlistForm.astro'), 'utf8');

  assert.equal(SITE.subscribeUrl, 'https://updates.johnny4young.dev/api/subscribe');
  assert.equal(SITE.productSlug, 'janusly');
  assert.equal(SITE.rssPath, '/rss.xml');

  assert.match(component, /PUBLIC_TURNSTILE_SITE_KEY/);
  assert.match(component, /data-product=\{SITE\.productSlug\}/);
  assert.match(component, /data-source="waitlist"/);
  assert.match(component, /name="crossPromo"/);
  assert.match(component, /aria-live="polite"/);
  assert.match(component, /src="\/scripts\/waitlist\.js"/);

  // Without the script the form must not post natively to the API.
  assert.doesNotMatch(component, /\baction=/);
  assert.match(component, /data-waitlist-submit disabled>/);

  // Privacy-first: Turnstile must never be embedded statically in HTML.
  assert.doesNotMatch(component, /challenges\.cloudflare\.com/);

  // Strict CSP: WaitlistForm must not contain executable inline <script> blocks.
  const scriptTags = [...component.matchAll(/<script\b([^>]*)>([\s\S]*?)<\/script>/gi)];
  for (const [, attrs, body] of scriptTags) {
    assert.match(attrs, /\bsrc=/, 'WaitlistForm scripts must be external with src=');
    assert.equal(body.trim(), '', 'WaitlistForm external script tag must have an empty body');
  }

  // UI rule: zero left accent bars.
  assert.doesNotMatch(
    component,
    /\bborder-left\b|\bborder-inline-start\b|\bborder-l-\d|\bborder-s-\d/,
    'WaitlistForm must not use left accent bars',
  );
});

test('waitlist.js loads Turnstile lazily only on interaction and falls back cleanly to /rss.xml', async () => {
  const script = await readFile(resolve(WEBSITE_DIR, 'public/scripts/waitlist.js'), 'utf8');

  // Verify valid JS syntax without executing browser globals.
  assert.doesNotThrow(() => new Function(script));

  assert.match(script, /https:\/\/challenges\.cloudflare\.com\/turnstile\/v0\/api\.js\?render=explicit/);
  assert.match(script, /addEventListener\('focusin',\s*ensureTurnstile/);
  assert.match(script, /addEventListener\('pointerdown',\s*ensureTurnstile/);
  assert.match(script, /turnstileToken:\s*turnstileToken/);
  assert.match(script, /crossPromo:\s*Boolean/);
  assert.match(script, /showUnavailableStatus/);
  assert.doesNotMatch(script, /innerHTML/);
  // The subscribe API never reveals whether an address is already on the list.
  assert.doesNotMatch(script, /already/i);
});

test('Base layout, Footer, CSP headers, and deploy workflow expose RSS and Turnstile cleanly', async () => {
  const [baseLayout, footer, headers, deployWorkflow] = await Promise.all([
    readFile(resolve(WEBSITE_DIR, 'src/layouts/Base.astro'), 'utf8'),
    readFile(resolve(WEBSITE_DIR, 'src/components/Footer.astro'), 'utf8'),
    readFile(resolve(WEBSITE_DIR, 'public/_headers'), 'utf8'),
    readFile(resolve(REPO_DIR, '.github/workflows/deploy-website.yml'), 'utf8'),
  ]);

  assert.match(baseLayout, /rel="alternate"\s+type="application\/rss\+xml"\s+title="Janusly Releases"/);
  assert.match(baseLayout, /new URL\('\/og-default\.png', SITE\.url\)/);
  assert.match(baseLayout, /property="og:image:width"\s+content="1200"/);
  assert.match(baseLayout, /property="og:image:height"\s+content="630"/);
  assert.doesNotMatch(baseLayout, /og-default\.svg/);
  assert.match(footer, /href=\{SITE\.rssPath\}/);

  assert.match(headers, /script-src[^;]*https:\/\/challenges\.cloudflare\.com/);
  assert.match(headers, /frame-src[^;]*https:\/\/challenges\.cloudflare\.com/);
  assert.match(headers, /connect-src[^;]*https:\/\/challenges\.cloudflare\.com/);
  assert.match(headers, /connect-src[^;]*https:\/\/updates\.johnny4young\.dev/);

  assert.match(deployWorkflow, /PUBLIC_TURNSTILE_SITE_KEY:\s*\$\{\{\s*vars\.PUBLIC_TURNSTILE_SITE_KEY\s*\}\}/);
});

test('the waitlist form states how the email is used in both locales', async () => {
  const component = await readFile(resolve(WEBSITE_DIR, 'src/components/WaitlistForm.astro'), 'utf8');

  assert.match(component, /<p class="waitlist-privacy">\{w\.privacy\}<\/p>/);
  assert.equal(
    en.waitlist.privacy,
    'We use your email only for Janusly updates, and new-app news if you tick the box. Every email has an unsubscribe link.',
  );
  assert.equal(
    es.waitlist.privacy,
    'Solo usamos tu correo para novedades de Janusly y, si marcas la casilla, avisos de nuevas apps. Cada correo incluye un enlace para darte de baja.',
  );
});
