export const en = {
  meta: {
    title: 'Janusly — The AI operator for your business workflows',
    description:
      'Design workflows with AI, run them on a durable PostgreSQL queue, govern external coding agents over Remote MCP, and recover failures with the evidence attached.',
  },
  common: {
    languageSelect: 'Language',
    skipToContent: 'Skip to content',
    homeAria: 'Janusly home',
    primaryNav: 'Primary navigation',
    mobileNav: 'Mobile navigation',
    openMenu: 'Open menu',
    closeMenu: 'Close menu',
    switchToDark: 'Switch to dark theme',
    switchToLight: 'Switch to light theme',
    github: 'GitHub',
    requestAccess: 'Evaluate locally',
    seeProductTour: 'Explore the console',
    readDocs: 'Read the docs',
    talkToUs: 'Talk to us',
    copyCommand: 'Copy command',
    copiedCommand: 'Copied',
  },
  nav: {
    why: 'Why Janusly',
    product: 'Product',
    agents: 'Agents',
    access: 'Access',
    faq: 'FAQ',
    docs: 'Docs',
  },
  hero: {
    pill: 'Self-hosted · one Rust binary · PostgreSQL 18',
    titleBefore: 'The ',
    titleAccent: 'AI operator',
    titleAfter: ' for your business workflows.',
    lede:
      'Janusly turns intent into a reviewable workflow, holds risky writes in a live decision inbox, governs external agents over Remote MCP, and brings failures into recovery with the evidence attached.',
    note: 'Single Rust binary or Docker image. PostgreSQL 18. Supabase Auth for production sign-in. Light and dark console.',
    statusBadge: '1 waiting · 2 open',
    screenshotAlt:
      'Janusly Home decision inbox: a pending tool approval with the exact call payload, deadline ring, and second-person rule beside open recovery failures',
    caption:
      'Home decision inbox over a seeded organization: waiting approvals with exact call payloads, deadlines, and open recovery work computed from live runs.',
  },
  trust: {
    ariaLabel: 'Platform facts',
    binary: 'One Rust executable',
    postgres: 'PostgreSQL 18 durable queue',
    mcp: 'Remote MCP + OAuth',
    lanes: 'Actor lanes & human gates',
    metrics: 'Prometheus metrics built in',
  },
  why: {
    kicker: 'Why Janusly',
    title: 'Design, run, verify and recover in one place.',
    lede:
      'Authoring, execution, recovery, and agent governance share one runtime, so a failure on Tuesday becomes a qualified workflow change on Wednesday.',
    design: {
      title: 'Design',
      body:
        'Describe the outcome. AI Studio compiles an intent brief into readable steps with clear read, write, and approval boundaries, tested in a dry run with external writes off.',
      tag: 'Intent brief -> dry-run draft',
    },
    run: {
      title: 'Run',
      body:
        'Every step is a row in your PostgreSQL. Idempotent starts, bounded workers, LISTEN/NOTIFY wake-ups, and actor lanes showing system steps, agents, and human decisions together.',
      tag: 'PostgreSQL 18 · actor lanes',
    },
    recover: {
      title: 'Recover',
      body:
        'Failures cluster by root cause. Replay one step, launch a campaign over the cluster, or validate an auto-healing draft on a fixture before touching production.',
      tag: 'Fixtures · writes off',
    },
    operate: {
      title: 'Operate',
      body:
        'Three-key write gates, second-person publish approvals, AI spend budgets per workflow, a global circuit breaker, and Prometheus metrics out of the box.',
      tag: 'Write keys · publish gates',
    },
  },
  product: {
    kicker: 'Product',
    title: 'Every surface an operator needs, live from one binary.',
    lede:
      'Filter by workflow stage and expand any screen to full 1440px detail. Every view below is captured directly from the running product.',
    filterAria: 'Filter product screens',
    filterStatus: '{filter}: {count} views shown',
    filters: {
      all: 'All views',
      runs: 'Runs & decisions',
      recovery: 'Recovery',
      builder: 'Builder & AI',
      agents: 'Agents & governance',
    },
    zoomLabel: 'Expand',
    closeLightbox: 'Close preview',
    screens: {
      lanes: {
        category: 'runs',
        route: '#/runs/1a6217e4',
        title: 'Run Actor Lanes & Decision Pane',
        caption:
          'System steps, multi-agent review, and human approvals on one timeline with the exact tool payload, deadline ring, and keyboard decision shortcuts.',
        alt: 'Janusly Run page: Actor Lanes timeline showing System, Policy review agents, and People lanes beside the live tool approval decision panel',
      },
      recovery: {
        category: 'recovery',
        route: '#/recover',
        title: 'Recovery Center',
        caption:
          'Failed steps clustered by cause, single or cluster replay, Recovery Lab dry runs, and supervised auto-healing proposals.',
        alt: 'Janusly Recovery Center: failure queue grouped by DNS lookup cluster with Suggest fix, Replay in Lab, and automation patterns',
      },
      studio: {
        category: 'builder',
        route: '#/ai-studio',
        title: 'AI Studio & Builder',
        caption:
          'An intent brief compiled into proposed steps on the canvas with read/write badges, authorship provenance, and catalog checks before applying.',
        alt: 'Janusly AI Studio: proposed workflow steps on the canvas with read, approval, and write badges beside the review proposal panel',
      },
      publish: {
        category: 'agents',
        route: '#/publishRequests',
        title: 'Publish Requests',
        caption:
          'Agent-authored drafts list every outbound host, credential name, diff from production, and qualification receipt before a person releases them.',
        alt: 'Janusly Publish Requests: pending draft from Claude Code showing external host hooks.example.com, credential refunds_token, and structural diff',
      },
      agentsAccess: {
        category: 'agents',
        route: '#/operations/agents',
        title: 'Agents & Access',
        caption:
          'Scoped external MCP clients with expiry and rate limits, the three-key write governance matrix, and tools that always wait for a person.',
        alt: 'Janusly Settings Agents and Access: scoped MCP clients for Claude Code, Codex, and CI with three-key write controls and approval-required tools',
      },
      activity: {
        category: 'runs',
        route: '#/runs',
        title: 'Activity Timeline',
        caption:
          'Runs and recovery cases in one chronological table, each with its current status and direct next action.',
        alt: 'Janusly Activity: chronological table of runs and linked recovery cases with status badges and next actions',
      },
    },
  },
  agents: {
    kicker: 'External agents · Remote MCP',
    title: 'Govern Claude Code, Codex and Cursor without handing over the keys.',
    lede:
      'One Rust binary and PostgreSQL 18 govern the coding agents your team already runs: Remote MCP with OAuth or scoped tokens, live --gate hooks, three-key write checks, and observed sessions compiled into reviewable workflow drafts.',
    cliLabel: 'Install Remote MCP for Claude Code, Cursor & Codex (no tokens written to disk)',
    cliCmd: 'janusly mcp install --target claude-code,cursor,codex --url https://your-host',
    cards: [
      {
        icon: 'lucide:key-round',
        title: 'Scoped MCP clients & OAuth',
        body: 'Issue per-agent credentials for read, propose, test, or publish with expiration, rate limits, and one-click token rotation or revocation.',
      },
      {
        icon: 'lucide:shield-alert',
        title: 'Three-key writes & live --gate hooks',
        body: 'Outbound writes only execute when server, organization, and agent keys agree, while --gate hooks pause risky agent tool calls for a human decision in Home.',
      },
      {
        icon: 'lucide:git-branch',
        title: 'Observed sessions to workflow drafts',
        body: 'Record Claude Code, Codex, or Cursor sessions in the Agent activity map, trace linked runs, and convert verified MCP tool calls into reviewable workflow drafts.',
      },
      {
        icon: 'lucide:user-check',
        title: 'Second-person publish gate',
        body: 'Agent drafts show external hosts, secret names, diffs, and passed fixture receipts so another team member can approve or reject with full context.',
      },
    ],
  },
  access: {
    kicker: 'Licensing & evaluation',
    title: 'Evaluate Janusly on your infrastructure.',
    body: 'Janusly is dual-licensed under GNU AGPLv3 (AGPL-3.0-only) and a Commercial / Enterprise Edition license for organizations that need proprietary deployment terms or Enterprise Edition capabilities.',
    cta: 'View on GitHub',
    cardTitle: 'Evaluation path',
    steps: [
      'Inspect the Rust runtime, PostgreSQL 18 schema and test suite on GitHub.',
      'Run the provider-free PagerDuty walkthrough locally under GNU AGPLv3 before wiring real credentials.',
      'Reach out on GitHub if your organization needs a commercial or Enterprise Edition license.',
    ],
    verifyLabel: 'Provider-free local walkthrough',
    verifyCmd: 'make frontend-install && make qualify-pagerduty CONFIRM=reset',
  },
  faq: {
    kicker: 'FAQ',
    title: 'Questions operators ask first.',
    lede: 'Deployment footprint, data custody, deterministic fallbacks, external agent governance, and localization.',
    securityLink: 'Read security posture',
    movingOffN8nLink: 'Moving off n8n 1.x',
    items: [
      {
        q: 'Do I need Kubernetes?',
        a: 'No. One executable serves the API, the web app, the workers and the maintenance loops. It needs PostgreSQL 18 and, in production, a Supabase Auth project for sign-in; WorkOS SSO is optional and does not replace it. A container image build is part of every release.',
      },
      {
        q: 'Where does my data live?',
        a: 'Workflow state and evidence live in your PostgreSQL, along with member emails and roles. Email and password accounts live in your Supabase Auth project. Configured integrations and AI providers receive the data needed for their calls. Credentials are encrypted at rest and withheld from lists, logs and error payloads; authorized provider calls use them.',
      },
      {
        q: 'How does Janusly govern external agents like Claude Code, Codex, or Cursor?',
        a: 'External agents connect over Remote MCP with OAuth or scoped tokens limited to the capabilities you grant. Outbound writes stay blocked unless server, organization, and agent write keys are all enabled, high-risk tools wait in the Home decision inbox, and draft publishes go through a qualified publish request.',
      },
      {
        q: 'What happens when the AI provider is down or over budget?',
        a: 'AI calls return a deterministic fallback envelope when unavailable or over budget. A fallback is not proof that the business objective was met: configured outcome checks can still reject it or quarantine downstream work.',
      },
      {
        q: 'Can it use my existing tools and MCP servers?',
        a: 'Yes. Janusly is an outbound MCP client for your tools and a Remote MCP server that exposes your workflows, qualifications, and recovery actions to the agents you already run.',
      },
      {
        q: 'Is it available in Spanish and dark mode?',
        a: 'Yes. Both the product console and this site ship in English and Spanish with full light and dark theme parity.',
      },
    ],
  },
  waitlist: {
    kicker: 'v0.1 release waitlist',
    title: 'Get notified when Janusly v0.1 ships.',
    body: 'One email when the first self-hostable Rust binary and Docker image under AGPLv3 are ready to evaluate locally.',
    emailLabel: 'Email address',
    emailPlaceholder: 'you@company.com',
    crossPromo: 'Also notify me when new apps launch',
    privacy: 'We use your email only for Janusly updates, and new-app news if you tick the box. Every email has an unsubscribe link.',
    submit: 'Join waitlist',
    submitting: 'Joining…',
    invalidEmail: 'Enter a valid email address.',
    challengePending: 'Complete the verification check to continue.',
    challengeError: 'Verification could not load. Reload and try again, or follow releases via RSS.',
    unavailablePrefix: 'Email signup is not active on this build. Follow releases via ',
    unavailableLink: 'RSS',
    unavailableSuffix: '.',
    success: 'You are on the list. Check your inbox to confirm your email.',
    errorGeneric: 'Could not complete signup right now. Try again shortly.',
  },
  finalCta: {
    title: 'Start with one workflow you can verify.',
    body: 'Review the provider-free walkthrough and its evidence limits before authorizing actions against a real service.',
  },
  footer: {
    navAria: 'Footer navigation',
    rights: '© 2026 Janusly · janusly.app',
    movingOffN8n: 'Moving off n8n 1.x',
    docs: 'Docs',
    github: 'GitHub',
    security: 'Security',
    contact: 'Contact',
    rss: 'RSS',
  },
  movingOffN8n: {
    meta: {
      title: 'Moving off n8n 1.x — Janusly',
      description:
        'A factual self-hosted evaluation and migration checklist for teams planning ahead of the January 31, 2027 n8n 1.x end-of-life.',
    },
    kicker: 'Self-hosted migration guide',
    title: 'Moving off n8n 1.x before January 31, 2027.',
    lede:
      'n8n 1.x reaches end-of-life on January 31, 2027. If you are reviewing self-hosted options before migrating across major versions, here is what Janusly matches, what it changes, and what it does not offer today.',
    checkedNote: 'Checked on December 21, 2026 against n8n release documentation and Janusly main.',
    primaryCta: 'Evaluate locally',
    secondaryCta: 'View repository',
    timeline: {
      kicker: 'What is changing in n8n',
      title: 'Key dates and upgrade path.',
      items: [
        {
          date: 'January 31, 2027',
          heading: 'n8n 1.x end-of-life',
          body: 'n8n 1.x stops receiving updates after January 31, 2027.',
        },
        {
          date: '1.x -> 2.x -> 3.x',
          heading: 'Two-step path to 3.x',
          body: 'There is no direct 1.x to 3.x upgrade; instances must upgrade through 2.x first. n8n 2.x receives security and critical fixes through at least December 1, 2027.',
        },
        {
          date: 'n8n 3.x',
          heading: 'One-way upgrade, Docker-based self-hosting',
          body: 'Upgrading to n8n 3.x is one-way, and self-hosted deployments are Docker-based (npm/npx installation was removed; Helm chart 2.0 supports Kubernetes).',
        },
      ],
      sourcesLabel: 'Official references:',
      sources: [
        { label: 'n8n v3 stable release announcement', href: 'https://blog.n8n.io/n8n-v3-is-here/' },
        { label: 'n8n 2.0 breaking changes', href: 'https://docs.n8n.io/2-0-breaking-changes/' },
        { label: 'n8n release notes', href: 'https://docs.n8n.io/release-notes/' },
        { label: 'n8n self-hosting docs', href: 'https://docs.n8n.io/hosting/' },
      ],
    },
    comparison: {
      kicker: 'Self-hosted comparison',
      title: 'How Janusly differs operationally.',
      headers: {
        area: 'Area',
        n8n: 'n8n 3.x (self-hosted)',
        janusly: 'Janusly',
      },
      rows: [
        {
          area: 'Deployment footprint',
          n8n: 'Docker-based deployment (npm/npx removed; Helm chart 2.0 for Kubernetes).',
          janusly: 'One Rust executable or Docker image serving API, React console, workers, and maintenance loops. Production sign-in needs Supabase Auth.',
        },
        {
          area: 'Durable queue & state',
          n8n: 'Database plus Redis queue mode for multi-worker scaling.',
          janusly: 'PostgreSQL 18 only: durable step queue with LISTEN/NOTIFY wake-ups and polling fallback.',
        },
        {
          area: 'External coding agents',
          n8n: 'Workflow-level MCP nodes and triggers.',
          janusly: 'Remote MCP + OAuth, live --gate hooks, three-key write governance, and second-person Publish Requests.',
        },
        {
          area: 'Failure recovery',
          n8n: 'Execution history and per-execution retry.',
          janusly: 'Root-cause failure clustering, single or cluster replay, and Recovery Lab dry runs with external writes off.',
        },
        {
          area: 'Observability',
          n8n: 'Metrics endpoint and external telemetry setup.',
          janusly: 'Prometheus metrics on a loopback internal listener and structured JSON logs, built in.',
        },
      ],
    },
    checklist: {
      kicker: 'Migration checklist',
      title: 'Map existing workflows to Janusly primitives.',
      lede: 'Every identifier below is verified against the Rust runtime.',
      groups: [
        {
          title: 'Triggers',
          kind: 'executors',
          body: 'Replace webhook, cron, email, file, PagerDuty, or MCP event triggers with native Janusly trigger nodes.',
          primitives: [
            'webhook_received',
            'schedule',
            'pagerduty_incident',
            'email_received',
            'file_dropped',
            'mcp_server_event',
          ],
        },
        {
          title: 'Flow, approval & AI nodes',
          kind: 'executors',
          body: 'Rebuild branching, looping, HTTP calls, human pauses, and LLM or MCP calls using built-in node executors.',
          primitives: [
            'http',
            'condition',
            'transform',
            'loop',
            'parallel_fork',
            'join',
            'approval',
            'human_form',
            'wait_until',
            'ai',
            'agent',
            'multi_agent',
            'mcp_tool',
          ],
        },
        {
          title: 'Built-in tool integrations',
          kind: 'tools',
          body: 'Common messaging, GitHub, SQL, PDF, spreadsheet, and webhook actions run through the tool node.',
          primitives: [
            'email.send',
            'slack.post',
            'github.create_issue',
            'github.list_issues',
            'github.create_comment',
            'db.query.read',
            'db.query.write',
            'db.query.transaction',
            'pdf.generate',
            'sheet.append',
            'webhook.send',
          ],
        },
      ],
      credentialsTitle: 'Credentials & secrets',
      credentialsBody:
        'Move API tokens and database credentials into Janusly’s organization-scoped encrypted vault or an operator-controlled environment allowlist. Credential values are excluded from lists, logs, audit rows, and error payloads.',
    },
    gaps: {
      kicker: 'Honest boundaries',
      title: 'What Janusly does not offer today.',
      items: [
        {
          title: 'No 400+ turnkey SaaS connector catalog',
          body: 'Janusly ships a focused set of built-in tools. Services outside that set connect through the http node (with SSRF and DNS pinning) or an outbound mcp_tool server.',
        },
        {
          title: 'No arbitrary JS or Python code node',
          body: 'Workflows do not execute free-form JavaScript or Python scripts inside a node. Conditional routing and payload shaping use Janusly’s bounded grammar in condition and transform nodes.',
        },
        {
          title: 'No automatic n8n JSON importer',
          body: 'There is no one-click importer for exported n8n workflow JSON files. Teams migrate workflow by workflow using the checklist above, AI Studio, or Remote MCP drafts.',
        },
      ],
    },
    next: {
      title: 'Verify Janusly locally before moving a production flow.',
      body: 'Start with the provider-free PagerDuty walkthrough under AGPLv3, then port one low-risk workflow and run it in Recovery Lab with writes off.',
      backHome: 'Back to overview',
    },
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
