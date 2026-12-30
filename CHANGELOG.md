# Changelog

## Unreleased

- **Traces and the HTTP access log are back.** `OTEL_EXPORTER=otlp` exports the
  spans of requests, run starts, steps and SQL statements; it stays off by
  default. Failed and slow requests write one log line, and `JANUSLY_ACCESS_LOG`
  selects `all`, `errors` or `off`. Both show the route pattern, never the path
  or the query. A subworkflow run shows the trace id of its root run again, and replays,
  forks, sandbox runs and drills have one too.

- **The SCIM directory and Schedule panels work again.** Both read a response
  shape the server does not send: a connected SCIM directory was never listed,
  so it could not be disconnected nor its groups mapped to roles, and the
  Schedule panel crashed on open. A failed directory, mapping or group read now
  shows an error instead of an empty answer, the group picker offers up to 200
  groups and says when there are more, and disconnecting warns that the group
  mappings are lost. The Schedule panel shows next fires in UTC, no longer
  promises fires for a paused workflow, and does not count running fires against
  a slot. `GET /workflows/{workflowId}/schedule-history` adds `succeeded` and
  `inProgress` to each cell, plus `rowCap`, `capped` and `workflowStatus`, and
  now answers 500 when the schedule entries cannot be read.
  `GET /org/scim/groups` adds `capped`, and `GET /org/scim/group-role-mappings`
  adds `groupName`.

- **Anthropic SDK OpenTelemetry disabled:** model calls no longer emit the SDK's
  `com.anthropic.sdk.go` spans or add trace-context headers, so
  `ANTHROPIC_OPEN_TELEMETRY*` variables cannot put prompt or response content on
  exported spans.

- **Alert policies only accept settings that can alert.** Seven triggers that
  nothing emitted (`failure_cluster.threshold`, `budget.blocked`,
  `limiter.degraded`, `workflow.slo_breach`, `recovery_item.sla_breached`,
  `workflow.schedule_anomaly`, `credential.expiring`), the `email` and `github`
  destinations, Slack channels without `params.credential`, and webhook URLs that
  could never be called (user info, a fragment, no host, an impossible port, a
  template in the host or port, spaces around them) now return
  `422 alert_policy_invalid`. Saved policies are kept; the ones that cannot
  alert are marked unsupported (`GET /alerts/policies` adds `supported`) and
  cannot be turned back on.

- An alert that was refused, by an error status or a failed connection, no longer
  silences its key for the whole cooldown: it holds for one minute, then the next
  event tries again. An alert that may have arrived, such as one whose receiver
  timed out, still holds the whole cooldown.

- An alert policy's error signature pattern works as a glob, so
  `Missing secret: *` now matches. The `matches` operator in workflow conditions
  uses the same matcher and no longer misses a value that contains `*`.

- Known limit: a `recovery_item.created` alert goes out when a dead letter is
  replayed, not when its recovery item opens, and always with severity `p3`.

- **MCP HTTP/SSE transport hardening:** HTTP and SSE MCP connections now refuse
  all HTTP redirects (including same-origin `307` hops — configure the final
  endpoint URL), fail closed if an SSE `endpoint` event targets a different
  origin (even without `envRefs`), reject URLs with embedded `userinfo`
  credentials, and require `https://` for non-loopback hosts at registration and
  at runtime with `envRefs` unless `ALLOW_PRIVATE_HTTP_TARGETS=true` is set.

- The recent alerts card shows deliveries again, with the policy, the trigger
  and each channel's result; `GET /alerts/recent` adds `policyName` and
  `trigger`. Failed webhook deliveries report a fixed code instead of the raw
  error, which could contain the webhook URL. Editing an alert policy keeps the
  filters the form does not show and no longer drops a channel that is missing a
  value: the save is refused until it is completed or removed.

- Recovery memory from accepted feedback hides the same credentials as incident
  evidence, including values after a name such as `password` or `api_key`, in
  URLs and in form bodies, before the text reaches the embedding provider. In the
  comment and the rationale, the text after a credential name can be hidden to
  the end. Entries stored earlier are not rewritten.

- **Schema baseline change (requires fresh DB / `make db-reset CONFIRM=reset` in local dev):**
  experiments can use fixes accepted in the console. The recovery dialog offers
  an unticked box, before Apply, that saves the failure signature and fix type
  for experiments, and says so if they were not saved. Runs now send that
  signature and the valid fix types to the AI provider; before, the model
  received an empty input. This also applies to feedback sent to the API with
  `evalConsent: true`. The signature is stored in
  `recovery_feedback.failure_signature`, so the example no longer disappears
  with its dead letter.

- A dataset that needs more than 20 provider calls now runs on its newest
  examples, counting a repeated failure once. `POST /experiments/run` no longer
  returns `422 experiment_call_limit_exceeded`, so a client that relied on that
  rejection now pays for up to 20 calls. `plan.exampleCount` and
  `plan.datasetExampleCount` say how many examples ran and how many exist.

- An experiment picks an arm on its score only when the difference is unlikely to
  be chance. Recommending the candidate takes at least 5 clear wins, more if it
  also loses some. Otherwise the result is inconclusive with the reason
  `insufficient_sample`. Scores compare only the examples both arms answered, and
  a call that Janusly stopped at the rate limit no longer counts as a candidate
  failure. With no such example the panel shows the score as unknown, not 0%.

- **Anthropic SDK environment settings are ignored.** Model calls take their key
  from `ANTHROPIC_API_KEY` and go to Anthropic, or to the local simulator when it
  is enabled. `ANTHROPIC_BASE_URL`, `ANTHROPIC_AUTH_TOKEN`,
  `ANTHROPIC_CUSTOM_HEADERS`, profile files and federation variables no longer
  change where a request goes or what it carries, so an installation that relied
  on `ANTHROPIC_BASE_URL` to use a gateway now calls Anthropic directly.

- `POST /recovery/feedback` stores a repeated identical decision once, so a retry
  after a lost response no longer counts twice in confidence calibration.

- Evaluation examples, and the error text, comments and audit metadata of incident
  evidence, now hide credentials in URLs of any scheme, and what follows a name
  such as `password`, `token`, `api_key`, `cookie` or `authorization` and a `:`,
  `=` or `>`: a quoted JSON value, or else the rest of the text. The same applies
  to name and value pairs (`{"name":"x-api-key","value":"..."}`) and, in a text, to
  quoted list items. Status words such as `password: required` stay, and so do the
  names a message lists, as in `required properties 'password', 'username'`. In a
  signature that was already shortened, an ellipsis replaces the word at the cut.
  A credential without a known format or name is not detected, nor one after a
  name and only a space; `docs/ai.md` lists the limits. Failure signatures are
  scrubbed before they are shortened, where part of a credential could escape. The
  run explain report hides the same, also when it is delivered or sent to the AI
  provider.
  Recovery memory and the evidence rows beside an AI answer do not.

- **Schema baseline change (requires fresh DB / `make db-reset CONFIRM=reset` in local dev):**
  an MCP server can no longer rewrite a tool an admin already approved. When
  re-discovery finds a different description, schema or annotations for a tool
  that was enabled, exposed to AI or marked read-only, the tool turns off, goes
  back to write-side and waits for review in the MCP connections panel. Workflow
  steps that call it fail until an admin enables it again. The change is audited
  as `mcp.tool.definition_changed`, and
  `POST /mcp/connections/{alias}/tools/{toolName}` accepts the `definitionSha256`
  being approved, with `409 mcp_tool_definition_changed` if it is out of date.

- Changing whether an MCP tool is write-side is now audited
  (`mcp.tool.write_side_set`, with the previous and new value). Tool flag changes
  and their audit rows are saved together, and concurrent changes no longer
  overwrite each other. A `null` `enabled`, `writeSide` or `exposeToAi` now
  returns `400 mcp_field_invalid` instead of being read as `false`.

- **`sheet.append` keeps accepting array rows sent without `header`.** When the
  row that created the sheet had a repeated, empty, untrimmed, multi-line or
  very long cell, every later append failed with "existing sheet header is
  invalid". Array rows are now placed by position, and sheets already in that
  state work again. Object rows still need column names, and the error says so.
  Blank rows in a one-column sheet are no longer dropped.

