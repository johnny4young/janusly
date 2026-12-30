# Integrations

Integration tools are registered in `rust/crates/janusly-core/src/tools.rs`
(with input validation in `rust/crates/janusly-core/src/tool_validation.rs`)
with input/output schemas, static write capability, and bounded execution.
Workflow dispatch goes through `rust/crates/janusly-server/src/integration_tools.rs`,
`rust/crates/janusly-server/src/extended_tools.rs`, and
`rust/crates/janusly-server/src/dag_engine.rs`.

External database tools receive one runtime-owned pool budget through their
engine dependencies. API and MCP construct it with the validated boot-time
limit and close it after producers stop; neither a registry nor an engine
creates a hidden global cache. Leases span the entire operation and transaction
rollback, retired pools retain their capacity until drained, and shutdown never
closes another runtime's pools. See [configuration](../configuration.md#external-database-tool-pool-budget).

Credentials are organization-scoped. Managed values are envelope-encrypted in
PostgreSQL with an external root key. Environment-backed references are limited
by reserved namespaces and an operator allowlist. API payloads never return
credential values or reference names.

Credential health and workflow readiness are conservative authority surfaces:
they share the MCP environment-reference parser with discovery and execution,
and fail rather than present an empty healthy projection when their
tenant-scoped persistence reads are unavailable. A malformed MCP reference row
is unhealthy and cannot authorize an execution. Last use and last error come
from integration tool calls and from HTTP node `auth` resolutions (`http.auth`
usage events). HTTP node `auth` resolutions are rate-limited per
`(org, credentialName)` in bucket `http.auth.<credentialName>` over a 1-minute
window using `http.rateLimitPerMin` (env fallback
`JANUSLY_HTTP_RATE_LIMIT_PER_MIN`, default `600`, range `1..60000`). Exceeding
the limit fails the step before outbound egress with `HTTP_AUTH_RATE_LIMITED`
(`statusCode: 429`), records `ok: false` in `http.auth` credential health, and
lets nodes with `retryOn` matching `429` or `HTTP_AUTH_RATE_LIMITED` retry
after at least the limiter's `retryAfterSec`; high-volume `for_each` HTTP loops
sharing one credential should declare a retry policy or raise
`http.rateLimitPerMin`.

All outbound HTTP uses the shared policy: scheme and target validation, DNS
pinning, redirect revalidation, timeout, and response byte limits. Opening a
connection may take 90% of the time that is left. If it never opens, nothing was
sent, so a write step may be retried unless an earlier redirect hop was. Streamed
responses must be consumed inside the same executor invocation.
Tenant defaults and per-node overrides share one strict integer grammar and
retain process ceilings of 600,000 ms, 64 MiB, and 20 redirects; malformed or
larger values fail before DNS/provider egress instead of overflowing an integer
or silently weakening the bound. HTTP header maps must retain string values,
and the body mode is the closed `buffer|stream` enum.
The same tenant-resolved bounds apply when an agent invokes `http.request`;
agent execution is not a path around organization timeout, byte, redirect, or
preview policy. Agent HTTP targets must also be exact literal URLs authored in
that node. A context-, input-, secret-, or environment-templated URL is not
delegable to a planner; use an explicit HTTP/tool node for that request.

Local provider simulators require the double opt-in
`JANUSLY_LOCAL_STACK=true` and
`JANUSLY_LOCAL_INTEGRATION_SIMULATOR=true`; either flag alone cannot redirect
provider traffic, and production configuration refuses both gates. Completion
simulation additionally requires `anthropic` in
`JANUSLY_LLM_SIMULATED_PROVIDERS` and a valid non-Anthropic HTTP(S)
`JANUSLY_LLM_SIMULATOR_BASE_URL`. Janusly replaces any live Anthropic key with
a fixed non-secret simulator credential before constructing that client; an
invalid fully requested binding degrades to the provider-free path.

Mail, object storage, Slack, GitHub, PagerDuty, webhooks, and external runtime
projections preserve idempotency and audit boundaries. Validation replay skips
write effects.

`email.send` supports Resend, SendGrid, Cloudflare Email Service
(`https://api.cloudflare.com/client/v4/accounts/{accountId}/email/sending/send`),
and the explicit local simulator. Provider tokens resolve tenant-scoped from the
credential vault (`email.credential` or step `credential` of kind
`resend_api_key`, `sendgrid_api_key`, or `cloudflare_email_token`), falling back
to operator environment variables only when no vault credential is named.

