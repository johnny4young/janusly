#!/usr/bin/env node

import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { readFile } from 'node:fs/promises';
import { join, resolve } from 'node:path';

const DIST_DIR = resolve(process.cwd(), 'dist');
const NAV_HASHES = ['#why', '#product', '#agents', '#access', '#faq'];

async function readPage(route) {
  const candidates = route === '/'
    ? [join(DIST_DIR, 'index.html')]
    : [join(DIST_DIR, route.slice(1), 'index.html'), join(DIST_DIR, `${route.slice(1)}.html`)];

  for (const path of candidates) {
    try {
      return await readFile(path, 'utf8');
    } catch {
      // Try next static build layout.
    }
  }
  throw new Error(`Built HTML not found for route ${route} (tried ${candidates.join(', ')})`);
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

function jsonLdHashes(html) {
  const hashes = [];
  for (const match of html.matchAll(/<script\b([^>]*)>([\s\S]*?)<\/script>/gi)) {
    const attrs = match[1] ?? '';
    const content = match[2] ?? '';
    if (/\bsrc\s*=/i.test(attrs)) continue;
    assert.match(attrs, /type\s*=\s*["']application\/ld\+json["']/i, `unexpected executable inline script: <script${attrs}>`);
    hashes.push(`'sha256-${createHash('sha256').update(content).digest('base64')}'`);
  }
  return hashes;
}

async function main() {
  const [enHome, esHome, enN8n, esN8n, sitemap, headers] = await Promise.all([
    readPage('/'),
    readPage('/es'),
    readPage('/moving-off-n8n'),
    readPage('/es/moving-off-n8n'),
    readFile(join(DIST_DIR, 'sitemap-0.xml'), 'utf8'),
    readFile(join(DIST_DIR, '_headers'), 'utf8'),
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

  for (const [route, html] of [
    ['/moving-off-n8n', enN8n],
    ['/es/moving-off-n8n', esN8n],
  ]) {
    const hashes = jsonLdHashes(html);
    assert.ok(hashes.length > 0, `${route}: expected JSON-LD script block`);
    for (const hash of hashes) {
      assert.ok(headers.includes(hash), `dist/_headers is missing CSP hash ${hash} for ${route}`);
    }
  }

  console.log('[verify-dist] Verified header routing, sitemap routes, and CSP hashes for EN/ES pages.');
}

await main();