- **Schema baseline change (requires fresh DB / `make db-reset CONFIRM=reset` in local dev):**
  an agent client can assign its held calls to a member (`gateAssignee`) and
  escalate to another one (`gateEscalateTo`, `escalateAfterSeconds`, 10 to 270)
  when nobody answers. Home names the assignee, and the Slack card mentions
  them when they have one Slack identity; someone who can no longer decide is
  skipped. The escalation sends a second
  `agent_gate.opened` notice and is audited as `agent_gate.escalated`. Everyone
  who can decide a gate still can. Webhook channels receive `assigneeUserId` and
  `escalated` for assigned gates.

- **Agent gate alerts say when the gate expires, and no longer hold the agent.**
  The Slack card and the webhook payload now carry `expiresAt`. A slow alert
  channel used to delay the answer past the bridge's 2 seconds, so the agent
  asked locally and a later decision in Slack did nothing; the server now
  answers first and delivers after. A repeated open of the same call no longer
  alerts again. The expiry is now the moment the agent stops waiting: it used to
  be at least 15 seconds later, so a decision in between was accepted and did
  nothing. Bridges already installed need no update.

- **Alert channels are called in parallel.** A slow channel no longer uses up
  another channel's time, and a delivery that runs out of time is still
  recorded.

- **Schema baseline change (requires fresh DB / `make db-reset CONFIRM=reset` in local dev):**
  `upstream_health_sources` now tracks `consecutive_failures` and
  `failure_threshold` (`1..20`, default `3`). Multi-source upstream recovery
  keeps a workflow paused until every enabled subscribed source is healthy; the
  upstream sweep drains buffered trigger events continuously across active
  workflows with round-robin fairness; deleting, disabling, or
  renaming a source (or removing degraded subscriptions via
  `POST /workflows/{workflowId}/upstream-sources` or workflow save) resumes
  workflows with no remaining degraded source, editing a source's target keeps
  the pause until the new target is polled healthy, and manual
  `POST /workflows/{id}/resume` lifts orphaned upstream pauses while still
  returning `409 upstream_degraded` when a subscribed source is degraded.
  `http_probe` sources pause after `failure_threshold` consecutive transport,
  DNS, or non-2xx failures without counting SSRF blocks, shutdown
  cancellations, or large `200 OK` bodies, while status-page feeds stay
  fail-open. The Builder Reliability section now lets operators edit workflow
  upstream subscriptions, and the Upstream Health panel supports
  `failureThreshold` and recommends `/api/v2/summary.json`.

- **Saving upstream subscriptions no longer drops the ones you did not touch.**
  `GET /workflows/latest` and `GET /workflows/versions` always returned
  `upstreamHealthSources: null`, so the Builder showed nothing selected. They
  return the saved list, and unsaved choices apply over it after a refresh.

- The upstream sweep polls up to 20 sources at once, and holds a workflow's
  buffered events while an `http_probe` it watches is failing below its
  threshold or has not answered yet. A healthy source pointed at a new target
  shows no status until its first poll. `POST /workflows/{id}/resume` and
  `workflows.resume` report `discarded`, the failed events that will never be
  retried.

- **An exhausted monthly AI budget stays exhausted until the month ends.** With
  `retention.usageEventsDays` at 30, the sweep deleted day-1 usage on day 31, so
  the counted spend dropped and blocked AI calls could resume. It now always
  keeps usage events of the current month.

- **Schema baseline change (requires fresh DB / `make db-reset CONFIRM=reset` in local dev):**
  `for_each` loops now persist a checkpoint per external write in
  `run_loop_items` fenced by `run_nodes.loop_execution_id` (skipped for reads and
  in validation/dry-run mode, purged by run retention). Redriving a failed `for_each` node skips items that
  already succeeded with matching redacted inputs and reuses their stored
  results instead of repeating external writes. Workflows can pass
  `{{idempotencyKey}}` inside `for_each` tool inputs (for example in
  `http.request` headers) to emit a stable key per `(run, node, index, inputHash)`.
  Interrupted or timed-out writes, and those answered with a 5xx, are classified
  as `unknown` (never silently retried) and stay inside the loop's `failedCount`;
  replaying over `unknown` items or changed loop inputs requires
  explicit operator confirmation (`409 loop_replay_confirmation_required` with
  `loopProgress`), while bulk and unattended redrives fail closed.
  `GET /v1/dlq/entries/{deadLetterId}` now returns nullable `loopProgress`, and
  `RecoveryDialog` / run-panel replay controls display loop progress and require
  confirmation before saving or replaying.

- **A stalled worker can no longer overwrite a redriven node.** When a node was
  reaped and redriven while its first worker was only stalled, that worker's
  late result could complete, fail, retry, pause or cancel the new attempt. Its
  outcome is now dropped with a warning, and its heartbeat stops the execution.
  It can no longer spend a tool approval given to the new attempt, or open a
  request nobody waits on.

- **Saved workflows may route differently.** Nested boolean groups such as
  `a && (b || c)` now evaluate as written; before, some were rejected and
  others returned the wrong result. Saving rejects string literals with an
  unescaped inner quote and the words `and` / `or`, suggesting `&&` / `||`.
  A saved version with a literal such as `'it's'` keeps running, unless that
  literal also holds `and` or `or` (`'it's and more'`). A saved condition or
  semantic detector that cannot be parsed no longer starts; a run already in
  progress or started by a schedule fails instead of skipping steps such as
  `approval`, and the detector records a violation. Conditions nested deeper
  than 32 groups and negations combined are rejected. Re-validate saved
  workflows with grouped conditions or word operators before upgrading.

- **Template data in a condition node is always one literal.** A `{{...}}`
  value in a `condition` expression is bound into the authored text instead of
  being pasted into it, so quotes, `||`, `&&` or parentheses in the data can no
  longer change the expression. Saved conditions keep working.

- Claude Code `--gate` hook configs (`janusly hook config claude-code --gate`)
  now set `"onFailure": "block"` on `PreToolUse` (requires Claude Code
  `>= 2.1.295`), gated hooks exit with code `2` and a sanitized `stderr` error
  on internal panics instead of exiting `0`, and `janusly hook doctor` warns
  when local Claude Code settings have `--gate` without `"onFailure": "block"`
  or cannot be parsed; `janusly hook doctor --strict` exits non-zero on any such
  warning.
  Regenerate existing Claude Code `--gate` hook settings to adopt fail-closed
  failure handling.

- Cancelling a run now cascades to active `subworkflow` descendants (excluding
  `rerun` and `replay` runs), preserves `childRunId` on cancelled waiting parent
  nodes for run maps, serializes subworkflow start checkpoints against
  concurrent cancellation, refuses redrives of child runs under a cancelled
  ancestor (`409`), and returns `cancelledChildren` on `POST /v1/run/cancel` and
  MCP `runs.cancel`. On first sweep after upgrading, the subworkflow reconciler
  also cancels any live subworkflow children still running under previously
  cancelled parents. External writes already in flight before cancellation
  cannot be undone.

- Added `janusly mcp install --target <claude-code|codex|cursor>[,...]` to
  configure Remote MCP clients without writing literal tokens to disk
  (supporting `--url`, `--name`, `--scope`, `--config`, `--token-env`,
  `--oauth`, and `--dry-run`, with parse-edit-verify TOML merging for Codex).
  Clients read the token from `JANUSLY_MCP_TOKEN` (Cursor: `JANUSLY_MCP_AUTH`),
  separate from the hooks' report-only `JANUSLY_AGENT_TOKEN`.

- Remote MCP and agent-session endpoints now preserve `error="invalid_token"` in
  the single `WWW-Authenticate` header on HTTP 401 responses when a presented
  bearer token is invalid, revoked, or expired, while keeping missing-token and
  HMAC-failure 401 challenges free of `error="invalid_token"`.

- Builds now use Go 1.27.5 (`go 1.27.0`), picking up the Go 1.27 security fixes
  in `encoding/json` ahead of Go 1.26 end-of-support.
  Local linting requires `golangci-lint >= v2.16.0` (built with Go 1.27).