GitHub built-in tools share the `github_token` credential kind, the `github`
per-org rate limit, and pinned `api.github.com` egress: read-side
`github.list_pull_requests`, `github.get_pull_request`, `github.list_issues`,
and `github.list_commits`, plus write-side `github.create_issue`,
`github.create_comment`, and `github.add_labels`. List reads accept
`perPage` (1–100, default 30) and `page` (1–1000), read up to 8 MiB per page,
and return `page`, `perPage`, `scanned` (items GitHub returned) and `hasMore`
(`scanned == perPage`) next to `count` and `items`. `github.list_issues` drops
pull requests from the page, so its `count` can be below `perPage`; page on
`hasMore`, not on `count`. Comment bodies follow GitHub's 65,536-character
limit, and a rejected call reports GitHub's own `message`.

PagerDuty uses a signed V3 trigger and one fixed assurance ladder: read the
authoritative incident, capture current action time, evaluate assignment plus
service/urgency/time policy, then conditionally acknowledge and snooze, re-read
authoritative state, and match the receipt's exact incident identity,
acknowledged status, and pending unacknowledge deadline before recording bounded
verification evidence. A qualified V2 semantic detector observes a recovery
case when the provider accepted the requests but the incident does not verify
as acknowledged; post-effect detection cannot claim a pre-effect quarantine
guarantee.
Only the engine-owned V3 event allowlist `incident.triggered`,
`incident.reassigned`, `incident.escalated`, and `incident.reopened` may reach
the action policy. A workflow may narrow that set, but it cannot authorize an
unknown present or future `incident.*` event by editing configuration.
The authoritative incident itself must still be in `triggered` state.
`acknowledged` and `resolved` are explicit no-action outcomes, so a second
provider event cannot re-acknowledge an incident or extend an existing snooze.
The pure policy can act either inside or outside configured daily windows and
can additionally enforce an RFC3339 `[activeFrom, activeUntil)` campaign of at
most 31 local calendar days. Event, receipt, and actual evaluation/action
timestamps must all match, with valid chronology. A requested approval has a
bounded fail-closed deadline and, after approval, re-reads the incident,
refreshes the clock, and re-evaluates the complete policy before either write;
a changed assignment, state, campaign, or time window records no-action
evidence instead of consuming stale authority.
Invalid zones, windows, activation bounds, snooze duration, filters, timestamp
chronology, missing user identity, or malformed incident data fail closed and
never authorize a mutation. The policy always requires an explicit current
`evaluatedAt` produced immediately before the decision; it never substitutes
the provider receipt time, so a delayed queue or replay cannot reuse stale
time-window authority. Workflow proposals reference exact
`pagerduty_api_token` and `pagerduty_webhook_secret` catalog credentials; they
do not invent default tenant identities. Credential expiry is rechecked at the
runtime egress gate on every provider call, so a workflow saved while a token
was valid cannot keep using it after expiration. Signed delivery IDs map to
stable, tenant-scoped trigger IDs so retries keep one rollout assignment. A
rollout or concurrent save must retain the exact verified logical webhook
credential name;
matching only the workflow/node ID never transfers trigger authority to a
different version. If a process stops after persisting the trigger event but
before claiming its run, a retry reloads the event's captured payload, workflow
version, node, rollout metadata, and logical webhook credential binding rather
than executing today's latest snapshot. That binding is the tenant-scoped
credential kind and name, not frozen secret material: rotating it immediately
revokes the prior secret version, and an accepted-event retry must verify with
the binding's current live, non-expired secret. A differently named credential
still cannot inherit the event. Before authenticating such a retry, the
handler may extract only the bounded provider event ID from the untrusted body;
that value can select only the tenant/workflow/node-scoped dedupe row and never
enters policy, audit, persistence, or run input until the captured credential
verifies the raw body. Revoked or expired webhook secrets are never valid,
including for retries. Every pre-authentication rejection (missing, duplicate,
or malformed `X-PagerDuty-Signature` header, unknown or tombstoned workflow,
unknown node, invalid trigger config, expired/missing credential, invalid
signature, or rollout `noMatch`) returns the same opaque `403` response;
workflow, current-snapshot, credential-store, root-key, or decryption
availability failures return an opaque retryable `500` instead of masquerading
as permanent provider errors. Malformed JSON payloads return `400` only after
cryptographic signature verification succeeds.
An already accepted event may still use its captured immutable version when
only the mutable latest snapshot is unavailable. The accepted event's
storm-limit counter increment and
durable rate-admission marker commit in one PostgreSQL transaction, so a crash before
`StartRun` cannot make the same delivery consume the fixed-window budget twice.
Ordinary limiter store failures retain the platform's fail-open availability
posture, but an unobservable commit result fails that attempt closed: the
transaction may already have persisted `skipped`, so only a later retry may
re-read the durable row and continue or return the settled duplicate result.
PagerDuty API calls do not follow redirects, so bearer
tokens and PUT/POST bodies are never replayed away from the explicitly
configured regional provider endpoint.
Credentialed provider operations share one call seam in
`rust/crates/janusly-server/src/integration_tools.rs`: the
provider supplies the request it needs and the receipt check that proves the
provider did what was asked (PagerDuty's read must return the same incident,
its acknowledge must come back acknowledged, its snooze must carry the exact
pending unacknowledge deadline), while the seam owns rate-limit resolution — a
per-node override may lower the tenant ceiling, never raise it — the
credential gate, usage recording and the failure envelope. Every provider
therefore reports the same `ok`, `statusCode` and `latencyMs` shape, and a new
provider adds request and receipt code, not gating or recording code.
An unsuccessful `require_ok` envelope from any write-capable tool is persisted
with `writeSide=true`, even when the provider response is ambiguous. Declared
whole-node retry policies cannot replay that effect automatically; it enters
the ordinary operator-gated dead-letter/recovery path instead.

