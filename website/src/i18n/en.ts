export const en = {
  meta: {
    title: 'Janusly — The AI operator for your business workflows',
    description:
      'Design workflows with AI, run them on a durable PostgreSQL queue, and recover failures with the evidence attached. One Go executable, on your infrastructure.',
  },
  common: {
    languageSelect: 'Language',
    skipToContent: 'Skip to content',
    homeAria: 'Janusly home',
    primaryNav: 'Primary navigation',
    mobileNav: 'Mobile navigation',
    openMenu: 'Open menu',
    closeMenu: 'Close menu',
    github: 'GitHub',
    requestAccess: 'Request access',
    seeRecoveryCenter: 'See the Recovery Center',
    readDocs: 'Read the docs',
    talkToUs: 'Talk to us',
    copyCommand: 'Copy command',
    copiedCommand: 'Copied',
  },
  nav: {
    why: 'Why Janusly',
    product: 'Product',
    access: 'Access',
    faq: 'FAQ',
    docs: 'Docs',
  },
  hero: {
    pill: 'Self-hosted · one executable · your PostgreSQL',
    titleBefore: 'The ',
    titleAccent: 'AI operator',
    titleAfter: ' for your business workflows.',
    lede:
      'Janusly turns intent into a reviewable workflow, checks declared business outcomes, and brings failures into governed recovery. Technical completion is not the same as a verified result. One Go binary, on your infrastructure.',
    note: 'Docker image or a single binary. PostgreSQL 18. No control plane to rent.',
    statusBadge: '2 open',
    screenshotAlt: 'Janusly Home: workspace health, the failures that need a decision and the next action',
    caption: 'Home, over a seeded organization: health, what needs you and the next action, computed from your runs.',
  },
  trust: {
    ariaLabel: 'Platform facts',
    binary: 'One Go executable',
    postgres: 'PostgreSQL as the durable queue',
    mcp: 'MCP client and server',
    otel: 'OpenTelemetry built in',
    credentials: 'Tenant-scoped credentials',
  },
  why: {
    kicker: 'Why Janusly',
    title: 'Design, run, verify and recover in one place.',
    lede:
      'Design, run, recover and operate live in the same runtime, so a failure on Tuesday is a workflow change on Wednesday, with the evidence attached.',
    design: {
      title: 'Design',
      body:
        'Describe the outcome. AI Studio compiles an intent brief into a workflow you can read, with every tool, credential and approval named before anything runs.',
      tag: 'Intent brief -> graph',
    },
    run: {
      title: 'Run',
      body:
        'Every step is a row in your PostgreSQL. Idempotent starts, bounded workers, LISTEN/NOTIFY wake-ups and polling as the fallback, with no separate broker to babysit.',
      tag: 'PostgreSQL durable queue',
    },
    recover: {
      title: 'Recover',
      body:
        'Failures cluster by cause. Replay one, run a campaign over the cluster, or validate an auto-healing draft on a fixture first with external writes suppressed.',
      tag: 'Fixtures · writes off',
    },
    operate: {
      title: 'Operate',
      body:
        'AI spend budgets per workflow, alert policies, a global circuit breaker that pauses every entry point until you resume, public status pages, and OTel metrics out of the box.',
      tag: 'Budgets · circuit breaker',
    },
  },
  product: {
    kicker: 'Product',
    title: 'What an operator sees on a bad morning.',
    lede: 'Three surfaces, one runtime, no diagrams: every screen below is the product over a seeded organization.',
    zoomLabel: 'Expand',
    closeLightbox: 'Close preview',
    screens: {
      recovery: {
        route: '#/recover',
        title: 'Recovery Center',
        caption: 'The queue of failed steps, the cluster they belong to, replay campaigns and the auto-healing proposals waiting for a decision.',
        alt: 'Janusly Recovery Center: the failure queue with the automation panel open',
      },
      studio: {
        route: '#/ai-studio',
        title: 'AI Studio',
        caption: 'An intent brief compiled from a sentence, the capabilities it binds to, and a proposal you read before it becomes a draft.',
        alt: 'Janusly AI Studio: a compiled intent brief and a workflow proposal',
      },
      activity: {
        route: '#/runs',
        title: 'Activity',
        caption: 'Runs and recoveries in one timeline, each with its status and the next action.',
        alt: 'Janusly Activity: runs and recovery cases in one chronological table',
      },
    },
  },
  access: {
    kicker: 'Access',
    title: 'Evaluate Janusly on your infrastructure.',
    body: 'Review the product, test suite and evidence first. Evaluation or deployment requires prior written permission; contact the copyright holder about licensing.',
    cta: 'Discuss access on GitHub',
    cardTitle: 'Evaluation path',
    steps: [
      'Inspect the Go runtime, PostgreSQL 18 schema and test suite on GitHub.',
      'Request prior written evaluation or deployment permission from the copyright holder.',
      'Once authorized, run the provider-free PagerDuty walkthrough locally before wiring real credentials.',
    ],
    verifyLabel: 'Provider-free local walkthrough',
    verifyCmd: 'make frontend-install && make qualify-pagerduty CONFIRM=reset',
  },
  faq: {
    kicker: 'FAQ',
    title: 'Questions operators ask first.',
    lede: 'Deployment footprint, data custody, deterministic fallbacks, MCP interoperability and localization.',
    securityLink: 'Read security posture',
    items: [
      {
        q: 'Do I need Kubernetes?',
        a: 'No. One executable serves the API, the web app, the workers and the maintenance loops, and PostgreSQL 18 is the only dependency. A container image build is part of every release.',
      },
      {
        q: 'Where does my data live?',
        a: 'Workflow state and evidence live in your PostgreSQL. Configured integrations and AI providers receive the data needed for their calls. Credentials are encrypted at rest and withheld from lists, logs and error payloads; authorized provider calls use them.',
      },
      {
        q: 'What happens when the AI provider is down or over budget?',
        a: 'AI calls return a deterministic fallback envelope when unavailable or over budget. A fallback is not proof that the business objective was met: configured outcome checks can still reject it or quarantine downstream work.',
      },
      {
        q: 'Can it use my existing tools and agents?',
        a: 'Yes. Janusly is an MCP client for your tools and an MCP server that exposes your workflows to the agents you already run.',
      },
      {
        q: 'Is it available in Spanish?',
        a: 'The product ships in English and Spanish, and so does this site.',
      },
    ],
  },
  finalCta: {
    title: 'Start with one workflow you can verify.',
    body: 'Review the provider-free walkthrough and its evidence limits before authorizing actions against a real service.',
  },
  footer: {
    navAria: 'Footer navigation',
    rights: '© 2026 Janusly · janusly.app',
    docs: 'Docs',
    github: 'GitHub',
    security: 'Security',
    contact: 'Contact',
  },
} as const;

/** The English dictionary's shape with every literal widened, so the Spanish
 *  dictionary must match key for key without repeating the English strings. */
type Widen<T> = T extends string
  ? string
  : T extends readonly (infer U)[]
    ? Widen<U>[]
    : { [K in keyof T]: Widen<T[K]> };

export type Dictionary = Widen<typeof en>;