- **Saved workflows may route differently.** Edge conditions and declared outputs
  now read the run input as `context.input`, as steps already did. It was always
  missing there before. With input `{"v": "a"}`, an edge on
  `context.input.v === "a"` was never taken and now is; an edge on
  `!context.input.v` was always taken and now is not. An output of
  `{{context.input.v}}` was empty and is now `a`. Review edges and outputs that
  mention `context.input` before upgrading.

- **Saved workflows that use the database tools will see different values.**
  `db.query.read`, `db.query.write` and `db.query.transaction` now return a
  `uuid` with its hyphens, a `date` as `2026-12-22` instead of
  `2026-12-22T00:00:00Z`, and `time` and `interval` as text such as
  `10:30:00` and `1 day 02:00:00`, also inside arrays. `.Microseconds`, `.Days`
  and `.Months` no longer exist on them, infinite dates and timestamps are
  `infinity` or `-infinity` instead of `1` or `-1`, and `timestamptz[]` elements
  are in UTC. Values stored in the old form no longer compare equal to the new
  one, though PostgreSQL still accepts old uuids and dates as parameters.
  A result that repeats a column name, such as `select o.*, c.*` or
  `select sum(a), sum(b)`, used to keep only the last value and is now refused
  until each column has its own alias; a write refused this way changes nothing.
  `rowCount` of a write is the number of rows changed, even when `returning`
  gives back fewer. A number sent to a `text`, `varchar` or `char` parameter is
  still refused, and the error now names the parameter and asks for a string or
  a cast. As before, a number is sent as text without an error to a type
  such as `citext`, an enum or a domain column being written, and with
  `default_query_exec_mode=exec` or `simple_protocol`. Also as before, a number
  above 2^53 may already be rounded when it reaches the tool, so pass long
  identifiers as strings for every type, including `bigint` and `numeric`.
  Review queries and the steps that read their results before upgrading.

- Expressions and templates can read the organization catalog inline with
  `catalog(type, key, path)` and fall back with `coalesce(a, b, ...)`. A
  condition cannot mix `{{...}}` with `catalog(`: pass the path directly, as in
  `catalog("service", context.input.s)`.

- Stopping or restarting Janusly while a worker was claiming a step no longer
  leaves that step `running` with nobody working on it, to be failed later as
  stalled. The worker waits up to five seconds for the claim to finish and then
  runs the step before it exits.

- **Run retention now deletes the files of expired runs. Schema baseline change
  (requires fresh DB / `make db-reset CONFIRM=reset` in local dev).** Email
  attachments and generated PDFs used to stay in the object store forever after
  `retention.runsDays` removed their run. They are now recorded in
  `stored_objects` and deleted with it; archives and sheets are kept. S3
  credentials need `s3:DeleteObject`, or each retention pass is reported as
  failed. A restored or cloned database must not share its bucket or directory
  with the original. A local folder gets a `.janusly-store-id` file; keep it, or
  retention stops deleting the files recorded there. An email whose attachment
  cannot be recorded now answers 500, so the relay sends it again. Files stored
  before the new database have no record; see "Stored files and retention" in
  `docs/architecture/integrations.md` to remove them.

- Two emails without a `messageId` whose attachments had the same name and size
  no longer overwrite each other's file, and an S3 file name with `?`, `%` or
  `#` no longer fails to upload.

- The retention sweep now deletes expired `recovery_feedback` and
  `memory_entries`, which it never did before, so the first pass after an
  upgrade may remove a large backlog. Memory goes once its per-kind deadline
  passes, and each purge is audited. `retention.memoryEntriesDays` is an
  optional age ceiling on top of that: its default is now `0` (none) instead of
  `90`. A workspace that had set a value keeps it, and it now takes effect.

- Opening a workflow from the list no longer shows an empty canvas now and then.
  The steps could be fitted while the canvas was still hidden, which left them
  tiny in a corner.

- `db.query.write` and `db.query.transaction` accept `INSERT … ON CONFLICT …
  DO UPDATE` and `DO NOTHING`, so a retried step no longer fails or duplicates a
  row. `db.query.read` accepts `WITH … SELECT`. A value such as `'release'` or
  `'a--b'`, a quoted name, and a column named `call` or `release` no longer count
  as SQL commands in simple statements; the integrations guide lists the limits.
  Pass values as parameters, not as templates inside quotes: such a value can now
  turn an insert into an overwrite. The error names the word it refuses.

- Usage totals, breakdowns and the usage CSV now cover every event of the last 30
  days. They used to read at most 10,000 events in no fixed order, so totals go
  up for organizations above that. The page shows the top 1,000 groups and says
  when it leaves some out; the CSV holds up to 50,000 and reports a cut in
  `X-Janusly-Truncated` and in its audit row.

- A catalog sync no longer takes over entries another source owns. The batch is
  refused with 409 `catalog_source_conflict`, which lists the owners, unless
  `reassignSource: true` moves them; `reassigned` reports how many moved. A sync
  that loses a deadlock with a concurrent sync is tried up to three times in all
  before returning 503 with `Retry-After`, and `prunedInboundLinks` no longer
  counts links the batch replaces itself.

- Builds use Go 1.26.12 and golang.org/x/net v0.64.0, which fix five new
  advisories in net/http and mime/multipart (GO-2026-7037, 7039, 7049, 7051 and
  7052). The website pins css-what 8.1.0, which fixes three selector parser
  advisories pulled in through svgo.

- The Builder's right rail is one full-height column, as in the design: the
  proposal review and the step inspector lie flat on it instead of floating as
  cards. While a proposal is reviewed the canvas fits it at up to full size
  between the banner and the version ribbon and drops the minimap, and Apply to
  canvas, Ask for a revision and Discard stay pinned to the foot of the rail
  while the review scrolls. On tablets and phones the rail docks under the
  canvas with its own scroll (a bottom sheet on a phone), and a phone zooms out
  far enough to show the whole proposal. A long call in the inspector header
  wraps instead of pushing its status off the rail.

- The workspace fits tablets and phones. Between 761 and 1100 px the sidebar
  folds to icons that keep their ⌘1–⌘4 shortcuts and Home's count, so the page
  gets the width back; on a phone the menu button in the top bar opens the
  sidebar as a drawer and the bar stays one row. "N need you" and Quick jump
  shrink to an icon with the count, and long breadcrumbs end in an ellipsis. The
  Settings section bar shows its attention dots on Team, Connections and Tools
  too. A run's Approve and Deny no longer run off the card on a phone, canvas
  problems stack instead of cutting each other off, and Working now on Home
  keeps the last call ("3 min") whole in Spanish.

- Decide from Home. The decision beside the inbox asks its question with the
  deadline and what happens when it passes. A tool approval shows the exact call
  with its digest and hidden values, what the agent did first, who can decide
  and who cannot, what a denial does, and the earlier decisions on that step and
  how the run got here. Approve, Deny and Open the run work from the keyboard
  (A, D, O); the first decision wins and the pane names who took it. Agent
  gates and approval steps are decided in place, forms open their form, agent
  drafts show their full review, and Janusly AI's questions take an answer
  right there.

- Home is a decision inbox. It leads with how many decisions wait on you and
  which approvals expire in under 30 minutes, then lists them in one place:
  filters for Approvals, Agent drafts, Handoffs and Forms with their counts,
  "Closing soon" with each deadline ring and "No deadline" oldest first. Pick a
  decision (J and K move through the list) to see it beside the list with one
  button to where it is decided, and the footer counts what was decided today
  by you and by others. Ask Janusly opens the operator panel from the hero;
  failures to recover stay under Act now and workspace health below them. The
  sidebar shows who is working now: active agents with their last call or
  read-only, and the runs in flight. The Today strip, the Active work card and
  the top bar's "N need you" chip on Home are gone.

- The Builder uses the full width: the sidebar and the Local mode card are gone,
  and the top bar reads "Workflows › name" with a chip for what the canvas holds
  ("Draft · v4 + 3 proposed changes") and the actions Validate, Test draft ·
  writes skipped, Save as v5 and Run. Readiness, the workflow score, the
  sandbox/production mode and the AI mode open from Workflow details (⋯). The
  sidebar elsewhere lists only Home, Workflows, Activity and Settings, with the
  number of decisions waiting on you on Home; the top bar shows the same count
  as "N need you" in place of the Recovery chip (Recover stays in Activity).
  The bottom status bar is gone: the operator status, open dead letters and
  active runs moved to the account menu, and `/` opens Quick jump.