Structured tools use the same closed input contract during authoring and
execution. JSON transforms accept at most 2 MiB and 64 nesting levels; paths
are bounded exact segments and reject JavaScript prototype keys so their output
is safe to feed back into the web/API contract. Buffered CSV is limited to
2 MiB, 10,000 data rows, 500 columns, and 256 KiB per cell. The streaming CSV
parser enforces the same quote and shape grammar across chunk boundaries and
reports a bounded terminal error instead of returning a partial success.

`csv.parse` and `csv.fetch` split on commas unless `delimiter` is `;`, `|`, a
tab, or the two characters `\t`, which are easier to type. The separator is
never guessed. Without `delimiter`, a header row that reads as one column and
contains `;` or a tab is an error that names the option; `delimiter: ","` reads
such a file as one column. `csv.fetch` also answers `ok: false` when a 2xx file
has data rows and none has the header's number of columns; blank lines alone do
not count. A read step continues after `ok: false` unless it uses `require_ok`
or a later step branches on `result.ok`.

Database tools connect only through an organization-scoped `postgres`
credential. They accept parameterized, single-statement SQL from a closed
`SELECT|INSERT|UPDATE|DELETE` grammar, with contiguous placeholders and bounded
parameters, rows, statement count, and timeout. `db.schema.describe` and
`db.query.read` additionally execute inside a PostgreSQL read-only transaction;
the database, not the lexical classifier, is the final write-prevention
authority. An `INSERT` may use `ON CONFLICT … DO UPDATE` or `DO NOTHING`.
`WITH` is accepted only by `db.query.read`. There, `insert`, `update`, `delete`
and `merge` are refused like the command words below, so `for update` is too.

Database SQL is refused when it contains a comment, a `;` (even in quotes), or a
word from a closed list of commands such as `DROP`, `CALL` or `RELEASE`. Apart
from `;`, quoted text may hold these only in simple statements, and a value may
hold a command word at most on its own. So `'please call back'` is refused, and
`note = 'release'` can pass in one statement and be refused in another that also
passes arguments to a function, casts or joins strings. To avoid depending on
this:

- Pass text as a parameter. These checks never read the value of `$1`.
- Quote a name that has a `$` or a character outside ASCII: `"sys$log"`,
  `"año"`. An upsert is refused when an unquoted `$` does not start a parameter,
  or when the statement has a backslash.
- Avoid names that are command words. They pass only in simple statements, and
  most of them only in quotes (`"show"`).

Pass templates as parameters too, never inside quotes in the SQL. When the step
runs, the checks see the statement after templates are filled in, so a value
with a quote can add rows or its own `ON CONFLICT … DO UPDATE` to an `INSERT`
and overwrite an existing row. Saving a workflow checks the text before that. An
unquoted template makes a statement not simple, so saving can refuse one that
would pass with the value in place.

These checks are not a boundary for code in the customer's database. A function,
operator, implicit cast or trigger that runs text can still build a command from
values that pass them. An operator can do so on any values, also through `in`,
`nullif`, `case` or a join. A session that such code opens itself, for example
with `dblink`, is outside the read-only transaction as well. The database role
of the credential is the real limit, so grant it only what the workflow needs.

