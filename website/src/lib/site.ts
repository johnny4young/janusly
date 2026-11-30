export const SITE = {
  url: 'https://janusly.app',
  name: 'Janusly',
  tagline: 'The AI operator for business workflows.',
  description:
    'Janusly designs, runs, recovers, and operates business workflows from one Go binary: React control plane, PostgreSQL 18 durable queue, MCP client and server, OpenTelemetry built in.',
  contactUrl: 'https://github.com/johnny4young/janusly',
  social: {
    githubUrl: 'https://github.com/johnny4young/janusly',
  },
  docsUrl: 'https://github.com/johnny4young/janusly/tree/main/docs',
  securityUrl: 'https://github.com/johnny4young/janusly#security-posture',
} as const;

export const NAV = [
  { href: '#workflows', key: 'workflows' },
  { href: '#product', key: 'product' },
  { href: '#integrations', key: 'integrations' },
  { href: '#access', key: 'access' },
  { href: '#faq', key: 'faq' },
] as const;