- Builder steps read like the design: each card names what the step does
  (Trigger, Reads, Writes, Agent · reads only, Asks a person · 1h, Branch, On
  error), its title, the exact call in mono, and who last changed it in which
  version ("Ana R. · v4"); a write the organization makes wait for a person
  shows "needs approval". Healthy steps no longer show "Ready" or the step
  type's description. The flow runs left to right on a dotted canvas with thin
  curved paths; error routes and a branch's "no" drop below their step, and
  branch paths read yes / no. The version ribbon and Version History name
  people by short name. The proposal review explains each authority row in a
  sentence ("No new effect. slack.post stays the only write"), shows its diff
  wrapped instead of cut, and hides the step count while a proposal is drawn.
  The minimap now shows a drawn proposal's steps, and a run's map in Activity
  draws its paths again.

- Settings has one section bar (Organization, Access, Agents & access,
  Connections, AI configuration, Reliability, Usage, Infrastructure) with the
  open section filled, in place of the Workspace / Connections / Team / Tools
  tabs and the side list. Settings opens on its first section; "Find a setting"
  is gone and Quick jump lists every section. Team, the Connections inventory
  and Tools open from cards in Access and Connections and keep their links.
  Agents & access uses the full width: "Can change" reads as verbs (start runs,
  apply recovery…) with the exact tools in their tooltip, the write keys have no
  column numbers, and the tools that always ask a person sit inline as amber
  chips. Pages sit on a plain background without grid lines.

- When Janusly AI cannot finish a workflow draft without an answer, it now
  asks a person instead of failing: `POST /v1/ai/workflow-proposals` returns
  202 with a handoff holding its question, the question appears in
  `GET /v1/needs-you` as a `handoff` from Janusly AI, and
  `POST /v1/handoffs/{handoffId}/answer` resumes the draft, opening the next
  question or storing the finished proposal for the requester to read with
  `GET /v1/handoffs/{handoffId}`. Answers count in the day's decisions.

- A run opens as its own full-width page at `#/runs/<runId>`, named last in
  the breadcrumb Activity › Runs › id; Runs leads back to the list, and Back
  and Forward move between the list and the page. The page leaves out the
  run list and the workflow snapshot, which stays on the Reasoning view. The
  header names the run, its id and "Waiting on a person" with the time left, with
  Open in Lab, Export, Send and Cancel run as labelled actions and one line
  for who started it, the version, mode, elapsed time and trace (click it to
  copy). While the run waits, its decision sits beside every tab and stacks
  first on narrow screens. Approve names the action, and A and D decide it
  while focus is on the page; Open in inbox goes to Home. Timeline and Steps
  name steps by their label, read MCP calls as what they did ("read the
  run", "read status") and say how much time is left on the People pill. A run map that fails to load says so and offers Retry.

- A waiting run asks its question beside its tabs, the way the inbox does: the
  step, the question, the deadline ring, Approve and Deny right under it and
  what happens if nobody decides. A tool approval also shows how the run got
  there (who asked, why the call was held, who may decide and who may not),
  the exact call with hidden values marked, the write attempts left and the
  agents that only read the run. The run header shows "Waiting on a person",
  who started the run, the version and who saved it, the mode, elapsed time
  and trace; Export is a labelled action and Cancel run reads as destructive.
  `GET /v1/runs/{runId}/map` returns `startedBy`, `triggerKind` and `version`
  for the run.

- A run's Timeline draws one lane per actor on a time axis: the system, each
  agent step, People, agents watching through MCP and Janusly AI, with a
  labelled now-line on a live run. A write step that waits for a person shows
  an amber "asks to write" that links to the waiting pill and its deadline
  ring in the People lane; the pill opens the decision. Test and validation
  runs are hatched and say "would ask a person" for each write a person
  approves first. The Agents tab folds into these lanes, and a new Steps tab
  lists each step with who ran it, its attempts, how long it took and its
  status.

- Each write step of `GET /v1/runs/{runId}/map` says in `writeLease.asksPerson`
  whether a person decides its write first: it waits for one now, or the
  org's approval policy lists its tool.

- Every run event names who wrote it: the person who started, answered,
  decided, cancelled or redrove the run, the agent client or service token
  behind an API or MCP call, the agent step for its own events, or the system.
  `GET /v1/run`, `/v1/status` and the event stream return it as `actor`.

- `GET /v1/runs/{runId}/activity` lists the MCP calls that named a run and the
  Ask answers about it, and each step of `GET /v1/runs/{runId}/map` that can
  write once per execution says how many write attempts it has left, whether
  it waits for a person and how many people can decide.

- Agents & access lists every actor that is not a person: agent clients and
  the stdio server operator, Janusly AI with its monthly spend, agent steps
  that ask for writes, and outbound MCP servers with their tools, how many the
  AI sees and how many write. Selecting one shows what it may touch in words
  (what it can read, what it can change only when every write key is on, what
  it was not granted), the write keys table scoped to it, and, for admins,
  what it did in the last 24 hours with a link to the audit log filtered to
  it. Rotate token and Revoke sit on the selected agent client.

- `GET /v1/agent-clients` says which capabilities reach a business write
  (`writes`), and `GET /v1/agent-clients/{id}` lists each capability's
  `writeTools`, so a client is read-only or read + write as the server
  classifies it.

- An agent's `mcp.tool.invoked` audit row names the workflow, run, case,
  draft or dead letter the call was about (ids only), and a call refused by a
  rate limit says so in its `phase`. `GET /mcp/connections` counts each
  connection's tools shown to the AI and its enabled write-side tools.

- The audit trail filters by actor and time window: `GET /audit` and the new
  `GET /v1/audit` take `actor` (an agent client as `agent:<id>`, or
  `ai:janusly` for Janusly AI), `since` and `until`. `GET /v1/audit/activity`
  counts an agent's calls, allowed writes and refusals in the last 24 hours,
  or Janusly AI's requests and guarded proposals. A refused write's audit row
  now names the key that refused it, for MCP business writes, agent steps and
  outbound MCP write tools.

- Settings has an Agents & access area. Its write keys table shows, for MCP
  business writes, agent steps that write and outbound MCP write tools, the
  server operator's switch, your organization's consent, the agents or
  workflows that could write and the result, so an admin can see why an agent
  write was refused. Admins turn the consents on in place and edit the tools
  that always ask a person first. Agent clients and the consent screen for
  connecting an agent moved here from Access. In the dark theme, switch knobs
  stay light, so a switch that is off stays visible.

- `GET /v1/write-keys` tells an admin why an agent write was refused. For MCP
  business writes, agent steps that write and outbound MCP write tools it
  shows the server switch (naming the setting only when it is off), the
  organization's consent, each agent client's, step's or tool's ceiling, and
  whether the write is allowed or blocked by the server, the consent or the
  ceiling, as the runtime decides it. It also lists the tools that always
  need a person's approval.

- The workflow canvas shows its saved versions along the bottom: each with who
  saved it and how, the version on the canvas outlined and an unsaved draft
  dashed. Click a version to open it, or pick any two, the draft included, to
  compare them on the canvas. Version History outlines the version on the
  canvas too.

- Version History names who saved each version and how: a person or agent
  client, then editor, MCP save, AI apply, rollback or recovery patch.
  `GET /v1/workflows/versions` and `GET /v1/workflows/latest` return the
  version's `source` and an `actor` named with your member and agent read
  permissions, and `POST /v1/workflows/save` accepts an optional `source`
  (`editor`, `ai_apply` or `recovery`). MCP saves, agent publications and
  rollbacks record their own source.

- AI Studio proposals are drawn on the workflow canvas before you apply them:
  new steps are dashed and tagged "+ new", changed steps "~ changed", and
  removed ones "− removed", under a banner you can hide with G. The review panel
  quotes your request, shows what authority changes (write effects, approvals,
  credentials and agent writes, before → after), lists each change with its
  masked diff, and has one Apply to canvas, Ask for a revision and Discard.

- Workflow proposals now say what authority applying them would change. Each
  proposal from `POST /v1/ai/workflow-proposals` carries `authorityChange`:
  before and after counts of write effects, approval steps, credentials and
  write-enabled agents against the current canvas, with what was added,
  removed or kept and why. `changes` lists each added step or approval,
  changed step and removed step, with a field-level diff of what changed in
  which credentials stay masked. The diff's added, changed and removed steps
  now compare the canvas and the proposal after the same normalization.

- `GET /v1/needs-you` now gives each waiting decision a title from the
  workflow, the workflow's name, who asked (a person, an agent client or the
  system), since when and when it closes and what happens then, sorted by
  deadline and then oldest first. Recovery patches waiting for a person's
  approval join the list, and a `decidedToday` count splits the day's
  decisions between you and others (`dayStart` sets your day).
  `GET /v1/needs-you/tool-approvals/{approvalId}` returns one tool approval
  with its masked call and digest, the people who may decide it and those it
  excludes and why, what a denial leads to, the steps the run took first and
  earlier answers to the same step.

