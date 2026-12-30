# Model Context Protocol

Janusly supports both sides of MCP:

1. workflows can consume external MCP tools through `rust/crates/janusly-server/src/mcp_client.rs`;
2. external agents can inspect and operate Janusly through
   `rust/crates/janusly-core/src/mcp_protocol.rs` and
   `rust/crates/janusly-server/src/routes/mcp_http.rs` (backed by
   `rust/crates/janusly-db/src/mcp_server.rs`).

## Client transports

Connections may use `stdio`, Streamable HTTP, or SSE. Network transports pass
through the outbound HTTP policy, including URL validation, redirect checks,
DNS pinning, byte limits, and timeouts. Stdio connections enforce command and
environment allowlists, bounded lifetime, bounded stderr, and platform resource
limits.

Write-capable external tools require both process consent
(`JANUSLY_MCP_CLIENT_WRITES_ENABLED`) and tenant consent
(`mcp.clientWriteConsent`). Validation runs suppress write effects.

Tenant administrators can separately expose an enabled connection and selected
enabled descriptors to AI authoring. Janusly appends only those exact tools to
workflow generation as a bounded, untrusted-data catalog with write posture and
a minimal top-level input schema. This opt-in affects authoring awareness only;
it never bypasses execution consent, rate limits, schema validation, SSRF
controls, or write suppression.

## Server posture

The server publishes a deterministic catalog of inspect, AI, and write tools.
Descriptors include input validation, an output schema for the top level of
each structured result, truthful read-only/destructive annotations, and static
write capability. Every call is
permission-checked, rate-limited and audited. `JANUSLY_MCP_PERMISSIONS` is the
explicit service-account ceiling; when omitted it grants only
`workflows.read`, `runs.read`, `dlq.read`, and `recovery.read`. Write dispatch
also requires `JANUSLY_MCP_WRITES_ENABLED=true` plus tenant
`mcp.writeConsent=true`.

The server uses durable Janusly run IDs for asynchronous work. It does not keep
a second task database and never exposes secrets, identity configuration, or
unscoped tenant administration.

The read-only `workflows.assure` tool projects the latest version's Intent,
Recovery, and Qualification contract evidence plus deterministic validation and
readiness status. The projection is bounded and excludes the workflow DAG,
configs, credentials, templates, and fixture contents.

`operations.brief` is the same deterministic top-three read model used by Home.
It accepts any contributing read scope (`recovery.read`, `runs.read`, or
`dlq.read`) and filters each source independently, so a narrow service account
does not need unrelated recovery visibility. Ranking, targets and evidence stay
shared, while `allowedActions` is projected onto the actual MCP catalog: it
never advertises the UI-only candidate or approval endpoints, and a diagnosed
case remains actionable through the composite `recovery.cases.diagnose` tool.
`catalog.describe` and `workflows.validate` let an agent discover step types,
tools and credential names and check a draft without saving it.
`workflows.propose` performs exact CapabilityCatalog binding without saving a
workflow, and returns the bound draft only when `includeDocument` is true.
`runs.start` runs a saved `workflowId` at its latest version and accepts an
`idempotencyKey` for safe retries. `workflows.get` and `runs.output` read a saved
document and a run's outputs with secret-shaped literals removed;
`workflows.rollback`, `workflows.pause`, `workflows.resume`,
`workflows.deactivate`, `workflows.reactivate` and `runs.cancel` complete the
lifecycle under write consent. A pause keeps the workflow's schedules and
rollout; deactivate moves it to the trash. Only a person can lift a
circuit-breaker pause, so `workflows.resume` refuses one with
`permission_denied`. Semantic recovery is exposed as bounded
inspect/diagnose/validate/apply tools; apply requires a separately created,
unexpired human approval and the immutable candidate's additional permissions.
Diagnose is deterministic without a provider and can use bounded AI enrichment
only when the explicit MCP permission ceiling includes `ai.write`; candidate
authority remains deterministic. MCP never exposes an approval tool, provider
diagnosis prose, stable evidence identifiers, or active approval grants.

