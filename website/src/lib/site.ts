/**
 * Site-wide constants. Single source of truth for URLs, repo coordinates and
 * the tagline used across <head>.
 */

export const SITE = {
  url: 'https://janusly.app',
  name: 'Janusly',
  tagline: 'The AI operator for your business workflows.',
  description:
    'Janusly designs, runs, recovers and governs business workflows and external AI agents from one Rust executable: React control plane, PostgreSQL 18 durable queue, Remote MCP + OAuth, Prometheus metrics built in.',
  // No support mailbox exists yet: conversations start on GitHub until one does.
  contactUrl: 'https://github.com/johnny4young/janusly',
  social: {
    githubUrl: 'https://github.com/johnny4young/janusly',
  },
  docsUrl: 'https://github.com/johnny4young/janusly/tree/main/docs',
  securityUrl: 'https://github.com/johnny4young/janusly#security-posture',
  rssPath: '/rss.xml',
  subscribeUrl: 'https://updates.johnny4young.dev/api/subscribe',
  productSlug: 'janusly',
} as const;

export const NAV = [
  { href: '#why', key: 'why' },
  { href: '#product', key: 'product' },
  { href: '#agents', key: 'agents' },
  { href: '#access', key: 'access' },
  { href: '#faq', key: 'faq' },
] as const;