- A new mark: a person and a spark flowing into one step, on the same tile,
  with navy and one-colour versions, PNG favicons and an iOS touch icon. The
  same signs now show who acted: people as an ink circle with initials,
  agents as a spark on cyan with their name in mono, Janusly AI as a spark on
  the brand gradient and the system as a slate square, in recovery case
  history, publish requests, agent clients and agent sessions. Approvals that
  wait on a person show a ring that empties as the deadline nears, turning
  red in the last five minutes and saying what expiry means.

- A retuned palette: blue now marks people and the product, cyan marks
  agents, and status colours share one lightness so none shouts louder. The
  top bar is navy, exact tool calls read in mono on navy, Home counts use a
  numeral face, and pills and chips use sentence case. JetBrains Mono and the
  numeral face ship with the app; nothing loads from another origin.
- Agent clients have a screen. Settings > Access lists them with a state in
  text and an icon (active, expires soon, expired, revoked, no owner, reduced
  permissions) and opens each one's tools, latest calls and open publish
  requests. Creating one shows which capabilities you may grant and the
  permissions you lack for the others. The token is shown once, next to
  ready-to-paste MCP setup for Claude Code and Codex, and closing asks first.
  Choosing Report asks which tools to hold for a person and whether the
  decider sees their input. Only the creator can rotate a static client, and
  no one rotates an OAuth connection; the creator or an admin can revoke
  either. The routes are now in the v1 contract, with
  `GET /v1/agent-clients/{id}`.
- Remote MCP accepts OAuth when `JANUSLY_WEB_BASE_URL` is set: an MCP client
  registers itself, a signed-in person approves the connection and its
  capabilities in Settings → Access, and the client gets a 15-minute access
  token with a rotating refresh token. The grant is an ordinary agent client,
  so revoking it or demoting its creator applies on the next call. Static
  agent tokens keep working.
- Agent clients with the `report` capability can send their sessions to
  `POST /agent-sessions/events` when remote MCP is enabled: signed
  CloudEvents with tool names, status and timing, never paths, transcripts or
  tool inputs. Sessions are kept 14 days. `janusly hook claude-code` and
  `janusly hook codex` send them from the agent's hooks; `janusly hook doctor`
  checks the setup and `janusly hook config <runtime>` prints the hook
  configuration. The Agent activity tab lists the observed sessions and shows
  each one's agents and subagents as lanes; a run started from a session links
  to it.
- An agent client can list `gateTools`. `janusly hook` then holds those tool
  calls until a person approves or denies them from the session map; with no
  answer the agent's own permission prompt decides, never an automatic allow.
  `captureContent` lets the decider see the held call's arguments.
- An observed session can be saved as a workflow draft, from the session map
  or with the MCP tool `sessions.to_draft`. Only its MCP tool calls convert,
  and the screen says how many before converting. Each agent's goal and the
  outputs are left as placeholders that `workflows.qualify` refuses until
  they are filled in.
- The agent cycle harness runs every Claude Code and Codex session in a
  throwaway home with only the `janusly` MCP server and a dedicated model key
  from `CYCLE_PASS_ENV`, and never touches `~/.claude`, `~/.codex` or
  `~/.cursor`. A preflight reads what the client loaded, with the model
  endpoint on a closed port, and refuses the cycle when the session is not
  blank. `CYCLE_MODE` (strict or approved), `CYCLE_REPEAT`, `CYCLE_MODEL` and
  `CYCLE_CLIENT_VERSION` pin a measurement, and a container overlay runs the
  official figure. CI runs a self-test with fake clients.
- An agent can no longer disarm a published workflow on its own. A
  `workflows.publish` that removes, adds or changes a trigger, or removes a
  step, swaps it for another type or tool, or removes a declared output of the
  live version, now opens a publish request
  for a person, like a workflow that writes. The response lists what the draft
  takes away (`changes`) and says, in `message`, why it waits; the live version
  keeps running until a person approves. Purely additive read-only changes
  still publish at once.
- Publish requests have a screen. Activity > Publish requests lists them by
  state, with a "Waiting for you" filter and count, and picks up a request an
  agent opens without a reload. A request shows, in order, what it does
  outside Janusly (each step, the host it calls and the credentials it names),
  why it waits for a person, what it removes from production with a diff, and
  the qualification evidence. People who may decide approve or reject it with
  a reason; everyone else sees why not, including a creator held back by the
  second-person rule and a qualification that expired. The agent reads the
  reason in `publish.status`. The routes are now in the v1 contract.
- The person who created an agent client can no longer approve a recovery fix
  that agent prepared, over stdio or remote MCP. Another member approves it;
  the approve route answers `403 recovery_self_approval` to the creator.
- Only a person can lift a circuit-breaker pause. An agent's or the stdio
  operator's `workflows.resume` answers `permission_denied`, and a service
  token gets `403 workflow_circuit_breaker_resume_requires_person`. Pausing a
  workflow its circuit breaker paused now keeps that pause (the response
  reports `status: paused_circuit_breaker`), so pausing first is no way
  around it. Agents can still resume the manual pauses they are allowed to.
- Approve and Deny on the run map open a dialog with the requested tool and
  its exact parameters, and decide the request the dialog showed. If the
  request changed while it was open, nothing is decided: the map refreshes and
  the dialog shows the new request.
- The JavaScript toolchain requires Node.js 26 LTS (26.15.1 or newer, which
  fixes the critical `JSON.parse()` flaw CVE-2026-143945). Node 26 no longer
  bundles corepack, so install it before `corepack enable`.
- Agent access is tighter. The "needs you" feed (`GET /needs-you`,
  `GET /v1/needs-you`) lists approval, form and tool-approval steps only to
  people who also hold `runs.read`, so a custom role with only `runs.start` no
  longer sees the organization's run, step and tool ids. An MCP tool that names
  no permission is now refused instead of admitted; `agent.info` stays open to
  every agent client. Each rejected agent token, on remote MCP or with
  `JANUSLY_AGENT_TOKEN`, writes an `mcp.auth.rejected` audit row with the
  reason and never the token, and remote MCP answers 429 after 20 rejected
  tokens in a minute from one address. With `JANUSLY_TRUSTED_PROXY=true`, every
  per-address limit (remote MCP, SSO start, public status pages) now keys on
  the last `X-Forwarded-For` hop, the one your proxy wrote, so a client can no
  longer choose its own bucket by sending the header itself. A database failure while checking an
  agent token no longer reaches the MCP client; it gets a fixed "temporarily
  unavailable" message and the detail stays in the server log.
- Workflow pause and resume hold up under races. A pause that lands while a
  resume is starting held events stops the rest of that batch; a held event
  whose start fails goes back to the queue for the next resume instead of
  staying stuck, unless the workflow rejects its input, in which case it is
  marked failed so it cannot hold up newer events; and a replay campaign no longer replays an item when the
  workflow's pause state cannot be read. A pause reason that is only spaces
  or control characters is recorded as no reason, and the MCP
  `workflows.pause` tool refuses a reason over 500 characters with
  `invalid_argument`, as the HTTP route does, instead of cutting it short.