## Remote MCP, OAuth, and Hooks Bridge

When `JANUSLY_MCP_HTTP_ENABLED=true`, the main `janusly` executable also serves
the remote Agent Platform surfaces over HTTP:

- `POST /mcp`: Streamable HTTP MCP authenticated with scoped Agent Client
  tokens (`jly_agent_*`) or OAuth 2.1 + PKCE grants approved on `/oauth/consent`.
  Set `JANUSLY_WEB_BASE_URL` to enable OAuth discovery (`/.well-known/oauth-*`)
  and `JANUSLY_OAUTH_ALLOWED_REDIRECT_HOSTS` to restrict non-loopback OAuth
  redirect hosts in production. Configure local clients without writing literal
  tokens to disk using:

```bash
janusly mcp install --target claude-code,cursor,codex --url https://janusly.example.com
```

  Pass `--dry-run` to preview the Janusly entry without writing files,
  `--scope user` for user-level configuration (Codex writes
  `$CODEX_HOME/config.toml`, default `~/.codex`; Claude Code prints the official
  `claude mcp add --scope user` command rather than mutating `~/.claude.json`),
  or `--oauth` for `claude-code` and `codex` (then run `codex mcp login janusly`
  for Codex). Claude Code and Codex read the token from `JANUSLY_MCP_TOKEN`, an
  agent client separate from the hooks' report-only `JANUSLY_AGENT_TOKEN`.
  Cursor defaults to `${env:JANUSLY_MCP_AUTH}` to avoid macOS/Linux
  expansion issues with `_TOKEN`/`_KEY`/`_SECRET` suffixes; on macOS GUI apps,
  expose it via `launchctl setenv JANUSLY_MCP_AUTH "$JANUSLY_MCP_TOKEN"` or
  launch Cursor from your shell.
- `POST /agent-sessions/events` and `/agent-sessions/gates/*`: HMAC-signed
  hooks bridge for **Claude Code**, **Codex**, and **Cursor**. Print ready-to-use
  client configuration with:

```bash
janusly hook config claude-code
janusly hook config codex
janusly hook config cursor
```

Pass `--gate` to fail closed on gated tools until an operator approves or denies
the tool call from the Home decision inbox. For **Claude Code**, `--gate` sets
`"onFailure": "block"` on `PreToolUse` (requires Claude Code `>= 2.1.295`) and
exits with code `2` on an internal panic so tool execution is blocked rather
than allowed silently. Older versions ignore the field, so a hook that cannot
start or times out lets the call through. Run `janusly hook doctor` to verify
server connectivity and flag settings files (the current directory's and
repository root's `.claude/`, and `CLAUDE_CONFIG_DIR` or `~/.claude`) whose
`--gate` entry is missing `"onFailure": "block"`, or that cannot be parsed
(managed or plugin-supplied hooks are not inspected). Warnings leave the exit
code at 0; `janusly hook doctor --strict` exits 1 on any warning, for use in
scripts and CI. **Codex** defaults to
fail-open (`onFailure: "continue"`) on hook infrastructure failures and has no
`ask` decision. Codex CLI `>= 0.173.0` supports `"onFailure": "block"`, but
`janusly hook config codex --gate` does not set it.

- **Observed sessions to drafts & publish gates**: `sessions.to_draft` (and
  `POST /v1/agent-sessions/{id}/draft`) converts verified Janusly MCP tool calls
  into a workflow draft without leaking private session paths or prompts. Agent
  proposals submitted through MCP publish tools enter **Publish Requests**
  (`/v1/publish-requests`, approved or rejected via
  `POST /v1/publish-requests/{id}/approve` or `/reject`) where a second person
  inspects outbound hosts, credential names, diffs, and qualification receipts
  before releasing to production.

See [MCP client architecture](architecture/mcp-client.md),
[MCP server architecture](architecture/mcp-server.md), and
[agent platform architecture](architecture/agent-platform.md).
