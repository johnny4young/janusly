export const en = {
  meta: {
    title: 'Janusly — The AI operator for business workflows',
    description:
      'Turn intent into a reviewable workflow, check declared business outcomes, and recover failures with evidence attached. One Go executable over PostgreSQL 18.',
  },
  common: {
    languageSelect: 'Language',
    switchToCode: 'ES',
    switchToLabel: 'Cambiar a español',
    skipToContent: 'Skip to content',
    homeAria: 'Janusly home',
    primaryNav: 'Primary navigation',
    openMenu: 'Open menu',
    closeMenu: 'Close menu',
    github: 'GitHub',
    requestAccess: 'Request access',
    compareSurfaces: 'Live screens',
    seeProduct: 'See the product',
    exploreWorkflows: 'Explore workflows',
    readDocs: 'Read the docs',
    checkAccessTerms: 'Review access terms',
  },
  nav: {
    workflows: 'Workflows',
    product: 'Product',
    integrations: 'Integrations',
    access: 'Access',
    faq: 'Questions',
    docs: 'Docs',
  },
  hero: {
    pillStrong: 'Self-hosted',
    pillRest: 'Single Go binary · PostgreSQL 18',
    title: 'The AI operator for business workflows.',
    lede:
      'Turn intent into a reviewable workflow, check business outcomes, and triage failures in governed recovery.',
    screenshotAlt: 'Janusly Recovery queue with two open failures and one selected',
    facts: [
      { label: 'Runtime', value: 'Go binary' },
      { label: 'Queue', value: 'Postgres 18' },
      { label: 'Telemetry', value: 'OpenTelemetry' },
    ],
  },
  workflows: {
    title: 'Workflows designed, queued, and recovered together.',
    design: {
      title: 'Design workflows in AI Studio',
      body:
        'AI Studio compiles a brief into an inspectable graph, naming every tool, credential scope, and write approval upfront.',
      uiBadge: 'AI Studio brief',
      uiStatus: '0 AI calls in preview',
      uiPrompt: 'Acknowledge unresolved critical incident within 5m and verify state.',
      uiNodes: ['trigger.pagerduty', 'mcp.ack_incident', 'outcome.check'],
      uiMeta: '11 capabilities mapped · 2 write scopes gated',
      uiAction: 'Review graph',
    },
    run: {
      title: 'Run steps on PostgreSQL 18',
      body:
        'Every workflow step runs as a durable PostgreSQL row with idempotent starts, bounded workers, and LISTEN/NOTIFY wake-ups.',
      uiBadge: 'Durable queue',
      uiStatus: 'LISTEN/NOTIFY + poll',
      uiRows: [
        { step: 'fetch_incident', state: 'done' },
        { step: 'ack_incident', state: 'running' },
        { step: 'verify_state', state: 'queued' },
      ],
      uiMeta: 'Single Go runtime · isolated pools',
    },
    recover: {
      title: 'Triage workflow runs in Recovery Center',
      body:
        'Clustered runs replay cleanly or validate auto-healing drafts against fixtures with external writes off.',
      uiBadge: 'Recovery queue',
      uiStatus: 'Writes suppressed',
      uiCluster: 'notify_owner · PagerDuty assurance',
      uiCheck: 'Validated on fixture before rollout',
      uiMeta: 'Outcome checks verify state',
    },
    operate: {
      title: 'Operate budgets and OpenTelemetry',
      body:
        'Enforce per-workflow AI spend caps, trip the global breaker, and serve OpenTelemetry metrics on localhost 9464.',
      uiBadge: 'Operator controls',
      uiStatus: 'Active',
      uiRows: [
        { control: 'Budget fallback', value: 'Deterministic' },
        { control: 'Circuit breaker', value: 'Ready' },
        { control: 'OTel endpoint', value: '127.0.0.1:9464' },
      ],
      uiMeta: 'Telemetry errors never block runs',
    },
  },
  product: {
    title: 'Product surfaces.',
    tabsAria: 'Product surfaces',
    screens: {
      recovery: {
        id: 'recovery',
        title: 'Recovery',
        summary:
          'Failed steps grouped by root cause alongside replay campaigns and validated remediation drafts.',
        alt: 'Janusly Recovery Center: the failure queue with automation proposals open',
      },
      studio: {
        id: 'studio',
        title: 'AI Studio',
        summary:
          'Intent briefs compiled into explicit node bindings, tenant credentials, and capability approvals.',
        alt: 'Janusly AI Studio: a compiled intent brief and workflow proposal',
      },
      home: {
        id: 'home',
        title: 'Home',
        summary:
          'Outcome posture, longest open downtime counter, and next recovery actions computed from live runs.',
        alt: 'Janusly Home: outcome posture ring and prioritized recovery actions',
      },
    },
  },
  integrations: {
    title: 'Integrations for MCP agents and ops tools.',
    highlight:
      'Janusly connects <strong>MCP agents</strong> to live tools, binding tenant credentials before writes and checking outcomes afterwards.',
    diagramAlt:
      'Janusly MCP hub connecting PostgreSQL, PagerDuty, GitHub, Slack, Anthropic, Claude Code, Codex, and OpenTelemetry.',
    diagramAriaLabel: 'Supported runtime dependencies and MCP integrations',
    note: 'MCP client and server · SSRF-guarded HTTP',
  },
  access: {
    title: 'Access to evaluate Janusly on your infrastructure.',
    body:
      'Inspect the codebase, test suite, and provider-free PagerDuty walkthrough first. Evaluation or deployment requires prior written permission.',
    cta: 'Request access',
    specTitle: 'Runtime and evaluation boundaries',
    specs: [
      { key: 'Executable', value: 'cmd/api -> janusly (:3001)' },
      { key: 'State store', value: 'PostgreSQL 18 baseline schema' },
      { key: 'Metrics', value: '127.0.0.1:9464 (OpenTelemetry)' },
      { key: 'Secrets', value: 'Encrypted at rest, masked in logs' },
      { key: 'Walkthrough', value: 'Provider-free PagerDuty assurance' },
      { key: 'Licensing', value: 'Prior written permission required' },
    ],
    verifyLabel: 'Local verification lane',
    verifyCmd: 'make db-up && make test && make qualify-pagerduty CONFIRM=reset',
  },
  faq: {
    title: 'Questions operators ask first.',
    lead: 'Runtime dependencies, data custody, fallback behavior, and protocol support.',
    stackLabel: 'Core technology stack',
    stack: [
      { icon: 'go', name: 'Go runtime', role: 'API, UI, workers' },
      { icon: 'postgres', name: 'PostgreSQL 18', role: 'Queue and state' },
      { icon: 'docker', name: 'Container', role: 'Binary release' },
      { icon: 'openapi', name: 'OpenAPI', role: 'Contract schema' },
    ],
    items: [
      {
        q: 'Does Janusly need Kubernetes?',
        a: 'No. One Go binary serves API, UI, and workers on PostgreSQL 18.',
      },
      {
        q: 'Where does workflow state live?',
        a: 'State stays in your PostgreSQL database; secrets stay encrypted and masked.',
      },
      {
        q: 'How do workflows handle AI limits?',
        a: 'Calls fall back deterministically while checks gate downstream workflow steps.',
      },
      {
        q: 'Does Janusly connect to MCP agents?',
        a: 'Yes. Janusly works as both an MCP client and MCP server.',
      },
      {
        q: 'Is the Janusly console in Spanish?',
        a: 'Yes. Both the console and site ship in English and Spanish.',
      },
    ],
  },
  footer: {
    ctaTitle: 'Start with one workflow you can verify.',
    ctaBody:
      'Review the provider-free walkthrough before authorizing writes against a live service.',
    colProduct: 'Platform',
    colResources: 'Resources',
    colLanguage: 'Language',
    docs: 'Docs',
    github: 'GitHub',
    security: 'Security',
    rights: '© 2026 Janusly · janusly.app',
    trademarks: 'Product names and logos are trademarks of their owners.',
  },
} as const;

type Widen<T> = T extends string
  ? string
  : T extends readonly (infer U)[]
    ? Widen<U>[]
    : { [K in keyof T]: Widen<T[K]> };

export type Dictionary = Widen<typeof en>;