- Agent clients: an expired client can no longer be rotated back to life;
  rotating it answers `409 agent_client_expired`, so create a new client
  instead. A 90-day client is no longer refused when its lifetime crosses a
  daylight-saving change. `GET /agent-clients` pages with `limit` (default and
  maximum 200) and the `nextCursor` it returns.
- Run map: the form dialog stays bound to the form it opened. If the step's
  form changes or the step stops waiting, the dialog closes instead of
  sending your answers with the new form, and it no longer reopens by itself.
  An agent lane that holds more than its latest 200 events now says so, and
  the run map's `lanes[].truncated` reports it. The needs-you inbox reads tool
  approvals through an index on the organization.
- While development auth headers are accepted (no identity provider outside
  production, or `ALLOW_DEV_AUTH_HEADERS=true`), the API now listens on
  `127.0.0.1` by default and refuses to start on `0.0.0.0` or `::` unless
  `ALLOW_DEV_AUTH_HEADERS_ON_NETWORK=true`. Those headers let any caller act as
  any user, and before this change an unset `JANUSLY_HTTP_HOST` exposed them on
  every interface. Docker Compose sets both values for its container, whose
  port is published on the host's loopback only.
- The runs list no longer shows another organization's workflow name. A run
  whose document reused a workflow id saved in a different organization took
  that workflow's name, in the API and in the MCP `runs.list`; the name now
  comes only from the run's own organization.
- The run canvas is a live run map. Each step shows its attempts, elapsed
  time and AI cost; a step running far longer than usual gets a dashed border
  and a clock, and a step waiting on you is outlined. The header shows the
  run's AI cost and tokens. From the step itself you can approve or deny a
  tool call, approve an approval step, fill in a form, rerun a finished step
  through the rerun preview, or open a subworkflow's child run. The editor
  shows the same facts for the open run of the workflow on screen. The Agents
  tab now draws a lane for every agent and agent-team step, with its steps and
  tool calls, instead of only agent teams. Both read models are part of the
  versioned API: `GET /v1/runs/{runId}/map` and `GET /v1/needs-you`.
- Workflows can be paused and resumed. Pause (in the workflow list, `POST
  /workflows/{id}/pause` or the MCP `workflows.pause` tool) stops new runs,
  skips schedule ticks and holds trigger events. Versions, schedules and any
  active rollout are left as they are. Resume, which also lifts a
  circuit-breaker pause, starts the held events oldest first. A manual pause
  is never lifted by an automatic resume. Previously the only way to stop a
  workflow was to move it to the trash, which cancelled its rollout.
- Two read models for the run map: `GET /runs/{runId}/map` gives each step's
  status, time, AI cost, a stuck signal, whether it needs the viewer, and
  agent lanes; `GET /needs-you` lists the tool approvals, approval and form
  steps and agent publish requests the signed-in person can decide.
- Agents publish through a gate. An agent saves a draft with behaviour
  fixtures, tests it with writes suppressed, and qualifies it: Janusly checks
  structure, readiness, declared outputs, a recovery contract when the
  workflow writes, credentials, invented tools and secrets written in clear,
  then runs every fixture. Only a passed qualification can publish. A
  read-only change to a published workflow goes live at once; a workflow that
  writes, or one published for the first time, waits for a person to approve
  it, and a draft built on an outdated version is refused. Every failure says
  what to change and where.
- Agents can reach Janusly over the network. With
  `JANUSLY_MCP_HTTP_ENABLED=true`, the executable serves MCP at `/mcp` on its
  public port for agent client tokens, so Claude Code, Codex or Cursor connect
  with `claude mcp add --transport http` and a bearer header. It is off by
  default, refuses tokens in URLs, unknown hosts, browser origins and request
  batches, and in production needs an https web URL.
- External agents get their own credentials. A member creates an agent client
  for Claude Code, Codex or another agent with a capability ceiling (read,
  operate, and the propose, test, publish and report capabilities that later
  tools use), an optional scope of workflows or tags, an expiry of up to 90
  days and a call limit. The token is shown once; rotate and revoke take
  effect on the agent's next call. The agent acts for its creator and never
  holds more than their current permissions, never sees another organization
  or a workflow outside its scope, and every call is audited under its own
  name. The local MCP server uses one with `JANUSLY_AGENT_TOKEN`, and the new
  `agent.info` tool tells an agent what it may do.
- Cancelling a run while an operator applies a semantic recovery decision to
  it no longer fails one of the two with a database deadlock error. The
  decision and the cancellation now take turns: whichever starts first
  finishes, then the other runs against the updated run.
- A live run view no longer shows a step as running after it paused or
  finished. When parallel branches wrote events at nearly the same moment,
  the live stream could skip an event that was stamped earlier but saved
  later, and the step stayed stale until a reload. The stream now follows the
  order in which events are saved.
- The app loads faster: the server sends its JavaScript, CSS, SVG and HTML
  brotli- or gzip-compressed instead of raw. A first Home load now transfers
  about 210 KiB of static files instead of about 800 KiB. The files are
  compressed once at build time, keep their one-year caching and gain ETags,
  so a reload revalidates the page shell instead of downloading it again. The
  OpenAPI document is gzipped as well; other API responses stay uncompressed.
- The success rate, open failures and longest downtime links beside the Home
  health score are at least 24 px tall, so each one is an easier touch target.
- The PagerDuty example that opens AI Studio compiles into a complete intent
  brief. It named the user in a form the brief compiler did not read, so Build
  proposal stayed disabled until the author added the user ID by hand.
- When a run's resource usage response fails validation, the run panel says so
  in its own words again instead of showing the generic unreadable-response
  error.
- The Monthly report PDF recipe starts again. Its PDF step carried a `title`
  field that the PDF tool does not accept, so every run was refused before it
  began. Recipe checks now validate tool inputs the same way saving and
  starting a workflow does.
- In Spanish, the Recover queue toolbar fits on one row with the detail pane
  open, for every menu choice, from a 1280 px window on macOS and from 1310 px
  on Linux, where text renders slightly wider. Sort options read "Más
  recientes", "Más antiguos", "Más graves" and "SLA próximo". On narrow
  screens a queue row's SLA time is no longer cut off: the severity and
  occurrence labels shorten with an ellipsis instead and show their full text
  on hover.
- The interface ships its Inter Tight typeface instead of depending on what
  each machine has installed, so sans text measures the same on macOS and
  Linux. The font loads from the app itself, is cached for a year and swaps in
  after the first paint. Monospace text and characters outside the Latin
  subset, such as arrows and symbols, still use system fonts.
- Cards, rows and callouts no longer mark status with a colored strip on their
  left edge. A warning or critical item in What needs you gets a tinted
  background, a full colored border and a named icon. Metric tiles in Activity
  and Reports show their status as a labeled pill, recent alert outcomes are
  colored by result, and the selected row in Activity, the selected recovery
  candidate, the recovery passport, the queue card and workflow diffs use a
  full border instead.
- Activity lists runs and recoveries as a dense table with kind, workflow,
  step, status, time, run and next action. A recovery sits under its run with
  the workflow name muted. Hovering a row shows every field a column cuts off.
- A workflow's Deployment tools show the latest saved version next to the
  version in production, which stays the baseline while a canary runs and after
  it is rolled back. Promote opens a dialog that compares the latest version
  with the chosen baseline and holds the outcome comparison and the canary
  traffic, minimum sample and success floor before Start canary. The workflow
  list API returns the same production version and rollout for each workflow.
- Scheduled runs follow a workflow's canary like other starts. An active canary
  gets its share of ticks and its outcomes count toward the guardrail, and after
  a rollback every tick runs the baseline. A tick whose canary version cannot
  run is skipped with an audit entry and the schedule continues at its next
  time. A subworkflow call whose canary cannot be read now fails and names the
  rollout and version to fix.
- A scheduled tick retried after a crash or an expired lease keeps its original
  time, so it never starts a second run.
- Admins can make a tool require approval in every workflow (Require approval
  for this tool in every workflow, in the tool inspector). Each call of that
  tool pauses right before it runs, and the paused step shows the tool, its
  exact parameters with secrets masked and where masked values sit, and the
  policy. Approve runs exactly those parameters once; Deny, or no decision
  within 30 minutes, fails the step so it takes its error route. The person who
  started the run, anyone who submitted a form or redrove the step, and, for
  scheduled and webhook runs, whoever saved the workflow cannot decide. The card
  says when nobody else can. HTTP request steps follow the same rule, and a
  listed tool cannot run inside a loop or an agent.