External database pools are bounded per organization and process, use one
connection each, and are replaced when the credential fingerprint changes.
Caller leases span connection acquisition through transaction cleanup. Rotation
retires the old pool immediately from new admission; current callers finish on
it, and the last caller closes it outside the cache mutex. Retired pools count
against both physical pool budgets until closed. Same-organization eviction
selects only idle LRU entries; busy capacity returns `db_pool_exhausted`, never
cross-tenant eviction or an unbounded wait. The operation deadline also covers
connection acquisition. Shutdown stops admission and drains all leases after
the supervised workers stop, before runtime database pools close.
Validation mode suppresses every write-capable database operation.

Result values follow the column type (`rust/crates/janusly-server/src/extended_tools.rs`),
also inside arrays: `uuid` is hyphenated, `date` is `YYYY-MM-DD`, `time` and
`interval` use PostgreSQL's default text, and timestamps are RFC 3339, with
`infinity` and `-infinity` as text. Composite column fields may lose their
inner type metadata, so select a date inside `row(...)` as its own column.
Integers above 2^53 round like any other workflow number; select them with
`::text` to keep every digit. A row is keyed by column name, so a result that
repeats a name is refused, before any write commits, and asks for aliases. For
a write, `rowCount` is the number of rows changed, while `rows` and `truncated`
describe the rows returned.

A number is refused, not converted, for a parameter that PostgreSQL reports as
`text`, `varchar`, `char` or `name`, or as an array of them. It reports `text`
both for a text column and for a parameter whose type it could not infer, as in
`$1 < $2` or `doc -> $1`, where a converted number would give a wrong answer.
Pass a string for text or a long identifier, or cast the number: `$1::int` as a
position or index, as in `doc -> $1::int`, `$1::numeric` as any other number, and
`$1::numeric::text` as text. In a transaction, an error in a statement starts
with its position, as in `statements[1]: `.

Custom or opaque PostgreSQL types (such as `citext`, enums, or domains) and
connections configured for text/simple-protocol parameter execution do not
provide full parameter-type inference; in those cases pass JSON text for `json`
or `jsonb` values, or `{"a","b"}` for a PostgreSQL array. Under simple-protocol
text decoding, an infinite `interval`, most intervals under an `intervalstyle`
other than `postgres`, and dates and timestamps under a non-ISO `datestyle`
fail with an error.

Always pass long identifiers as strings, whatever the parameter type or cast. A
number above 2^53 may already be rounded when it reaches the tool, so a `bigint`
or `numeric` parameter, or `$1::numeric::text`, can match or store the wrong
value without an error.

`sheet.append` serializes each tenant/object key with a PostgreSQL advisory
lock held across the bounded object read and atomic replacement. This is the
multi-replica correctness boundary for its read-modify-write CSV format. Explicit
and derived headers are fail-closed. A sheet created from array rows without
`header` has no column names, and a `header` sent later does not add them: array
rows are placed by position, and object rows are refused unless the first row
happens to be a valid header with matching names. String cells that could run as
spreadsheet formulas become literal text. The local object-store provider streams
bounded reads, rejects symlink escapes, and publishes writes by same-directory
atomic rename.

### Stored files and retention

The object store is chosen for the whole process, never per organization. Each
prefix has its own lifetime:

| Prefix | Content | Deleted |
| --- | --- | --- |
| `orgs/<org>/email/` | Attachments of inbound email | With the trigger event, under `retention.runsDays` |
| `orgs/<org>/pdf/` | `pdf.generate` output | Once its run, the parent runs and their other children are all gone, under `retention.runsDays` |
| `orgs/<org>/archive/run-events/` | Exported run events | Never by Janusly |
| `orgs/<org>/sheets/` | `sheet.append` files | Never by Janusly; they belong to the organization |

Janusly records each email and PDF file in `stored_objects` before it uploads
the file. Retention deletes the database rows first and then their files, in the
same hourly pass. A file that cannot be deleted keeps its record: the pass is
reported as failed and the file is tried again on a later pass. An attachment
also stays while a validation replay of its event is retained.

A rerun, a replay lab run and a fix validation also keep their source run and its
files, even when they start while retention is running. If the purge came first,
the start is refused as not found.

A copied key does not keep a file: input presets, eval examples, archived events
and pinned draft-test outputs can name a file that retention already deleted.

A bucket lifecycle rule on `email/` and `pdf/` is an optional second line. Make
it longer than the longest `retention.runsDays` in use (at most 730 days). On a
versioned bucket a delete only hides the file, so also expire noncurrent
versions. Never apply such a rule to `archive/`.

