import assert from 'node:assert/strict';
import { readdir, readFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import { test } from 'node:test';
import { en } from '../src/i18n/en.ts';
import { es } from '../src/i18n/es.ts';

const WEBSITE_DIR = resolve(import.meta.dirname, '..');
const REPO_DIR = resolve(WEBSITE_DIR, '..');

test('every executor, trigger, and tool identifier cited in movingOffN8n exists in Go source', async () => {
  const executorsGo = await readFile(resolve(REPO_DIR, 'internal/executors/executors.go'), 'utf8');
  const registryMatch = executorsGo.match(/func Registry\(\) map\[string\]Func \{[\s\S]*?return map\[string\]Func\{([\s\S]*?)\n\t\}/);
  assert.ok(registryMatch, 'Registry() map not found in internal/executors/executors.go');
  const executorIds = new Set([...registryMatch[1].matchAll(/"([a-z0-9_]+)":/g)].map((m) => m[1]));

  const toolsDir = resolve(REPO_DIR, 'internal/tools');
  const toolFiles = (await readdir(toolsDir)).filter((name) => name.endsWith('.go') && !name.endsWith('_test.go'));
  const toolIds = new Set<string>();
  for (const name of toolFiles) {
    const src = await readFile(resolve(toolsDir, name), 'utf8');
    for (const match of src.matchAll(/\bName:\s*"([a-z0-9._-]+)"/g)) {
      toolIds.add(match[1]);
    }
  }

  for (const [locale, dict] of [
    ['en', en],
    ['es', es],
  ] as const) {
    for (const group of dict.movingOffN8n.checklist.groups) {
      assert.ok(group.primitives.length > 0, `${locale} group ${group.title} has no primitives`);
      for (const id of group.primitives) {
        if (group.kind === 'executors') {
          assert.ok(executorIds.has(id), `${locale}: executor/trigger "${id}" not found in internal/executors/executors.go`);
        } else if (group.kind === 'tools') {
          assert.ok(toolIds.has(id), `${locale}: tool "${id}" not found in internal/tools/*.go`);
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
