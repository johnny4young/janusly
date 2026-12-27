#!/usr/bin/env node

import assert from 'node:assert/strict';
import { readFile, stat } from 'node:fs/promises';
import { join, resolve } from 'node:path';

const DIST_DIR = resolve(process.cwd(), 'dist');
const NAV_HASHES = ['#why', '#product', '#agents', '#access', '#faq'];

// build.format 'file' emits /es as es.html, so Cloudflare serves the
// trailingSlash 'never' canonicals without a redirect.
function readPage(route) {
  return readFile(join(DIST_DIR, route === '/' ? 'index.html' : `${route.slice(1)}.html`), 'utf8');
}

function assertHeaderHrefs(html, route, prefix) {
  const headerMatch = html.match(/<header\b[\s\S]*?<\/header>/i);
  assert.ok(headerMatch, `${route}: <header> not found`);
  const header = headerMatch[0];

  for (const hash of NAV_HASHES) {
    const expected = `${prefix}${hash}`;
    const expectedCount = hash === '#access' ? 4 : 2;
    const matches = header.match(new RegExp(`href="${expected.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}"`, 'g')) ?? [];
    assert.equal(
      matches.length,
      expectedCount,
      `${route}: expected ${expectedCount} header links to "${expected}", got ${matches.length}`,
    );
  }
}

async function main() {
  const [enHome, esHome, enN8n, esN8n, sitemap] = await Promise.all([
    readPage('/'),
    readPage('/es'),
    readPage('/moving-off-n8n'),
    readPage('/es/moving-off-n8n'),
    readFile(join(DIST_DIR, 'sitemap-0.xml'), 'utf8'),
  ]);

  assertHeaderHrefs(enHome, '/', '');
  assertHeaderHrefs(esHome, '/es', '');
  assertHeaderHrefs(enN8n, '/moving-off-n8n', '/');
  assertHeaderHrefs(esN8n, '/es/moving-off-n8n', '/es');

  for (const [route, html, wantCanonical] of [
    ['/', enHome, 'https://janusly.app/'],
    ['/es', esHome, 'https://janusly.app/es'],
    ['/moving-off-n8n', enN8n, 'https://janusly.app/moving-off-n8n'],
    ['/es/moving-off-n8n', esN8n, 'https://janusly.app/es/moving-off-n8n'],
  ]) {
    assert.ok(
      html.includes(`<link rel="canonical" href="${wantCanonical}">`),
      `${route}: missing clean canonical "${wantCanonical}"`,
    );
    assert.doesNotMatch(html, /href="https:\/\/janusly\.app\/[^"]*\.html"/, `${route}: leaked .html URL in head`);
  }

  for (const url of ['https://janusly.app/moving-off-n8n', 'https://janusly.app/es/moving-off-n8n']) {
    assert.ok(sitemap.includes(`<loc>${url}</loc>`), `sitemap-0.xml is missing ${url}`);
  }

  const ogPng = await stat(join(DIST_DIR, 'og-default.png'));
  assert.ok(ogPng.size > 1000, `dist/og-default.png is unexpectedly small (${ogPng.size} bytes)`);
  for (const [route, html] of [
    ['/', enHome],
    ['/es', esHome],
    ['/moving-off-n8n', enN8n],
    ['/es/moving-off-n8n', esN8n],
  ]) {
    assert.ok(
      html.includes('content="https://janusly.app/og-default.png"'),
      `${route}: missing raster og-default.png meta tag`,
    );
  }

  console.log('[verify-dist] Verified header routing, canonicals, sitemap routes, and OG PNG for EN/ES pages.');
}

await main();
