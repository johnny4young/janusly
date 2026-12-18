/**
 * Build-time RSS 2.0 feed generator backed by the repository CHANGELOG.md.
 * Kept free of path aliases so both Astro and Node's native test runner can
 * import it directly.
 */

export interface ChangelogSection {
  heading: string;
  version: string | null;
  date: string | null;
  isUnreleased: boolean;
  bullets: string[];
}

export interface RssFeedOptions {
  siteUrl?: string;
  repoUrl?: string;
  feedPath?: string;
  title?: string;
  description?: string;
  now?: Date;
  maxBulletsPerItem?: number;
}

const DEFAULT_SITE_URL = 'https://janusly.app';
const DEFAULT_REPO_URL = 'https://github.com/johnny4young/janusly';
const DEFAULT_FEED_PATH = '/rss.xml';
const DEFAULT_TITLE = 'Janusly Releases';
const DEFAULT_DESCRIPTION =
  'Release notes and upcoming v0.1 changes for Janusly — the self-hosted AI operator for business workflows.';

// Matches Keep-a-Changelog or prose semver headings:
//   "## [0.1.0] - 2026-12-20", "## v0.1.0 — 2026-12-20", "## 0.1.0-rc.1"
const SEMVER_HEADING_RE =
  /^\[?v?(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?)\]?(?:\s*[—–-]\s*(\d{4}-\d{2}-\d{2}))?/;
const ISO_DATE_RE = /\b(\d{4}-\d{2}-\d{2})\b/;
const INVALID_XML_CHARS_RE = /[\u0000-\u0008\u000B\u000C\u000E-\u001F\u007F]/g;

export function escapeXml(value: string): string {
  return value
    .replace(INVALID_XML_CHARS_RE, '')
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&apos;');
}