- Quick jump (⌘K) finds runs from a sentence such as "failed runs of
  demo-flaky-ingest since yesterday" or "ejecuciones fallidas desde el lunes".
  It shows what it understood as status, workflow and time chips you can change
  or remove, lists words it did not understand, and pages the matching runs.
  Enter opens a run in Activity. A run with an open failure offers Retry in
  Recover, which opens that failure where Retry still asks you to act; Quick
  jump itself never writes.
- Each row of the runs list (`GET /runs`) now carries `cursor`, the exact
  `before` value for the next page. Paging by `createdAt` could skip runs
  created in the same millisecond.
- Building a proposal with a registered example no longer drops the Reuse or
  Adapt review when the database is slow to write to disk, and Apply no longer
  rejects a reviewed copy for the same reason.
- Failures in What needs you on Home have an Investigate action. It opens a side
  panel that checks four causes for the failed step, network, credential,
  upstream status and a version change, and marks each one Validated, Ruled out
  or Inconclusive with the run it is based on. A cause the stored data cannot
  settle stays Inconclusive. Steps lists the checks in order and Tree shows them
  under the question. When a cause is validated and your role can use recovery,
  Fix in Recover opens the failure in the Recover queue. The checks follow fixed
  rules and work without an AI provider.
- A recovery case's history lists its steps in the order they happened, even
  when two land in the same millisecond.
- The experiment comparison lists metrics by row, with either arm as the
  baseline. Each change says Better or Worse according to whether higher or
  lower is better for that metric. Diff only hides metrics that did not change.
  A notice appears when control and candidate finished a different number of
  examples, and the metrics that then get no verdict are named. Score and latency
  get no verdict when the LLM judge fell back, and score changes under the 5-point
  noise floor get none either. Changes are taken between the values shown, and a
  cost the run did not measure stays Unknown and gets no change.
- The step Inspector has a Test data section that shows the output of the step
  and of every step before it from the open run. Pin a step's output or type a
  mock, then Run this step or Test draft: those steps return the pinned or mocked
  value instead of running, so earlier AI and tool calls are not repeated. Test
  runs never change external systems, never publish a version and do not count
  in reports, recovery or the circuit breaker. The run is marked Test data and
  the canvas marks pinned and mocked steps. Pins come from production runs only,
  stay in this browser tab and workspace, and approvals, forms and routers cannot
  be pinned or mocked.
- Saved step outputs, run events and model-facing copies now also mask values
  under API, access, refresh and ID token fields, `X-Auth-Token`, `Set-Cookie`,
  `Proxy-Authorization`, `credentials`, `passwd` and API secret fields.
- Sandbox and test runs no longer change the success rates routers learn from,
  and redriving one of their failures no longer opens a recovery item or alert.
- Experiments now start from the dataset. Run a comparison has three steps,
  Dataset, Control vs candidate, and Scorer and run, and the dataset form lives
  in the first step. A disabled Run comparison names the missing step and field,
  and selecting that message takes you there. Roles that can only read are told
  so and no longer see the dataset form. Names and references over the API's
  byte limits are flagged where you type them, and a dataset deleted before a
  run reloads the list.
- Login has Forgot password?, which emails a reset link that ends at the
  set-password step. The answer is the same whether or not the email has an
  account, including when the auth server limits how often it sends.
- Settings > Usage now reports input served from cache as a share of all input
  tokens. It used to divide by uncached input only, so it could read 100 % when
  half the input came from cache.
- Recover has a Recovery jobs view beside the queue. Name a paced replay after
  the incident; before it starts you see how many failures and runs it touches,
  the failed steps and later steps that may change external systems, and the
  estimated time. Each job shows live progress and how many replays started,
  could not start or were cancelled, with Abort while it runs and View runs to
  open any run it touched. A started replay is not yet a recovered run, so check
  the runs for their outcome. Janusly shows a notice when a job you have seen
  running ends, even after you leave Recover. These jobs moved here from
  Automation and patterns.
- Solution packs show a Before installing checklist with each required credential,
  its state and how many are ready. Connect opens the new connection dialog with
  the name and kind filled in, and the row turns ready without leaving the page.
  A credential that has expired, has no secret set on the server or is held under
  another kind says so and offers Review, which opens Connections. Install becomes
  the primary action once every credential is ready, and it still installs a draft
  before then.
- Failed actions that go through the platform's shared error toast now show the
  message in your language when one exists, instead of the server's English.
- The AI budget in Settings now meters this month's spend against the limit,
  with the warning threshold marked on the bar. An Off / Limit switch replaces
  entering 0 to turn the budget off. A limit must be at least $0.01 and a warning
  threshold at least 1%. Workflow overrides are table rows with their limit,
  warning, policy and spend, edited in place, and can be set back to the Org-wide
  budget.
- Reports has an Estimated AI cost section for the selected window: the most
  expensive steps and the cost by model, with uncached, cached and output tokens.
  A step opens its run and a model lists its steps. With no usage it says why;
  failed or simulated calls show no cost instead of $0, and simulated calls add no
  tokens. Totals cover the whole window; when a busy window has more calls than the
  steps list reads, the section says how far back the steps reach. Settings > Usage
  links to it, labels its dollars as estimated, and no longer shows "no usage" while
  its read is loading or after it failed.
- Permission grants is one matrix with permissions in rows and roles in
  columns, a filter, and one Save for every edited role. Cells that differ from
  the built-in default are tinted. If only some roles save, the panel says which
  failed and keeps their edits to retry. Switching workspace during a save stops
  it, so grants never land in the other workspace, and the panel reports which
  roles saved.
- A custom role named `constructor` or `__proto__` no longer crashes the
  permissions panel.
- Revert to defaults now appears on built-in roles that have saved changes.
- Rerun a run from any step that ran, from the Timeline tab. Earlier steps reuse
  their saved outputs, so nothing before the step repeats. The step's input is
  edited beside the original, the steps with side effects are listed before you
  confirm, and the run sheet links the new run to its source run. A step behind
  an approval reruns from that approval when anything after it can write.
- Suggest fix now opens with the failed step, the attempts and whether AI is
  connected. Without an API key it says so and leads with Replay in Lab; Review
  evidence still shows the deterministic evidence, with no patch. Once a
  suggestion is under way, the dialog shows Patch, Validate and Apply, and marks
  Validate done only after a sandbox run passes.
- Build can compare versions on the canvas. In Versions, pick two versions and
  choose Open on canvas, or use Compare draft to check unsaved edits against the
  version they started from, including when only one version is saved. Steps and
  paths are marked new, modified or deleted, a counter steps through each change,
  and each one shows its before and after JSON with secrets masked.
- Run detail is one sheet. Its header shows the workflow, the actions and a data
  row with status, duration, start, version, trace and run ID, and it stays in
  place across the tabs Overview, Timeline, Events, Agents and Ask. Timeline now
  groups this run's attempts by step on one time scale and marks retries; the
  event list moved to Events, and the conversation with Janusly to Ask, where it
  survives a look at another tab. View timeline is gone in favor of the tabs,
  Cancel run only appears while a run can still stop, and a Close button returns
  to the activity feed.
- Recover is now a list and a detail side by side. Filters stay above the queue,
  the failures sit on the left and the selected failure on the right, each pane
  scrolling on its own, so moving with J/K keeps both on screen and the action
  bar in view. Actions are grouped: Suggest fix, Retry and Replay in Lab; Copy
  error and Export; Close without recovery.
- The recovery queue groups failures by cluster by default, with a switch to All
  items. Each cluster shows its signature, category, occurrences and affected
  workflows, plus Investigate, which opens the fix for every open failure in the
  cluster, and Replay cluster, which starts a recovery job after its preview.
- Home's Operator prompt is now one compact field at the bottom of What needs
  you, and answers open in a side panel instead of pushing Home down. The panel
  links the run the answer is based on and opens its recovery case in one click.
  Without an AI provider it says so and shows the root cause, failed step, error
  and next action, with the full report one click away. A question typed on Home
  with no draft loaded now answers about the most recent open failure instead of
  sending you to AI Studio. The five suggested questions moved to the panel.
