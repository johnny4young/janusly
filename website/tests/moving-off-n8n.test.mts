import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import { test } from 'node:test';
import { en } from '../src/i18n/en.ts';
import { es } from '../src/i18n/es.ts';

const WEBSITE_DIR = resolve(import.meta.dirname, '..');
const REPO_DIR = resolve(WEBSITE_DIR, '..');

test('every executor, trigger, and tool identifier cited in movingOffN8n exists in Rust source', async () => {
  const dagEngineRs = await readFile(
    resolve(REPO_DIR, 'rust/crates/janusly-server/src/dag_engine.rs'),
    'utf8',
  );
  const matchBlock = dagEngineRs.match(
    /match node\.node_type\.as_str\(\)\s*\{([\s\S]*?)\n\s*other\s*=>/,
  );
  assert.ok(
    matchBlock,
    'node_type dispatch match not found in rust/crates/janusly-server/src/dag_engine.rs',
  );
  const executorIds = new Set<string>();
  for (const arm of matchBlock[1].matchAll(/(?:^|\|)\s*"([a-z0-9_]+)"(?=\s*(?:\||=>))/gm)) {
    executorIds.add(arm[1]);
  }

  const toolsRs = await readFile(
    resolve(REPO_DIR, 'rust/crates/janusly-core/src/tools.rs'),
    'utf8',
  );
  const toolIds = new Set<string>();
  for (const match of toolsRs.matchAll(/\bname:\s*"([a-z0-9._-]+)"\.to_owned\(\)/g)) {
    toolIds.add(match[1]);
  }

  for (const [locale, dict] of [
    ['en', en],
    ['es', es],
  ] as const) {
    for (const group of dict.movingOffN8n.checklist.groups) {
      assert.ok(group.primitives.length > 0, `${locale} group ${group.title} has no primitives`);
      for (const id of group.primitives) {
        if (group.kind === 'executors') {
          assert.ok(
            executorIds.has(id),
            `${locale}: executor/trigger "${id}" not found in rust/crates/janusly-server/src/dag_engine.rs`,
          );
        } else if (group.kind === 'tools') {
          assert.ok(
            toolIds.has(id),
            `${locale}: tool "${id}" not found in rust/crates/janusly-core/src/tools.rs`,
          );
        } else {
          assert.fail(`unexpected checklist kind "${group.kind}"`);
        }
      }
    }
  }
});

test('MovingOffN8nPage and Header preserve strict CSP, subpage anchor routing, and zero left accent bars', async () => {
  const [pageComponent, headerComponent] = await Promise.all([
    readFile(resolve(WEBSITE_DIR, 'src/components/MovingOffN8nPage.astro'), 'utf8'),
    readFile(resolve(WEBSITE_DIR, 'src/components/Header.astro'), 'utf8'),
  ]);

  assert.doesNotMatch(pageComponent, /<script\b/i, 'MovingOffN8nPage must not embed script tags');
  assert.doesNotMatch(
    pageComponent,
    /\bborder-left\b|\bborder-inline-start\b|\bborder-l-\d|\bborder-s-\d/,
    'MovingOffN8nPage must not use left accent bars',
  );

  // Header must route desktop nav, mobile nav, and both CTAs through sectionHref.
  assert.match(headerComponent, /const sectionHref\s*=/);
  assert.equal(
    (headerComponent.match(/href=\{sectionHref\(/g) ?? []).length,
    4,
    'Header must apply sectionHref to desktop nav, mobile nav, and both #access CTAs',
  );
});