function cleanInlineMarkdown(text: string): string {
  return text
    .replace(/\[([^\]]+)\]\(([^)]+)\)/g, '$1 ($2)')
    .replace(/\*\*([^*]+)\*\*/g, '$1')
    .replace(/__([^_]+)__/g, '$1')
    .replace(/`([^`]+)`/g, '$1')
    .replace(/\s+/g, ' ')
    .trim();
}

function githubAnchorSlug(heading: string): string {
  return heading
    .toLowerCase()
    .trim()
    .replace(/[^a-z0-9\s-]/g, '')
    .replace(/ /g, '-');
}

function parseIsoDateUtc(isoDate: string): Date | null {
  const match = /^(\d{4})-(\d{2})-(\d{2})$/.exec(isoDate);
  if (!match) return null;
  const year = Number(match[1]);
  const month = Number(match[2]);
  const day = Number(match[3]);
  const parsed = new Date(Date.UTC(year, month - 1, day, 0, 0, 0));
  if (
    Number.isNaN(parsed.getTime()) ||
    parsed.getUTCFullYear() !== year ||
    parsed.getUTCMonth() !== month - 1 ||
    parsed.getUTCDate() !== day
  ) {
    return null;
  }
  return parsed;
}

export function parseChangelogSections(markdown: string): ChangelogSection[] {
  const normalized = markdown.replace(/\r\n?/g, '\n');
  const lines = normalized.split('\n');
  const sections: ChangelogSection[] = [];

  let currentHeading: string | null = null;
  let currentSubheading: string | null = null;
  let currentBullets: string[] = [];
  let activeBulletLines: string[] = [];

  const flushBullet = () => {
    if (activeBulletLines.length === 0) return;
    const raw = activeBulletLines.join(' ').trim();
    if (raw.length > 0) {
      const cleaned = cleanInlineMarkdown(raw);
      if (cleaned.length > 0) {
        currentBullets.push(currentSubheading ? `${currentSubheading}: ${cleaned}` : cleaned);
      }
    }
    activeBulletLines = [];
  };

  const flushSection = () => {
    flushBullet();
    if (currentHeading === null) return;
    if (currentBullets.length > 0) {
      const heading = currentHeading.trim();
      const semverMatch = SEMVER_HEADING_RE.exec(heading);
      const dateMatch = semverMatch?.[2] ?? ISO_DATE_RE.exec(heading)?.[1] ?? null;
      sections.push({
        heading,
        version: semverMatch ? semverMatch[1] : null,
        date: dateMatch,
        isUnreleased: /^\[?unreleased\]?$/i.test(heading),
        bullets: currentBullets,
      });
    }
    currentHeading = null;
    currentSubheading = null;
    currentBullets = [];
  };

  for (const line of lines) {
    const h2 = /^##\s+(.+?)\s*$/.exec(line);
    if (h2) {
      flushSection();
      currentHeading = h2[1];
      continue;
    }

    if (currentHeading === null) {
      continue;
    }

    const h3 = /^###\s+(.+?)\s*$/.exec(line);
    if (h3) {
      flushBullet();
      currentSubheading = cleanInlineMarkdown(h3[1]);
      continue;
    }

    const bullet = /^[-*]\s+(.*)$/.exec(line);
    if (bullet) {
      flushBullet();
      activeBulletLines.push(bullet[1].trim());
      continue;
    }

    if (activeBulletLines.length > 0) {
      if (line.trim() === '') {
        flushBullet();
      } else if (/^\s+\S/.test(line)) {
        activeBulletLines.push(line.trim());
      } else {
        flushBullet();
      }
    }
  }

  flushSection();
  return sections;
}

function summarizeBullets(bullets: string[], maxBullets: number): string {
  const shown = bullets.slice(0, maxBullets).map((item) => `- ${item}`);
  const remaining = bullets.length - shown.length;
  if (remaining > 0) {
    shown.push(`- (+${remaining} more entries in CHANGELOG.md)`);
  }
  return shown.join('\n');
}

interface FeedItem {
  title: string;
  link: string;
  guid: string;
  guidIsPermaLink: boolean;
  pubDate: Date;
  description: string;
}

export function buildRssFromChangelog(markdown: string, options: RssFeedOptions = {}): string {
  if (typeof markdown !== 'string' || markdown.trim().length === 0) {
    throw new Error('Cannot build RSS feed: CHANGELOG.md is empty.');
  }

  const sections = parseChangelogSections(markdown);
  if (sections.length === 0) {
    throw new Error('Cannot build RSS feed: CHANGELOG.md has no sections with bullet entries.');
  }

  const siteUrl = (options.siteUrl ?? DEFAULT_SITE_URL).replace(/\/$/, '');
  const repoUrl = (options.repoUrl ?? DEFAULT_REPO_URL).replace(/\/$/, '');
  const feedPath = options.feedPath ?? DEFAULT_FEED_PATH;
  const feedUrl = `${siteUrl}${feedPath.startsWith('/') ? feedPath : `/${feedPath}`}`;
  const title = options.title ?? DEFAULT_TITLE;
  const description = options.description ?? DEFAULT_DESCRIPTION;
  const now = options.now ?? new Date();
  const maxBullets = options.maxBulletsPerItem ?? 12;

  const released = sections.filter((section) => section.version !== null);
  const items: FeedItem[] = [];

  if (released.length > 0) {
    for (const section of released) {
      const version = section.version!;
      const releaseUrl = `${repoUrl}/releases/tag/v${version}`;
      const pubDate = (section.date ? parseIsoDateUtc(section.date) : null) ?? now;
      items.push({
        title: `Janusly v${version}`,
        link: releaseUrl,
        guid: releaseUrl,
        guidIsPermaLink: true,
        pubDate,
        description: summarizeBullets(section.bullets, maxBullets),
      });
    }
  } else {
    // Pre-v0.1 repository: emit the upcoming v0.1 changelog item from Unreleased
    // plus any dated milestone sections below it so the feed is truthful and non-empty.
    for (const section of sections) {
      const anchor = githubAnchorSlug(section.heading);
      const link = `${repoUrl}/blob/main/CHANGELOG.md${anchor ? `#${anchor}` : ''}`;
      if (section.isUnreleased) {
        items.push({
          title: 'Upcoming v0.1 (Unreleased)',
          link,
          guid: `${feedUrl}#unreleased-v0.1`,
          guidIsPermaLink: false,
          pubDate: now,
          description: summarizeBullets(section.bullets, maxBullets),
        });
      } else {
        const pubDate = (section.date ? parseIsoDateUtc(section.date) : null) ?? now;
        items.push({
          title: `Janusly — ${section.heading}`,
          link,
          guid: `${feedUrl}#${anchor || 'changelog'}`,
          guidIsPermaLink: false,
          pubDate,
          description: summarizeBullets(section.bullets, maxBullets),
        });
      }
    }
  }

  if (items.length === 0) {
    throw new Error('Cannot build RSS feed: no publishable changelog items were extracted.');
  }

  const lastBuildDate = items[0].pubDate.toUTCString();
  const renderedItems = items
    .map(
      (item) => [
        '    <item>',
        `      <title>${escapeXml(item.title)}</title>`,
        `      <link>${escapeXml(item.link)}</link>`,
        `      <guid isPermaLink="${item.guidIsPermaLink ? 'true' : 'false'}">${escapeXml(item.guid)}</guid>`,
        `      <pubDate>${escapeXml(item.pubDate.toUTCString())}</pubDate>`,
        `      <description>${escapeXml(item.description)}</description>`,
        '    </item>',
      ].join('\n'),
    )
    .join('\n');

  return [
    '<?xml version="1.0" encoding="UTF-8"?>',
    '<rss version="2.0" xmlns:atom="http://www.w3.org/2005/Atom">',
    '  <channel>',
    `    <title>${escapeXml(title)}</title>`,
    `    <link>${escapeXml(siteUrl)}</link>`,
    `    <description>${escapeXml(description)}</description>`,
    '    <language>en</language>',
    `    <lastBuildDate>${escapeXml(lastBuildDate)}</lastBuildDate>`,
    `    <atom:link href="${escapeXml(feedUrl)}" rel="self" type="application/rss+xml" />`,
    renderedItems,
    '  </channel>',
    '</rss>',
    '',
  ].join('\n');
}
