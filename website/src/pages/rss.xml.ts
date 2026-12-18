import type { APIRoute } from 'astro';
import { readFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import { buildRssFromChangelog } from '~/lib/rss';
import { SITE } from '~/lib/site';

export const prerender = true;

export const GET: APIRoute = async () => {
  const changelogPath = resolve(process.cwd(), '..', 'CHANGELOG.md');
  const markdown = await readFile(changelogPath, 'utf8');
  const xml = buildRssFromChangelog(markdown, {
    siteUrl: SITE.url,
    repoUrl: SITE.social.githubUrl,
    feedPath: SITE.rssPath,
  });

  return new Response(xml, {
    headers: {
      'Content-Type': 'application/rss+xml; charset=utf-8',
    },
  });
};
