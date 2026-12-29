import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import { test } from 'node:test';
import { buildRssFromChangelog, escapeXml, parseChangelogSections } from '../src/lib/rss.ts';
import { SITE } from '../src/lib/site.ts';

const FEED = { siteUrl: SITE.url, repoUrl: SITE.social.githubUrl, feedPath: SITE.rssPath };
const REPO_CHANGELOG_PATH = resolve(import.meta.dirname, '..', '..', 'CHANGELOG.md');

function assertWellFormedRssXml(xml: string) {
  assert.ok(xml.startsWith('<?xml version="1.0" encoding="UTF-8"?>\n'), 'missing XML declaration');
  assert.match(xml, /<rss version="2\.0" xmlns:atom="http:\/\/www\.w3\.org\/2005\/Atom">/);
  assert.match(
    xml,
    /<atom:link href="https:\/\/janusly\.app\/rss\.xml" rel="self" type="application\/rss\+xml" \/>/,
  );
  assert.ok(xml.includes('<channel>') && xml.includes('</channel>'), 'missing channel wrapper');
  assert.ok(xml.trimEnd().endsWith('</rss>'), 'missing closing </rss>');

  const openItems = (xml.match(/<item>/g) ?? []).length;
  const closeItems = (xml.match(/<\/item>/g) ?? []).length;
  assert.ok(openItems > 0, 'feed must contain at least one <item>');
  assert.equal(openItems, closeItems, 'unbalanced <item> tags');

  // Verify no unescaped ampersands remain anywhere in the XML output.
  const badAmpersand = xml.match(/&(?!amp;|lt;|gt;|quot;|apos;|#\d+;|#x[0-9a-fA-F]+;)/);
  assert.equal(badAmpersand, null, `found unescaped ampersand in XML: ${badAmpersand?.[0]}`);
}

test('builds a valid non-empty RSS 2.0 feed from the repository CHANGELOG.md', async () => {
  // Only shape checks here: the release that adds a version heading must not break the deploy.
  const markdown = await readFile(REPO_CHANGELOG_PATH, 'utf8');
  const xml = buildRssFromChangelog(markdown, FEED);

  assertWellFormedRssXml(xml);
  assert.match(xml, /<title>Janusly Releases<\/title>/);
});

test('publishes Unreleased as the upcoming v0.1 item before any release', () => {
  const sample = [
    '# Changelog',
    '',
    '## Unreleased',
    '',
    '- Draft feature.',
    '',
    '## New baseline — 2026-08-03',
    '',
    '- Baseline.',
  ].join('\n');
  const xml = buildRssFromChangelog(sample, { ...FEED, now: new Date('2026-12-18T00:00:00Z') });

  assertWellFormedRssXml(xml);
  assert.match(xml, /<title>Upcoming v0\.1 \(Unreleased\)<\/title>/);
  assert.match(xml, /<pubDate>Fri, 18 Dec 2026 00:00:00 GMT<\/pubDate>/);
  assert.match(xml, /<pubDate>Mon, 03 Aug 2026 00:00:00 GMT<\/pubDate>/);
});

test('prefers released semver sections over Unreleased once releases exist', () => {
  const sample = [
    '# Changelog',
    '',
    '## Unreleased',
    '',
    '- Draft feature not yet tagged.',
    '',
    '## [0.2.0] - 2026-12-20',
    '',
    '### Added',
    '- Support `a < b && c > d` in expressions & "quoted" \'values\'.',
    '',
    '## v0.1.0 — 2026-11-01',
    '',
    '- Initial self-hostable Rust binary and Docker image.',
  ].join('\n');

  const xml = buildRssFromChangelog(sample, { ...FEED, now: new Date('2026-12-21T00:00:00Z') });

  assertWellFormedRssXml(xml);
  assert.doesNotMatch(xml, /Upcoming v0\.1 \(Unreleased\)/);
  assert.match(xml, /<title>Janusly v0\.2\.0<\/title>/);
  assert.match(xml, /<link>https:\/\/github\.com\/johnny4young\/janusly\/releases\/tag\/v0\.2\.0<\/link>/);
  assert.match(xml, /<pubDate>Sun, 20 Dec 2026 00:00:00 GMT<\/pubDate>/);
  assert.match(xml, /<title>Janusly v0\.1\.0<\/title>/);
  assert.match(xml, /<pubDate>Sun, 01 Nov 2026 00:00:00 GMT<\/pubDate>/);
  // HTML-escaped inside an XML-escaped description, so readers show the text literally.
  assert.ok(
    xml.includes(
      '&lt;li&gt;Added: Support a &amp;lt; b &amp;amp;&amp;amp; c &amp;gt; d in expressions &amp;amp; ' +
        '&amp;quot;quoted&amp;quot; &amp;apos;values&amp;apos;.&lt;/li&gt;',
    ),
  );
});

test('escapeXml escapes all XML special characters and strips control characters', () => {
  assert.equal(
    escapeXml(`A & B <tag attr="x">'y'\u0000\u0007`),
    'A &amp; B &lt;tag attr=&quot;x&quot;&gt;&apos;y&apos;',
  );
});

test('fails closed when CHANGELOG.md is empty or contains zero sections/bullets', () => {
  assert.throws(() => buildRssFromChangelog('', FEED), /empty/i);
  assert.throws(() => buildRssFromChangelog('   \n\t\n  ', FEED), /empty/i);
  assert.throws(() => buildRssFromChangelog('# Changelog\n\n## Unreleased\n\n', FEED), /no sections with bullet/i);
  assert.throws(
    () => buildRssFromChangelog('# Changelog\n\nProse without any sections or list entries.\n', FEED),
    /no sections with bullet/i,
  );
  assert.deepEqual(parseChangelogSections('# Changelog\n\n## Unreleased\n'), []);
});