**Changing the store.** Files are deleted only from the store that holds them.
After the provider, bucket, endpoint or directory changes, files of purged runs
stay in the old store and the pass logs one warning with their number. If you
move the files, update `provider` and `location` in `stored_objects` together.
The warning names the active location: `<absolute directory>#<identity>` for
`local`, `<endpoint host and port>/<bucket>` for a custom S3 endpoint, and
`amazonaws.com/<bucket>` for AWS.

**Local folder.** The first email attachment or PDF creates the folder and its
identity, the `.janusly-store-id` file. A missing file counts as deleted only in
the folder with the identity it was recorded under. While the folder or its
identity is missing, for example because a volume is not mounted, a pass with
files to delete there is reported as failed. If a later upload has created the
folder again, it is another store: the pass logs the warning above and keeps the
records until the volume is back. Two instances with the same path on separate
disks are two stores as well.

An empty or damaged identity file is never replaced. Restore the identity from
the text after `#` in `stored_objects.location` for that folder. If no record
names the folder, delete the identity file and the next upload creates one.

**Unusable store.** While the identity file is empty or damaged, the folder or
that file cannot be created or read, or the S3 endpoint is invalid (for example
`minio:9000`, without `http://`), no file can be recorded. An email with an
attachment is refused with a 500 so that the relay sends it again, a PDF step
reports that its file was not stored, and the log names the cause.

**Files older than the database.** A new database has no record of the files
that an earlier one stored. Delete the objects under `orgs/*/email/` and
`orgs/*/pdf/` whose modification time is before the new database was created, in
the bucket or in the local directory. Leave `archive/`, `sheets/` and
`.janusly-store-id`.

## Extensible signed inbound webhooks

`POST /webhooks/inbound/{provider}/{workflowId}/{nodeId}` is the public
signature-authorized trigger route for `webhook_received` nodes configured with
a signed `provider` (`github` or `generic_hmac`) and a tenant-scoped
`webhookCredential`. Adapters live in `rust/crates/janusly-core/src/trigger_ingest.rs`
and `rust/crates/janusly-server/src/routes/trigger_ingest.rs` and share the
same security invariants as PagerDuty callbacks: raw request bodies are bounded
and cryptographically verified against the tenant's live non-expired vault
credential (`github_webhook_secret` for `github`, `webhook_secret` for
`generic_hmac`) before JSON parsing; retries preserve the accepted delivery's
logical credential binding; optional `allowedEvents` filters match exact event
types or base prefixes while returning `200 {"ok":true,"ignored":true}` for
non-matching or default-ignored events (such as GitHub `ping`); and only
bounded, non-secret projections enter `trigger_events`.

Event identity and type come only from signed material, so a captured request
replayed with fresh headers dedupes to the first delivery:

- `github`: the body must carry `X-Hub-Signature-256: sha256=<hex>` (HMAC of
  the raw body). The event id is the SHA-256 of that body; `X-GitHub-Delivery`
  is kept as informational `deliveryId`. Known events (`push`, `pull_request`,
  `issues`, `issue_comment`, `release`, ...) must carry their body object, so
  an unsigned `X-GitHub-Event` cannot relabel a body.
- `generic_hmac`: send `X-Janusly-Signature: t=<unix>,v1=<hex>` where `v1` is
  the HMAC-SHA256 of `<t>.<raw body>` (300 s tolerance), or the untimed
  `X-Signature-256: sha256=<hex>` over the raw body. The event id is the body's
  top-level `id` (string or number) or, without one, a hash of `t` and the
  body; the event type is the body's top-level `type` (default `webhook`).
  `X-Event-Id` and `X-Event-Type` headers are ignored.

A request without a single well-formed signature header is refused with `403`
before reading the body or touching PostgreSQL (both `/webhooks/inbound/*` and
`/webhooks/pagerduty/*` precheck signature headers first). Every
pre-authentication rejection (unknown provider, failed precheck, unknown or
tombstoned workflow, unknown node, invalid trigger config, missing or expired
credential, invalid signature, or rollout `noMatch`) returns the exact same
opaque `403` response so callers cannot probe trigger existence or
configuration; detailed `reason` diagnostics are emitted only to server
`tracing::warn!` logs, with caller-supplied path values truncated and without secret
material, signature headers, or raw bodies. A damaged captured snapshot for an
already accepted event is an integrity failure and stays a retryable `500`.
Both handlers enforce the 2 MiB body cap before the database lookup so
`413` responses cannot act as a workflow-existence oracle. The app has no
in-process limit on these unauthenticated reads, so production deployments must
put edge rate limiting (per `IP + path`, plus a `<= 2 MiB` body cap) in front of
`/webhooks/inbound/*` and `/webhooks/pagerduty/*`. Rejections decided before any
database lookup log at Debug; later ones log at Warn. Response timing still
differs between a nonexistent workflow and a signature HMAC check. `allowedEvents` is evaluated
on the version that serves the delivery, so during a rollout each variant
applies its own filter.

