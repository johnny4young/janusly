import assert from 'node:assert/strict';
import { test } from 'node:test';
import { en } from '../src/i18n/en.ts';
import { es } from '../src/i18n/es.ts';
import { SITE } from '../src/lib/site.ts';

// \b is ASCII-only, so it cannot sit next to "única".
const FALSE_CLAIMS = [
  /\b(?:only|sole) (?:external )?(?:dependenc(?:y|ies)|requirements?)\b/iu,
  /únic[ao]s? (?:dependencias?|requisitos?)/iu,
  /\bno control plane\b|sin plano de control/iu,
  /Supabase(?: Auth)? (?:or|o) WorkOS|WorkOS(?: SSO)? (?:or|o) Supabase/iu,
];

const stringsOf = (value: unknown): string[] =>
  typeof value === 'string' ? [value] : value && typeof value === 'object' ? Object.values(value).flatMap(stringsOf) : [];

for (const [locale, dict] of [
  ['en', en],
  ['es', es],
] as const) {
  test(`${locale}: every list of what production needs names Supabase Auth`, () => {
    const answer = (question: RegExp) => dict.faq.items.find((item) => question.test(item.q))?.a ?? '';
    const kubernetes = answer(/Kubernetes/);
    const footprint = dict.movingOffN8n.comparison.rows.find((row) => /footprint|huella/i.test(row.area))?.janusly ?? '';

    for (const copy of [dict.hero.note, kubernetes, answer(/my data|mis datos/), footprint]) {
      assert.match(copy, /Supabase Auth/);
    }
    assert.match(kubernetes, /WorkOS SSO (?:is optional|es opcional)/);
  });
}

test('no copy says PostgreSQL is enough or that WorkOS replaces Supabase', () => {
  for (const text of stringsOf([en, es, SITE])) {
    for (const claim of FALSE_CLAIMS) assert.doesNotMatch(text, claim);
  }
});