- Templates now filters recipes by category, with a chip and a count for each
  category in the catalog, and shows them in compact three-column cards whose
  icons trace each recipe's steps. Solution packs moved to a Packs view next to
  Recipes on the same page; the search covers both, and each view's count
  follows it.
- Build shows a workflow's problems on the canvas. The Flow map card has a
  Problems chip with the count, workflow-level problems appear in a band above
  the steps, and a step with a problem has a dot on its corner. Each one opens
  what needs fixing: the step, the path, the Outputs section or Versions.
  Outputs and Versions problems also open from the Problems tab, whose count now
  lists a problem reported by two checks once. Add step no longer overlaps the
  Flow map card in Spanish.
- Retrying on Network errors now covers connection refused, connection reset and
  DNS failures, and retrying on Timeouts covers deadline exceeded. A policy that
  ignores `network` now stops retries for those failures too. A write-side MCP
  tool no longer retries after a failure, even with no retry filter: replay it
  from the failure instead. The recovery dialog describes these failures the
  same way.
- Closing a failure without recovery now shows its workflow, step and
  occurrences and requires a short reason. The reason is saved to the audit log
  and appears in the audit log's details.
- Workflow rows open with a click and keep delete behind a ⋯ menu. Move to
  Trash happens at once and its toast offers Undo for six seconds.
- Active and Trash are now a segmented control with counts above the workflow
  list. Deleted workflows appear in the same table, with their expiry date and
  Restore.
- New workflow opens a menu with Describe it, Start blank and Use a template,
  selectable with keys 1 to 3. The empty list shows the same three choices.
- Activity shows its sections as tabs: Runs, Recover with the number of open
  failures, Agent activity and Reports.
- Reports shows recovery trends for the last 7, 30 or 90 days: recovery KPIs,
  the activity heatmap, failure clusters, model calibration, AI spend, and
  Recovery validation and the Value dashboard with Markdown and JSON exports.
- Home keeps only what needs a decision now: the collapsed Insights and history
  section is gone, replaced by a Today strip with today's runs and success, open
  failures and pending approvals, plus the Operator prompt and a link to Reports.
  An AI budget banner appears only at the warning threshold.
- Build opens with the sidebar collapsed to a rail for more canvas; the flow
  name and version move to the top bar.
- Connections is now a table with type, health, the workflows known to use each
  connection, last used, expiry and owner. A header counts connections that are
  expiring or expired, with errors, and unused for 30 days. Long lists now scroll
  when Settings is opened directly.
- The Build panel opens on Step, Workflow and Problems. Its section tabs moved
  to the top bar, and Generate, Explain, Review and Fix sit on one line that
  fits in English and Spanish.

- Canvas connections drop the repeated "default" label; named branches show a
  pill on the connection.

- A failed step on the run snapshot keeps its full title, shows its error in
  one line, and links to its item in the recovery queue.

- Run events opens on the latest failed run, with a run picker, and the
  breadcrumb reads Activity › Run events.

- Empty states end in a primary button instead of text that reads as a label.
- The Settings breadcrumb names the open pane, such as Settings › Access, and
  the pane follows its link: pasting a link, Back and Forward now change what
  is on screen.
- Find a setting cards show live status, such as 0 alert policies · 1 failure
  pattern. Attention dots in the Settings rail explain their reason on hover
  and to screen readers.
- The Home health score lists what drives it: success rate, open failures and
  longest downtime, each linking to where to act.

- Revoking a connection lists the workflows that use it and, when there are
  any, requires typing the connection name. If the list cannot be loaded, the
  dialog says so and still requires the typed name. A revoked connection now
  leaves the inventory without a reload.
- Rotate secret no longer crashes the Connections panel when a workflow uses
  the connection; its preview lists those workflows by name.
- The pending setup step is a row in What needs you with its progress, not a
  separate card repeating the next action.

- The recovery queue filters fit one toolbar row: search, status chips with
  counts (All, Open, Retried, Closed), and compact Owner, Severity and Sort
  menus. Organization totals show on the chips while no other filter is on,
  and the list starts about 140 px higher.
- Solution pack buttons keep a readable label. Under Install, a pack now names
  the credentials to connect before running it, or says that your role can't
  install or run packs.
- AI Studio has a smaller header and a horizontal 1-2-3-4 stepper that marks the
  current step.
- The Tools catalog fits one screen: tools are grouped by namespace in a
  three-column grid, filterable by Read-only, May change external systems and
  Installed. Install state now survives a reload, and a tool's description and
  Install action open from its row.
- Each view has one header row with its section title and tabs; descriptions
  moved to a tooltip on the title, so content starts about 110 px higher.
- Headings that receive focus for screen readers no longer show a focus ring
  when a page opens.

- The language selector in the account menu is a compact row like Theme and
  Density, and the canvas zoom controls follow the dark theme.
- Buttons keep their icon and label on one row across the product.
- The Workflows list is a table with labelled Name, Status, Open failures,
  Health, Last run and Version columns. Open failures counts the flow's open
  dead letters, the run count moves under Last run, Health shows the change
  since the current version once enough runs exist, and header sorting replaces
  the Recent / Name / Failed first switch. Clicking the health score now opens
  its breakdown without leaving the list. `GET /v1/workflows` rows add
  `openFailureCount`, `lastRunAt` and `currentVersion`.
- Recovery failures open with a one-line cause such as "Host
  demo-ingest.invalid does not resolve", a cause chip and whether a retry can
  help; the raw error JSON stays collapsed below. DNS and connection errors from
  the Go runtime now cluster under Network instead of Other, and DNS failures
  get their own "DNS lookup failed" signature.

- Workflow generation audits retain bounded first-draft issue codes even when
  a repair succeeds, without storing model drafts or prompts.

- Local and hosted acceptance now share the frontend vulnerability audit;
  `make verify` uses a fresh, isolated PostgreSQL 18 project, applies the
  baseline twice, and cleans only resources it owns.
- `/healthz` remains process liveness while `/readyz` performs an opaque,
  bounded database readiness check suitable for routing and Railway
  healthchecks.
- Operator CLI traffic uses one bounded fixed-origin client with same-origin
  redirects, response limits, strict JSON, encoded paths, and explicit token
  precedence.
- Private metrics can be qualified across the same isolated network boundary
  required by a separate Alloy collector without publishing the privileged
  listener or contacting Grafana Cloud.
- Container, PostgreSQL, observability, and optional provider images are pinned
  by digest; CI Actions are pinned by commit. `make supply-chain` produces
  checksummed BuildKit provenance metadata, a saved image, and an SPDX 2.3 SBOM
  using digest-pinned generators. The evidence remains unsigned and local.

- Contextual authoring prefills release obsolete compilation/proposal loading
  and restore input focus without interrupting an in-flight Apply.

- **CSV files that do not use commas.** `csv.parse` and `csv.fetch` accept an
  optional `delimiter`: `,` (default), `;`, `|`, or a tab, written `\t`. Two
  answers change for saved workflows, and both now fail `require_ok` steps and
  `for_each` items. A file with a header row that reads as one column and
  contains `;` or a tab is an error that names the option, in both tools; set
  `delimiter: ","` if it really has one column. `csv.fetch` answers `ok: false`
  when no data row has the header's number of columns, which includes an empty
  export that ends in a line such as `No records found`.
- The Builder keeps a saved tool input as it is when its field is focused and
  left without an edit. A tab or a line break used to be lost there.

## New baseline — 2026-08-03

- Janusly is now a root-level Go module with a standalone React frontend in
  `/web`.
- Production ships one `janusly` executable that serves React, the public API,
  workflow execution, and maintenance loops.
- PostgreSQL 18 is the only supported database version. New installations use
  one fresh baseline migration and cannot upgrade databases from other schema
  generations.
- Runtime configuration uses `JANUSLY_*` names, with `JANUSLY_ENV=production`
  as the single production gate.
- Docker Compose contains Janusly, PostgreSQL 18, and optional Ollama services.
- CI validates frontend, backend, PostgreSQL 18 integration, the single-runtime
  browser journey, and provenance-bearing artifacts.