### Resource-scoped trigger deduplication and validation replay

Any trigger node (`webhook_received`, `email_received`, `file_dropped`,
`mcp_server_event`, or `pagerduty_incident`) may declare optional
`dedupeKeyExpr` (a bounded `{{...}}` template or dotted path without `secret.*`
or `env.*` references or sensitive keys) and optional `dedupeWindowSeconds` (`1..2592000`,
default `3600`; rejected when `dedupeKeyExpr` is absent). Strictly after
signature verification and event projection, Janusly evaluates `dedupeKeyExpr`
against the projected payload, hashes `(orgID, workflowID, nodeID, key)`, and
atomically claims a window slot in `trigger_resource_dedupes` on the database
clock. A template whose reference is missing, null or not a scalar claims
nothing. The claim runs before buffer-on-pause, so a paused workflow parks one
event per resource. A later delivery takes the slot over when the window
expired, when the owning run failed, was cancelled or timed out, or when the
owning delivery failed to start; the retention sweep removes expired slots.
The run never renders `trigger.*` references in the trigger node's config.
Active collisions skip starting a duplicate run, record a `trigger.deduplicated` audit row with only the hashed key and
non-secret metadata, and return `200 {"ok":true,"deduplicated":true,"triggerEventId":...,"existingRunId":...}`.

Operators with `runs.read` can inspect recent tenant-scoped events via
`GET /v1/workflows/{id}/trigger-events` (returning secret-redacted bounded
payload previews); with `runs.start` they can replay any persisted event via
`POST /v1/workflows/{id}/replay-event` with an optional draft `workflow`
document (or the workflow's latest saved version). A replay is a draft test
started through the shared run-start service, so it keeps every start gate,
including `runs.requireSavedWorkflow`. Replays execute strictly in
validation mode (`replayMode = "validation"`), suppressing all write effects,
leave the source `trigger_events` row untouched, and record
`workflow.trigger_event.replayed` in the audit trail. Both whoever sent
the event and whoever replays it count as requesters of the replay's approvals.

## Signed Slack interactive decisions and approval nudges

`POST /webhooks/slack/interactions/{id}` verifies Slack's `v0` HMAC over the
exact raw body, checks the configured team and Slack-to-Janusly member mapping,
authorizes the mapped member through `auth.ModeSupabase` with the surface's
required permission, and records durable replay receipts:

- Recovery items (`recovery.write`): `janusly_recovery_acknowledge`,
  `janusly_recovery_assign_to_me`, `janusly_recovery_open`.
- Workflow `approval` nodes: `janusly_node_approval_approve` (`runs.start`) and
  `janusly_node_approval_reject` (`runs.cancel`, `<runId>:<nodeId>`). Reject cancels
  the run only while that node still waits on the approval, and both fail closed on
  non-`approval` waits such as `human_form`.
- Tool approvals (`runs.start`): `janusly_tool_approval_approve` and
  `janusly_tool_approval_deny` (`<approvalId>:<paramsDigest>`), sharing the same
  parameter-digest binding and `approvals.requireSecondPerson` check as the web API.
- Agent session gates (`agents.write`): `janusly_agent_gate_approve` and
  `janusly_agent_gate_deny` (`<gateId>`), enforcing `agents.publishRequiresSecondPerson`
  and notifying waiting long-pollers via `pg_notify`.
- Publish requests (`workflows.write`): `janusly_publish_request_approve` and
  `janusly_publish_request_reject` (`<publishRequestId>`), sharing the workflow
  advisory lock, qualification freshness check, and second-person policy.

Alert policies with a `slack` channel naming a non-expired `slack_webhook` vault
credential (`params.credential`) deliver Block Kit cards carrying interactive
buttons for `approval.stalled`, `tool_approval.requested`, `agent_gate.opened`,
`publish_request.created`, and recovery triggers. An `agent_gate.opened` card
mentions the gate's assignee when the enabled Slack connections map that member
to exactly one Slack id. Otherwise it only says that the gate has an assignee and
that Janusly shows who: a channel can hold people who may not read the member
list. The mention reaches the assignee only if the webhook posts to the workspace
of that connection. The Slack id is added to the card alone, never to the stored
alert or other channels.
`approval` nodes also accept
optional `nudgeEveryMs` and `maxNudges` (1–20, default 3) to schedule bounded
`approval_nudge` wakeups that emit `approval.nudged` events and dispatch
`approval.stalled` alerts before falling through to the approval deadline.
Saving, publishing, and their previews (validation, readiness, MCP assurance,
draft and suggested-fix replays) reject `nudgeEveryMs` below 60000; stored
versions with a shorter interval still start, trigger, and replay, and remind
every 60000 ms. A
policy's `stalledMinutes` still applies: a nudge pages only once the approval has
waited that long.

Alert policies accept only what can alert:

- **Triggers** (`ALERT_TRIGGERS` in `rust/crates/janusly-core/src/alerts_core.rs`):
  the ones production code dispatches, namely the four above plus
  `dlq.entry_created`, `recovery_item.created`, and
  `workflow.circuit_breaker_tripped`, matching `dispatch_alert` in
  `rust/crates/janusly-server/src/alerts.rs`. Two limits: `recovery_item.created` fires when a dead
  letter is replayed, not when its recovery item opens, and always with severity
  `p3`, so a `severities` filter without `p3` never matches; `agent_gate.opened`
  carries no workflow, so a `workflowIds` filter on it never matches.
- **Destinations:** `slack` with `params.credential` and `webhook` with
  `params.url`, an absolute HTTP(S) URL with a host and a port from 1 to 65535 if
  it names one, and without user info or a fragment. Alerts do not resolve
  templates: `{{...}}` is sent as literal text in the path or query and refused in
  the host or port. Anything else is a 422 `alert_policy_invalid`. Delivery uses
  the same check, so a saved URL that fails it never reads `delivery_unreachable`.
  Addresses are checked only on delivery: a private one is accepted here and
  blocked there unless private targets are allowed.
- **Saved policies** with a retired trigger, or with no channel that can
  deliver, stay listed with `supported: false`. The console can disable and
  delete them, and the API can also rename them; neither can turn them back on
  while unsupported. Saving a policy in the console sends all its channels, so
  one that cannot deliver has to be removed or completed first.
- **`errorSignaturePattern`** is a glob (`*`, `?`) matched anywhere in the error
  signature; patterns over the matcher's limit are compared as plain text.
- **Cooldown:** an alert holds its dedupe key for the policy's cooldown. The hold
  is one minute, and the next event tries again, only when a channel was refused
  (`delivery_unreachable`: the lookup, dial or TLS handshake failed;
  `delivery_http_<status>`) and no channel may have received the alert. A
  delivered channel, a timeout, `delivery_http_504`, an unreadable answer, a
  channel that cannot send, or a dispatch cut short by a crash keeps the whole
  cooldown. There is no automatic retry. Channels are called in parallel, each
  for at most 10 seconds; an `agent_gate.opened` alert ends after 8.
- Failed deliveries record a fixed code such as `delivery_failed` or
  `delivery_http_404`, never the webhook URL.

## Organization context catalog

`rust/crates/janusly-core/src/orgcatalog.rs`,
`rust/crates/janusly-db/src/org_catalog.rs`, and
`rust/crates/janusly-server/src/routes/org_catalog.rs` store non-secret
operational metadata (`catalog_types`,
`catalog_entries`, `catalog_links`) scoped by organization so workflows and
external agents can resolve owners, channels, environments, and escalation
targets without hardcoding IDs.

- **Non-secret operational metadata only.** Sync and read projections reject
  prototype keys, bound attributes to 16 KiB (measured as PostgreSQL prints
  them, so exponent numbers count in fixed-point) and 8 nesting levels, and redact
  secret-shaped keys (sensitive-key checks in `rust/crates/janusly-core/src/grammar.rs`
  plus routing and integration keys, webhooks, DSNs and connection strings),
  token-shaped values (`scrub_secret_shapes` in `rust/crates/janusly-core/src/orgconfig.rs`),
  URLs carrying a password, and Slack or
  Discord webhook URLs. Credentials still belong in the encrypted vault.
- **Declarative sync.** `PUT /v1/catalog/types/{slug}` (`org.config.write`)
  upserts a type, and `PUT /v1/catalog/types/{slug}/entries/sync`
  (`org.config.write`) atomically upserts up to 500 entries, optionally prunes
  omitted keys of that type (`pruneMissing: true`), and replaces outbound links
  in one transaction, serialized per type, alongside `catalog.type.upserted` /
  `catalog.entries.synced` audit receipts. Links targeting unknown or cross-org
  entries reject and roll back the entire batch; composite `(org_id, …)` foreign
  keys enforce the same boundary in PostgreSQL.
- **Prune scope.** Each entry belongs to one `source`, and a prune only removes
  that source's omitted entries, so several feeds can share a type. A batch that
  names a key another source owns is refused with 409 `catalog_source_conflict`
  (listing the owners) unless `reassignSource: true` moves those entries to the
  batch's source; `reassigned` reports how many moved. A renamed feed adopts the
  old entries it names this way and clears the rest with a confirmed empty
  prune under its old source. `pruneMissing` with `entries: []` is
  refused unless `allowEmptyPrune: true` confirms that every entry of that source
  goes. The audit receipt records the source and both confirmations.
  `prunedInboundLinks` (response and audit) counts the links the prune cascaded
  away from entries outside the batch.
- **Contention.** A sync that PostgreSQL aborts as a deadlock victim or
  serialization failure runs as a fresh transaction up to 3 times in all, then
  returns 503 `catalog_sync_contended` with `Retry-After`.
- **Numbers.** Sync bodies and stored attributes keep integers exactly, so HTTP
  and MCP reads return every digit. Workflow steps receive JSON numbers as
  float64, like any other input, so integers above 2^53 round there.
- **Bounded 2-hop lookup.** `GET /v1/catalog/lookup` (`workflows.read`), the
  read-side built-in workflow tool `catalog.lookup` (`WriteSide: false`), and
  inline grammar helpers `catalog(type, key, path)` / `catalog(type, key).path`
  paired with `coalesce(a, b, ...)` (in condition expressions, edge conditions,
  and `{{...}}` node/output templates) resolve `(type, key)` within the run's
  organization. Traversal follows at most 2 directed relation hops plus an
  optional top-level attribute or metadata field, tracks visited entry IDs to
  stop cycles safely without looping, and never evaluates arbitrary scripts.
  Within the 2-hop budget, a segment resolves as a relation when the entry has
  links of that name and as an attribute otherwise, including at the last
  position (after 2 hops, only an attribute or metadata field can resolve).
  Lookup errors fail closed, missing standalone template lookups record
  unresolved-path evidence (failing under `templatePolicy: "strict"` unless
  covered by a `coalesce(...)` fallback), and cross-org lookups answer
  identically to missing entries.
- **Declarative CLI sync (`janusly catalog sync`).** Dispatched from the same
  `janusly` executable before server config or database
  boot, so CI runners can sync YAML or JSON manifests with zero database
  credentials. Manifests are validated locally against
  `rust/crates/janusly-core/src/orgcatalog.rs`
  rules before any HTTP request is issued, require `https` unless the
  server is a loopback IP literal (`127.0.0.1`, `[::1]`), authenticate via `Authorization: Bearer`
  (`--token-file`, `--token`, `JANUSLY_TOKEN_FILE`, or `JANUSLY_TOKEN`), and
  reject empty manifests, unknown or duplicate keys, types over the server's
  body limit, and YAML numbers that are not valid JSON (quote those). A failed
  bundle still reports the types it already applied (`partial: true` with `--json`).
  Types in a bundle sync after the bundle types they link to, otherwise in
  declared order; `--dry-run` shows the result. Types that link to each other are
  refused: sync them in two runs, the first without those links. `--prune` is only
  a default: a type that sets `pruneMissing`, `false` included, keeps its value.
  With no organization set, the command warns on stderr that a service token would
  target `default`.

```yaml
# catalog.yaml (multi-type bundle; single-type manifests use top-level `type` + `entries`)
source: git-ci
pruneMissing: true
types:
  - slug: team
    name: Teams
    entries:
      - externalKey: checkout
        name: Checkout Engineering
        attributes:
          slack_channel: "#checkout-oncall"
  - slug: service
    name: Services
    entries:
      - externalKey: payments
        name: Payments API
        attributes:
          tier: tier-1
        links:
          - relation: owned_by
            targetType: team
            targetKey: checkout
```

```bash
# Validate locally without HTTP writes
janusly catalog sync -f catalog.yaml --dry-run --json

# Sync from CI (reads JANUSLY_URL and JANUSLY_TOKEN_FILE / JANUSLY_TOKEN)
janusly catalog sync -f catalog.yaml --source git-ci --prune
```
