# Web frontend

The React 19 application lives in `/web` as a standalone pnpm project. It uses
Vite, TypeScript, Tailwind CSS, Vitest, and Playwright.

Production requests are same-origin. The `janusly` executable
(`rust/crates/janusly-server/src/webdist.rs`) serves the embedded
bundle with SPA fallback, one-year immutable caching for hashed `/assets/`, and
`no-cache` for the HTML shell and top-level files. Vite proxies API paths to
`127.0.0.1:3001` during development.

The production build writes a `.br` and a `.gz` sibling next to every text file
in `dist` (`web/scripts/precompress-plugin.mjs`), skipping any sibling that is
not smaller than its source. The executable embeds them and serves the encoding
the browser accepts, brotli first, with `Content-Encoding`,
`Vary: Accept-Encoding`, the original `Content-Type` and a strong ETag for each
representation. Nothing is compressed per request. Fonts and images are served
as they are, and range requests get the uncompressed bytes. The extension list
lives in the plugin (`web/scripts/precompress-plugin.mjs`) and in
`rust/crates/janusly-server/src/webdist.rs` (embedded at build time by
`rust/crates/janusly-server/build.rs`).
A first Home load moves about 210 KiB of static assets instead of about 800 KiB.

API responses are not compressed. They are dynamic, cookie-authenticated and
often put tenant-controlled input next to tokens or credentials, which is the
pattern BREACH exploits, and SSE streams must flush frame by frame. The one
exception is `GET /v1/openapi.json`: it is public and static, so the process
gzips it once and serves it the same way.

The operator-visible build stamp is injected into the no-cache HTML root and
read by the browser from that document. It is not compiled into hashed JS:
building unchanged frontend source for a new commit must not invalidate every
asset or make gzip budgets depend on the commit ID. The `janusly` binary's verified
commit/tree provenance remains the authoritative runtime identity.

The Axum browser boundary (`rust/crates/janusly-core/src/headers.rs` and
`rust/crates/janusly-server/src/lib.rs`) applies the CORS allowlist and defense-in-depth browser
headers to API, SPA, and public responses: CSP, frame denial, MIME sniffing
prevention, a bounded permissions policy, and a referrer policy. New browser
methods must also be added to the explicit preflight method list.

The application has one i18n boundary under `web/src/i18n`, one workflow store,
and error boundaries around major workspaces. Accessibility, localization,
browser behavior, bundle budgets, and zero-console-error E2E are acceptance
requirements.

Native React `rules-of-hooks` and `exhaustive-deps` are lint errors. Negative
fixtures prove both rules execute. The stable translator reads a subscribed
runtime locale outside React; a memo that invokes it indirectly must retain
locale invalidation, documented locally when the dependency analyzer cannot
see through that helper. Other missing dependencies are fixed at the hook
boundary rather than hidden with a broad lint exclusion.

New contract-first surfaces use `contractApi` with operation types and
response guards generated from `contract/openapi.json` (see "Browser validation"
in `docs/architecture/api-contract.md`). Authoring additionally checks, in
`web/src/lib/authoring-contract.ts`, that a proposal's workflow can open on the
canvas and that an applicable proposal has complete bindings before it can reach
Apply. Apply also
binds the duplicated intent/recovery contracts and qualification flags to the
exact workflow snapshot, dynamically loading the full strict Recovery Contract
validator only when a reviewed proposal carries recovery policy. The validated
snapshot is cloned before confirmation and catalog refresh so shared UI state
cannot change the object copied into the canvas. Optional experience provenance is
also bound to the draft/catalog and exact source version. A REUSE/ADAPT Apply
revalidates the reviewed receipt and comparison snapshot through the existing
proposal endpoint after confirmation/catalog refresh. A changed source, graph,
consent or canvas blocks copying instead of accepting a new proposal or requesting
generation. Legacy proposals without a source-bearing receipt keep their existing
Apply path. Source Apply supplies its ownership signal to catalog and receipt
reads, bypassing the API wrapper's short dedup window. An expired owner discards
read errors as well as results; aborting the client request does not prove the
server cancelled work. Save and Run remain separate actions.

Saved-version history offers an optional example registry only after a consented,
scoped read succeeds and the operator has AI and workflow read/write grants.
Before that protected read, the UI reads the existing public org-config surface
with the same ownership signal and requires explicit tenant authoring/memory
consent plus the workflow-vector kind. Missing, malformed or disabled consent
hides the registry without making a denied registry request during ordinary
history use. This is UI admission only: the server still independently checks
process gates, permissions and transactional consent on every registry command.
Registration selects an exact immutable history version and explicitly compiles
and reviews an example brief; neither the current draft nor a prompt/graph is
sent to the registration endpoint. Register and Withdraw are explicit mutations.
Disabled consent stays hidden, and failures never grant consent or report success.

Experience review labels REUSE, ADAPT, GENERATE and ESCALATE separately from the
completion/fallback status. It shows the closed reason/policy, exact source
workflow/version for copies, and unknown outcome evidence. The optional name
field requests only `workflow_name`, bounded to 200 UTF-8 bytes; editing it
invalidates the previous proposal and requires a new explicit preview. It never
changes executable graph authority, automatically proposes, or applies work.
An in-flight Apply disables the name input and keeps its detached snapshot.

Saved-version history also observes context changes synchronously. A transient
identity, workflow, saved-state, navigation or authoring grant change aborts its
old page and suggestions and starts a fresh read, even if React batches a return
to the same visible scope. Old success/error paths cannot populate or unlock the
new history snapshot. Client abort remains local result invalidation, not proof
of remote cancellation.

A picked pair of versions, or the draft against its source version, opens over the
author canvas as a read-only merged graph (`VersionCanvasCompare`, loaded on demand).
It reuses `computeWorkflowDiff`, marks steps and paths as new, modified or deleted,
and masks secrets in the before and after JSON as the field diff does. The history
panel or the version ribbon owns it through a portal, so leaving the workflow closes
it (the panel also closes it on leaving the tab), and `canvasCovered` turns off the
covered editor's keyboard edits while it is open. One comparison covers the canvas at a time: `useCanvasCompareOwner`
hands it to whichever surface opened it last.

The version ribbon along the bottom of the author canvas (`VersionRibbon`) reads
the latest three saved versions, plus the version on the canvas when it is older.
It follows the panel's ownership except navigation, since it stays mounted with the
canvas, and it reads nothing while the canvas is hidden. Each chip names who saved it
and how; the version on the canvas is outlined and an unsaved draft, or an AI
proposal drawn on the canvas, is dashed cyan. A chip opens its version through the
panel's unsaved-work guard (`useOpenVersion`); "Compare any two" picks two chips,
the draft included, and opens `VersionCanvasCompare`. A failed read hides the
ribbon; Version History reports it. The canvas places a footer through
`WorkflowCanvas`'s `footer` slot, which lifts React Flow's bottom controls by the
footer's height. Chips name people by their short name ("Ana R."), keeping the full
name in the tooltip and for screen readers.

Each step on the canvas (`WorkflowStepNode`) shows what it does, its title, the exact
call in mono and who last changed it. `lib/step-anatomy.ts` reads the class from the
step's type and config: a tool step is Reads or Writes from the tool catalog's
`writeSide` (neutral until the catalog loads), an HTTP step from its method, an MCP
step always writes, an agent reads only unless `allowWriteTools`, and a step every
path reaches only on error reads On error. A step whose tool the organization's
`tools.approvalRequired` lists carries "needs approval". `lib/node-authorship.ts`
credits each step to the oldest version of the unbroken run, ending at the canvas
version, in which its type, label and config were what they are now (position is not
a change); `useStepAuthors` reads up to four pages of history and leaves a step
unattributed rather than credit the oldest version read. A step edited on the canvas
reads as the viewer's draft. Both reach the nodes through `CanvasStepFactsContext`, so
the projections stay locale- and catalog-free.

The flow runs left to right. `layoutSteps` places a step without a stored position in
its longest-path column, level with its first placed parent; a step reached only by a
downward path (on error, or a branch's "no", read by `routesDown`) sits under its
parent, and both leave through the bottom anchor. A path that only tests its own
step's `output.result` is labelled yes or no; other conditions keep their expression.
In observe mode the handles stay laid out but hidden: React Flow measures them to draw
the paths.

The authoring controller and source Apply lose ownership on the first identity,
organization, canvas, navigation or grant change, even if the store returns to
its original values before React paints. Registry results use the saved-history
scope instead: they target immutable versions, so draft canvas edits do not
discard a typed or compiled example. Consent/source resource invalidations expire
registry results, source Apply, a pending preview and an experience-bearing
proposal; an ordinary proposal and Explain/Review/Fix results keep their
canvas-owned lifecycle, and the capability catalog is re-read. Leases are disposed on terminal paths; this is local
result invalidation, not a claim that an already-delivered mutation was cancelled.
The controller observes store transitions synchronously, so a transient identity
change cannot restore an old proposal or capability read. A generation-owned
catalog refresh cannot be populated or unlocked by an older response. Expected
Apply hydration remains valid; resource refresh never substitutes an Apply snapshot
or releases its loading early. Unmount disposes both store and tag observers.

Successful HTTP responses with unreadable bodies are errors, not empty success
objects; cancellation remains `AbortError`. A genuinely empty body remains
compatible with bodyless endpoints. Non-success responses retain their HTTP
status even if error details cannot be read. Before polling mutates run state,
`src/lib/run-status-contract.ts` runs the generated `/status` guard and checks
the invariants the store depends on: every row echoes the run, node and event
ids are unique, and the event cursor is present exactly when more pages exist.
Malformed snapshots leave the previous projection intact; stale requests are
discarded before validation. A later valid poll can recover normally, and
refreshing the latest event page never rewinds already-loaded history. A
snapshot can predate a live stream event applied while it was in flight, and
polling stops once the stream is live, so a node that changed after the request
was sent keeps its live state, and terminal node states never regress. Every
status load is its own request, never one the API client shares: an answer
older than the reopened run would rewind a step the stream does not replay.

Recovery AI patch and explicit playbook-use responses cross the generated
guards and then `web/src/lib/recovery-patch-contract.ts` before entering dialog
state. The envelope must carry at least one suggestion the dialog can label and
a recovery passport whose failure signature matches the locally derived
incident; fallback and playbook suggestions keep their fixed confidence.
Persisted workflow identity is added only when absent; an explicit foreign
identity is rejected rather than rewritten. Playbook responses must also match
the requested active playbook, workflow and signature. Evidence is re-scrubbed
once at this HTTP boundary, and the React views consume only the projected read
model. The manifest no longer admits the legacy envelope without `suggestions`,
so there is no legacy projection. Do not add UI for response fields that no
current server route produces.

Snippet insertion imports only the pure insertion helpers and ID prefix; the
built-in recipe catalog and lookup are separate. The menu reads actual built-in
and tenant snippets from the existing API; importing it does not construct a
second unused recipe index. The original library exports and recipes remain
available to explicit catalog consumers.

Live browser validators use `src/lib/schema-lite.ts`, a `zod/mini`-shaped subset
held to Zod by a differential test. Schemas production never reaches keep the
tree-shakeable `zod/mini` entry point.
They must preserve the same strict-object, bound, default, transform, and
refinement semantics as the API contract; do not trade validation coverage for
bundle size. Read-only UI imports shared enums, constants and pure insertion helpers from
separate `*-values` modules; the original contract modules retain and re-export
those values alongside their unchanged validators. Type-only references do not
initialize validators. The metadata editor imports its own `workflow-metadata-schema`
validator without the unrelated collection-write bodies. A pure annotation on an outer schema factory does not
prevent evaluation of effectful argument expressions such as `.check(...)`.
Semantic recovery response parsing lives in
`web/src/lib/recovery-case-contract.ts` and shares the lazy
`recovery-contract` chunk with the workflow recovery validator. It keeps the
case invariants (row echoes, candidate hashes, the approval binding); the React
panel consumes only that read model. Authoring guards are loaded
on demand by workflow commands, keeping the default app workspace below its
immutable budget without weakening the final Apply boundary.

The canvas keeps React Flow identity separate from optional persisted DAG edge
identity. `workflowToGraph` uses a unique local id even for malformed historical
duplicates, carries the original id in edge data, and `getWorkflowJson`
round-trips that original value. Never silently replace a persisted edge id
with an array index: validation and recovery evidence may refer to it.

Recovery queue handoffs bind selection and focus to the requested dead-letter
identity, even when that row is outside the current filtered page. An earlier
clicked row or cached off-list detail must never stand in for a new request.
The panel waits for the exact detail or an explicit not-found result before
focusing it; a queue-level handoff focuses the queue heading. A new handoff
exits bulk selection, while a deliberate row click or keyboard selection
supersedes a pending handoff.

The versioned DAG's inline `metadata` is a closed descriptive shape
(`description`, `tags`), not a generic extension bag. Operational metadata uses
the dedicated workflow-metadata API. Run-snapshot guards validate this shape,
the DSL version, recursive inputs, outputs, finite positions, and edge fields
before hydrating the canvas; malformed historical or proxy data is rejected as
a whole instead of being partially rendered.

Do not add a second frontend project, root package workspace, production API URL
setting, or separate production web process.

Workflow and recovery substring search share `web/src/lib/text-search.ts` with
the Rust API boundary (`rust/crates/janusly-core`). The raw input remains visible, while only a valid,
Unicode-bounded term is debounced and sent. Short in-progress terms show neutral
guidance rather than issuing a database request; overlong or control-containing
terms show inline validation. This keeps browser behavior and direct API clients
consistent without counting UTF-16 code units as characters.

Shared runtime guards (`isRecord`, the nullable/optional string guards,
`hasOnlyKeys`, `isStringArray` and the primitives the generated guards compose)
live in `src/lib/guards.ts` only; `scripts/check-duplicate-guards.mjs` (part of
`pnpm lint`) rejects a second definition of any function it exports, whatever
its casing. The generated response guards in
`src/lib/api-guards/` (one module per guard, no barrel) compose the primitives
defined there and are passed to `contractApi` as its `guard` option (see
`docs/architecture/api-contract.md`). The `/org/config` payload has one
reader, `src/lib/org-config-model.ts`. AI Studio and the Inspector load
lazily like every other tab panel: `src/components/panel-loaders.ts` holds one
dynamic importer per tab, `RightPanel` builds its `lazy()` components from
them, and `WorkspaceSectionNav` reuses those importers on hover/focus. It is
the panel's header row on every tab except the canvas tabs. The
`authoring-workspace` group also contains shared dependencies, so its code can
load before an authoring panel mounts. `lazy()` defers mounting, not necessarily
transfer; a second destination-level preload effect is unnecessary. First-open
navigation uses the Suspense fallback if its import is still pending. Small helpers
shared only by lazy list surfaces are coalesced in `lazy-ui`; recovery-only models,
status primitives and evidence helpers are coalesced in `recovery-ui`. Neither
group belongs on the cold shell path. This avoids one gzip/import boundary per
micro-module without merging the independent panel chunks operators navigate to.
Stylesheets follow the
chunk that renders them: a rule whose classes are owned only by lazy-loaded
components lives next to its owner (`<Component>.css`, or `<folder>/<folder>.css`
for a split panel such as `recovery-dialog/`) and is imported by that component,
so Vite emits it with the lazy chunk; `src/styles/*.css` keeps only what the
shell and eager panels use. That cut the eager `index.css` from 41 to 25 KiB
gzip (2026-09). When adding styles for a lazy panel, put them in its adjacent
sheet; `scripts/check-css-classes.mjs` still requires every class to have a
production owner wherever the sheet lives. No surface marks status with a
2-6px strip on its leading edge; `src/styles/no-leading-accent.browser.test.tsx`
resolves every stylesheet rule and renders the status screens to enforce it.
`RightPanel` and `AppWorkspace` are memoized, and the shell's derived counts
are memoized on their inputs, because the shell renders on every store tick.
Dialogs normally get Escape from `useDialogFocusTrap`'s `onEscape` option.
Recovery keeps its state-specific Escape guard so in-flight saves and rejection
feedback cannot be bypassed. It retains focus on its dialog root when an
asynchronous step replaces the active button; Tab and Shift+Tab stay within the
modal, including busy steps with no enabled controls. The initial Generate
action may receive focus, but the validated Apply action never gains focus
automatically after a sandbox response.
Every product action is the `Button` primitive (`components/ui/Button.tsx`):
`size="sm"` for inline row and toolbar actions, `variant="primary"` for the
one action a surface leads with, `variant="danger"` for destructive ones,
`size="icon" variant="ghost"` for icon-only controls, and `aria-pressed` for
toggles (the primitive styles the pressed state). The legacy `small-command`
and `icon-button` classes are gone from buttons; raw `<button>` remains only
for non-action semantics — tabs, radios, list rows, chips — that carry their
own component styles. Action menus use `Menu` (`components/ui/Menu.tsx`): arrow
keys, Home/End and optional single-key shortcuts move or select, Escape and Tab
close and return focus to the trigger, and fixed positioning keeps the menu
visible inside tables that scroll.

## Shell chrome

`ShellSidebar` lists only the four destinations with their ⌘1–⌘4 shortcuts; Home
shows the number of decisions waiting on the viewer (`GET /v1/needs-you`, read once
by `useNeedsYou` for viewers who can open Home and shared with Home's inbox) in
place of its shortcut, and away from Home the top bar repeats it as the amber
"N need you" chip that opens Home. On Home the sidebar pins a Working now card:
agent clients that called in the last day (last call, or read-only when no granted
capability writes; `agents.read`) and the active run count (`runs.read`). Recovery is
reached from Activity's Recover section. There is no status bar: the operator
stream, open dead letters and active runs sit in the account menu's footer, and
`/` opens Quick jump.

The shell is CSS-responsive around the 760 px `MOBILE_WORKSPACE_QUERY`. From
761 to 1100 px the sidebar folds to a 72 px rail of icons that keeps each shortcut
and Home's count (labels stay the buttons' accessible names) and hides the Working
now card; the top bar's "N need you" chip and Quick jump shrink to icon (and
count). At 760 px and below the sidebar is a drawer opened by the menu button that
`Layout` renders inside the top bar, which stays one row with ellipsized crumbs and
an avatar-only account menu; the Builder bar takes two rows (where you are with
its menus, then the four actions). Popovers in the chrome close through
`useDismiss` (a press outside or Escape).

The Builder (`inspector`, `ai-studio`) has no sidebar and uses the full width.
Its right rail (`.workspace-panel`) is a full-height 440 px column with a 1 px
left border and the surface background; the sections at the top of a rail
panel (`.panel-stack > .we-card`) lie flat on it, divided by a rule. At 1100 px
and below the Builder keeps one screen: the canvas takes the remaining height
and the rail docks under it with its own scroll, as a bottom sheet on a phone.
The minimap is hidden there and over a drawn proposal.
`BuilderTopBar` shows `Workflows › name`, a chip for what the canvas holds
(`v4`, `Draft · v4`, `+ N proposed changes` while a proposal is drawn) and the
actions Validate, Test draft (`POST /runs/draft-test`, validation mode, so
writes are skipped), Save as vN and Run. Save names one past the newest saved
version the store knows (`newestSavedVersion`, fed by open, save and the version
ribbon's read). Readiness, the workflow score, sandbox/production mode and the AI mode live under Workflow details; the
readiness check keeps running from the bar and feeds the canvas and Problems.

## Routing

The workspace URL is a hash route owned by `src/lib/route.ts`: `#/<tab>` for
a tab, `#/runs/<runId>` for one run's page, `#/recoveryCase/<id>` for one case, `#/runs/dlq[/<deadLetterId>]` for
the recovery queue (heading or one failure), `#/runs/day/<YYYY-MM-DD>` for a
day filter, `#/operations/<section>` for an Operations sub-section and
`#/publishRequests/<id>` for one agent publish request. Hash
routing keeps the served bundle one static document, so no server rewrite and
no API path can shadow it. The store writes the route when a tab or case
opens (`setActiveTab`, `openRecoveryCase`) and never clobbers a richer route
for the same tab; `useRouteSync` writes the restored tab on a cold load with
no hash and adopts browser navigation (back, forward, a typed hash) through
`applyRoute` without writing it back. The navigation buses — recovery-queue
focus, day focus and the Operations section — spell their requests as routes
and read them back on mount (consume-once), keeping a live `CustomEvent` only
for consumers already mounted; the DOM-focus buses (authoring problems,
resilience) stay events because they are not navigation. `?deadLetterId=`
from alert notifications remains a supported alias of the dlq route.

The shell presents four stable top-level task spaces: Home, Workflows,
Activity and Settings. A routed section remains visible as location context
even when it is intentionally omitted from the compact section rail: the top
bar renders destination then section, and the rail introduction names the
exact section with its own helper copy. For example, `#/recover` reads as
Activity / Recover, and a recovery-case route resolves to the same Recover
context. Reloading or browser navigation must preserve both the route and that
context; grouping a section never makes its deep link anonymous.

Activity shows the tabs Runs, Recover (with its open count), Agent activity and
Reports, each filtered by the permission that opens it. Reports (`#/reports`,
`recovery.read`) is a lazy panel with a 7, 30 or 90 day window. KPIs, failure
clusters and the Value dashboard read `/recovery/metrics` and `/dlq/clusters`
for that window behind `dlq.read`; windowed Recovery validation and every export
need `reports.read`; the heatmap, ledger and wins come from `/recovery/home`,
whose 90-day heatmap the panel narrows to the window. An operator without
`dlq.read` or `reports.read` reads those reports from the same `/recovery/home`
sections, which `recovery.read` allows: fixed at 30 days (90 for the heatmap),
with no window control and no exports. Model calibration and AI spend
are not windowed: their endpoints have no window parameter. A heatmap day opens
Recover through `#/recover/day/<YYYY-MM-DD>`.

Activity also lists Publish requests (`#/publishRequests`, `workflows.read`), a
lazy panel over the `/v1/publish-requests` routes; one request's detail is a
second chunk. Whether the viewer may decide comes from each request's `viewer`
field, never from client-side role rules. The pending list polls every ten
seconds while the page is visible, so a request an agent opens appears without
a reload. The detail reads with its own abort signal: a reload right after a
refused decision must not get the request dedup's copy of the previous read.

Estimated AI cost in Reports reads `GET /v1/usage/costs` behind `runs.read`, the
permission of `/run/usage`, and hides without it; an operator without `dlq.read`
has no window control, so it stays at 30 days. Totals and cost by model aggregate the
whole window in SQL through `usage_events_org_metric_created_idx`, so they match
Settings > Usage. Only the steps list reads the newest 10,000 in-run calls, and when
that cap applies it states the oldest time it reaches. Stored `inputTokens` exclude
cache reads and cache writes, so they are the uncached count. A call with no
recorded cost, such as a failed attempt, keeps a null cost; a simulated call adds no
cost and no tokens. A step whose run is gone shows no link. Selecting a model
re-reads only its steps. Settings > Usage links here in every state, and shows
loading and a failed read apart from an empty window.

The Runs tab lists the activity feed as a virtualized table of 44 px rows.
`groupActivityFeed` places each recovery under its run, with a muted workflow
name, when the active filter keeps that run; otherwise the recovery stands alone.
Each row has one button, stretched over the row, so a row is one tab stop; its
title carries every field a cell can truncate. The header row sits outside the
scroll container, because `useVirtualList` sizes the scroll range from the rows
alone, and cells carry `aria-colindex` because an empty step cell is not
rendered. Below a feed width of 960 px the row folds into two lines and the
column headers stay available only to assistive technology.

Opening a run on Activity shows that run's own page (`RunWorkspace`) in place
of the list, without the workflow snapshot; the snapshot canvas
(`RunObservationWorkspace`) stays on the Reasoning view. `openRun` pushes
`#/runs/<runId>`, and `useRunPageRoute` keeps the hash and the open run in step:
once the tenant is ready a linked run opens, browser navigation to a run page
opens it and back to the bare list closes it (focus returns to the list), and
an open run on Activity writes its own hash; a rerun or fork that replaces the
run on its page adds a history entry. While the hash names a run that has not
loaded, the page waits instead of showing the previous run, a run that answers
after Back or Forward moved the page stays closed, and a run that fails to open
puts the hash back on the run on screen. Opening a run moves focus into its
page, and A and D also wait a second after the waiting steps change. The top bar names the run last in the breadcrumb, where
Runs leads back to the list; the page hides the Activity section tabs and sits
on the plain page color. `RunsPanel` owns the header (`RunSheetHeader`) and its
dialogs, so they stay available on every tab; `RunWorkspace` owns the tabs
Overview, Timeline, Steps, Events and Ask and lays both out through
`renderSheet`, and changing the run returns to Overview. The header reads the
shared run map feed for who started the run (a system start is named after its
trigger), the version it runs and who saved it; it shows the status as
"Waiting on a person" with the time left to the soonest deadline (as the
deadline ring reads it) while a step waits for one, labelled actions, and one line for the mode, elapsed time
and trace, which copies on click.

A waiting run's decision (`RunDecisionPanel`) sits in a 460 px column beside
every tab once the page is at least 1040 px wide and above the tab content
below that. On the run page, A and D press Approve and Deny of a lone tool
approval while focus is inside the page and not in a field or dialog; the
handler lives on the page, so nothing is intercepted elsewhere. Open in inbox
goes to Home. It asks the same question as the inbox:
the step, the question, the deadline ring, Approve and Deny right under it and
what the deadline does. A tool approval adds "How it got here" from
`GET /v1/needs-you/tool-approvals/{approvalId}` (who asked, why the workflow
held the call, who may decide and who may not, and what follows), the exact
call in mono on navy with hidden values marked in place, the step's write
attempts from the map, and the agents that only read the run. The decision is
bound to the digest of the read that rendered the parameters; until the read
answers, the run row's requesters keep the viewer from deciding their own
request. Other waits keep their resume, form or automatic action. Recover lists
the same blocks.

Timeline (`RunActorLanes`, a lazy chunk) draws one lane per actor on a shared
time axis, projected purely by `src/run-actor-lanes.ts` from the loaded events,
the `run_nodes` rows, the run map and `GET /v1/runs/{runId}/activity`: the
system (trigger, steps it ran by their snapshot label, and the next pending steps past the now-line),
each agent step, People, every agent client that acted or watched through MCP,
and Janusly AI. Run-scoped MCP calls read as what they did ("read the run",
"read status"); other tools keep their name. A live run gets a labelled now-line. A step that waits for a
person leaves the system lane at its wait: the wait sits in the People lane
with its deadline ring, decider count and minutes left and moves focus to the decision; a write step's amber "asks to write" pill links to it with a
dotted line and moves focus to it. Pills that overlap at the current scale
move right while they fit, then share one pill; a wait, a write request and
the next steps keep their own, and waits at the same time share one pill. A
wait still open when the run was cancelled ends there as "Not decided". Test
and validation runs are hatched and say "would ask a person" for each write
the map's `asksPerson` marks. Agent steps' tool calls stay behind a disclosure
under the lanes, observed agent sessions link from the top, and both tabs page
in older events. Below a 480 px container each lane's name sits above its
track.

Steps (`RunStepsTable`) lists each step with who ran it, its attempts, how long
it took (to now while it runs or waits) and its status, from `projectRunSteps`
with the row as the authority for the attempt in progress; a retried step lists
every attempt with its outcome, time and error. It offers Rerun from
a step on finished production runs. `RunWorkspace` injects `RerunStepDialog`,
which ships with the `RunsPanel` chunk, so the lazy table does not preload what
the panel needs; see `run-model.md`.

The Inspector's Test data section (`NodeTestData`, in the authoring chunk) lists
the output of the selected step and of every step it reads from, taken from the
open run when it belongs to the workflow. Pins and mocks live in `lib/test-data`,
an in-memory store keyed by workflow, never in the workflow document, so a save
or publish cannot carry them and a reload drops them. Run this step and Test draft
send them to `POST /runs/draft-test`; the canvas marks pinned and mocked steps.

Recover keeps its filters above two panes once the queue section is at least
760 px wide: the queue on the left and the selected failure on the right, each
scrolling inside a height tied to the viewport. Narrower sections stack them, and
selecting rows gives the queue the full width. A row's recovery item drawer opens
in the detail pane. The default By cluster view groups
the loaded rows client-side with `normalizeErrorSignature`, the normalizer the
server clusters with, so every filter, sort and page keeps applying.
`/dlq/clusters` only adds the totals on each header: a signature outside its
30-day window, or a failed read, still groups from the loaded rows. Headers and
rows share one fixed height, so the queue stays virtualized in both views, and
J/K and triage focus walk the rows in the order shown.
Investigate and Replay cluster read `/dlq/cluster-members` when clicked and open
the cluster recovery and recovery job dialogs. The full rollup, with failed run
nodes and suggested owners, remains under Automation and patterns.

Recovery jobs is a second view of Recover, loaded when it opens. The queue stays
mounted behind it so filters and selection survive. The list polls while any job
runs, from a timer that outlives the view, so the end of a job raises a toast
from any workspace tab until the page reloads or the session changes. Polls never
overlap, an older response is dropped, a job is announced once, repeated failures
back off and 401 or 403 stops the watch. A job started from
the dialog opens this view; New recovery job returns to the queue in selection
mode, because a job's cohort is always chosen there.

Templates has two views over one shared search. Recipes groups by the category
each template carries in `assets/templates.json`, so a new
category gets its chip without a web change. Packs renders the embedded
`SolutionPacksPanel` and is the only place packs appear on that page; `#/packs`
remains the standalone route.

The eager shell owns the core locale catalog. Non-home main and authoring-panel
slots own a `WorkspaceArea`: the workspace namespace and lazy route chunk load
behind an accessible, height-preserving skeleton while the sidebar and top bar
remain interactive. The same local boundary contains a rejected
chunk or render failure and offers an in-place retry; navigation changes reset
only the failed area. Full-screen boot UI is reserved for application bootstrap,
not route-level loading.

Settings keeps one workspace destination and one permission-aware section bar
(`SettingsSectionBar`) with the current section filled. The configuration-first
order is Organization, Access, Agents & access, Connections and AI configuration,
followed by Reliability, Usage and Infrastructure; Settings opens on the first
section the viewer may open, and Quick jump lists each one. Settings pages with
their own route (`#/credentials`, `#/members`, `#/marketplace`) render under the
same bar with their section filled (`SETTINGS_TAB_SECTION`: Connections, Access,
Connections) and open from an entry card in that section. `SettingsDestination`
mounts that bar once for the Settings tab and those pages, owns the open section,
and loads the attention signals (recovery metrics, the 20-second health, worker
and queue poll, the budget block) once per visit; the Settings tab reads them from
its context, so a dot shows on every Settings page. Organization owns workspace-wide data governance and audit
history; Access owns membership, roles, authentication, SSO and SCIM; Agents &
access owns the actors that are not people. Access's permission matrix holds unsaved grants
per role apart from server state and drops a draft once it matches that state,
so a refetch keeps edits and untouched roles follow the server. Drafts belong
to one organization. Save posts only edited roles, one request per role with
custom roles last, and names each role that failed while keeping its edits.
Because `api()` reads the active organization per request, Save captures it
first and stops if it changes or the panel unmounts, then reports which roles
saved and which are unconfirmed; the API's floor and route gates remain the
authority. Connections is the stable
user-facing name for credentials and external services, while the existing `integrations` route
identifier remains compatible with saved deep links. The canonical Connections
inventory stays list-first with a separate add dialog; Settings links to it
rather than duplicating the secret form. Agents & access mounts
`AgentsAccessPanel` lazily from `OperationsPage`: a roster of every actor that
is not a person (agent clients and the stdio operator behind `agents.read`,
Janusly AI, agent steps behind `org.config.write`, outbound MCP servers behind
`mcp.connections.read`) beside the selected actor's detail in
`AgentsAccessDetail`. The detail says what the actor may touch in words, mounts
`WriteKeysPanel` with a `focus` that scopes the actor's row to it, and, for an
admin, reads its last 24 hours from `GET /v1/audit/activity` and `GET /v1/audit`;
"Open the audit log" hands the actor to `AuditLogPanel` through
`audit-filter-bus`. Settings uses the wide content measure; the roster takes up
to 380px, "Can change" names write tools as verbs with the exact tool ids as
their tooltip and screen-reader text, and the write keys table moves the kind of
write above its keys at mid container widths and stacks each row when narrow. The write keys table reads
`GET /v1/write-keys` and refreshes on organization config, agent client, MCP and
workflow changes; an organization consent switch posts to `/org/config`, and
the always-ask-a-person row edits the tool approval policy one tool at a time
through `/org/tool-approval-policy`. Server keys stay read-only. The agent
client create and token dialogs live in a second chunk that loads when one
opens. An issued token stays
in the panel's state while its dialog is open and is copied only through the
Clipboard API; the issuing requests carry a private abort signal so request
dedup never holds their response. The section bar scrolls sideways on narrow
screens, and only the active section's cards mount. The hash owns the open area: `OperationsPage` follows
`#/operations/<section>` while mounted, opening an area pushes a history entry,
a hash naming no openable area is rewritten to the one on screen, and the shell
breadcrumb names the routed area (the `operations.section.*` copy stays in the
core catalog so it paints before the workspace catalog loads). Attention dots
carry their reason in the bar tab's `title` and the dot's accessible name. The AI budget card meters spend from `/billing/budget` and reads workflow overrides one visible row at a time, because no list endpoint exists. Its filter searches the 100 workflows `GET /workflows` returns by default, and says so when a full list has no match. On narrow Connections views, the primary action stacks
inside the card. The inventory is a virtualized table (name, type, health, used
by, last used, expiry, owner) that scrolls sideways on its own, with Rotate and
Revoke pinned to the right edge above phone width. A header counts connections
that are expiring or expired, with unresolved errors or a missing secret, and
unused (no use in 30 days and no known workflow); it shows only once health has
loaded, and unknown cells read as a dash, never as zero. Used by counts
`referencingWorkflowIds`: the latest saved version of each workflow, top-level
nodes only, so it is labelled as known. Last used covers the same 30-day window
as the usage rows behind it, so an older use reads as none in 30 days, not never.
The API has no rotation timestamp (`updated_at` also moves on expiry edits), so
the header has no not-rotated count. Create, Rotate and Revoke load together as
one lazy chunk on first open; the first requested dialog wins while it loads, and
the trigger keeps focus until the dialog takes it.

Rotate and Revoke share `AffectedWorkflowList`. Revoke reads
`referencingWorkflowIds` from a fresh `GET /credentials/health` when its dialog
opens and labels ids from the workspace's loaded workflow page; an id without a
name keeps its row, labelled by the id. Any affected workflow requires typing
the exact connection name. A failed, hung or malformed health read is never
treated as "no workflows": the dialog reports it and requires the typed name.
The typed name is a client-side guard; `DELETE /credentials/{name}` stays
authorized by `credentials.write` alone. The list covers the latest saved
version of each workflow, not other credential consumers.

## Quick jump run filters

`lib/run-query.ts` parses the palette text on the client, deterministically, in
English and Spanish: one status, one workflow (its id or its name as a slug) and
one time window. It never sends the text anywhere. Unknown words, a second value
for a filter, negated or relative phrases ("not failed", "2d ago") and a name two
workflows share stay listed as not understood, and the words inside them are not
read as filters. After "of"/"de" an unknown name is kept whole up to the next
filter word. Chips edit by rewriting their words in the query, so the text stays
the single source of truth. A bare workflow name or "run", and any query that is
the start of a visible command, workflow or recipe name, remain a command search.

Results come from the org-scoped `/runs` list, 25 rows per page. Each row carries
`cursor`, the keyset `before` value at full timestamp precision; `createdAt` is
cut to milliseconds and would skip rows created in the same millisecond. The API
has no time filter, so a bounded window seeks its first page with
`before=<window end>|\uffff` (the server's own id sentinel), the client drops rows
outside the window and stops offering older pages once a page reaches past its
start. A failed older page keeps the loaded rows and offers that page again. Run
mode needs `runs.read`. Opening a run is direct. Retry appears only for a run with
an open dead letter and `dlq.read` plus `dlq.replay`, and it hands off to that
failure in Activity; the palette calls no write endpoint. Cancel, bulk replay and
promote are not offered from the palette.

## Canvas authoring clarity

Authoring edges always expose a route kind: default, conditional, or error. A
conditional badge renders a single-line, CSS-truncated expression while its
complete scrubbed value remains in the native tooltip and directed accessible
name. Known credential shapes and control characters are removed before either
surface is rendered. Error routes retain their separate dashed danger treatment.

Advanced JSON is a draft editor, not a write-through field. It validates 300 ms
after input, keeps invalid text intact, reports a localized line and column, and
accepts only JSON objects. A blur updates node configuration only after the draft
is valid. Successful AI proposal Apply remains an explicit draft mutation; the
next action scrolls and focuses the already-mounted canvas without changing the
AI Studio route, so the review context remains available. A blank writable canvas
has one primary assisted start and keeps Add step as the manual, provider-free
path. The teaching overlay still passes palette drops through outside its action.

The AI Studio header marks the current stage as the first incomplete one, with
`aria-current="step"`. A proposal under review replaces the stages with one
review step: the request as asked, the server's `authorityChange` rows (before
→ after counts with the identities added, removed or kept), each entry of
`changes` with its masked field diff behind Show, a catalog check line, and one
primary Apply. Ask for a revision returns to the request with its brief; Discard
also drops the brief. While the review is open, the editor canvas draws the
proposal in place of the live graph (`proposal-preview.ts` holds it,
`buildProposalPreview` lays it out as Apply would and marks steps and paths new,
changed or removed from the proposal's complete `diff` lists): new steps are
dashed cyan, and the canvas is read-only with live problems hidden. Opening
the review fits the proposal at up to full size between the banner and the
version ribbon, with the board's 36 px side margin; a phone (760 px and below)
lowers the minimum zoom from 0.45 to 0.15 and keeps the zoom controls clear, so
the whole proposal fits. Apply, Ask for a revision and Discard sit in a footer
pinned to the foot of the rail (`ProposalReviewActions`) while the review
scrolls above it; a phone gives Apply its own row and drops the note. G or the
banner's Hide shows the live graph again; a canvas edit expires the proposal as
before. Applying or dropping it clears the drawing, and Save and Run stay
separate. Each Solution Pack lists its required credentials and
organization settings in a Before installing checklist. A role with
`credentials.write` connects a missing credential in place, through the create
dialog with its name and kind locked, because readiness compares both. A row is
ready only when the name holds the right kind, has not expired and, per one
`/credentials/health` read for the panel, has its secret set. Otherwise the row
says which and offers Review, which opens Connections, because names are unique
per organization and a create would conflict. A failed create refreshes the list,
and the dialog closes once the list holds the name. A list that could not be read,
or a role without `credentials.read`, shows the status as unavailable rather than
missing. Organization settings have no per-organization state in the
pack API, so they are listed but not counted. Install is disabled only by the
`packs.install` permission. Credentials that are not ready take away its primary
weight and are named under the button but never block it: every pack installs as a draft
that is wired afterwards, and `packs.install` is granted to editors while
`credentials.write` is not.
Experiments setup keeps every field in panel state across its three steps, and
`getRunBlockers` is the single source for both the disabled Run reason and the
step completion marks. Only that reason names a missing field; the provider-call
plan stays visible on every step. Writes need `evals.write` and an admin base
role, matching the route gate, and text limits count UTF-8 bytes as the API does.
The panel is keyed by organization, so no setup or selection crosses workspaces.

Contextual authoring prefills never submit work. Replacing an intent invalidates
pending compilation/proposal results and releases their loading state; late
responses cannot clear a newer request's loading or restore the old proposal.
Focus returns after the input is enabled. An in-flight Apply retains its exact
snapshot and stays pending until it settles; a prefill does not cancel it or
start another operation. Identity and unrelated canvas changes discard pending
focus alongside the old authoring state.

Authoring problems have one source, `buildAuthoringProblems`, and one route to
the element that resolves them, `openAuthoringProblem`. The canvas projects them
without persisting anything: a chip on the Flow map opens the Problems scope, a
step's worst problem sets its dot, and the rest fill a band capped at two entries
with the overflow left to the Problems scope. A problem without a step or path
opens its Workflow scope target when its code has one (Outputs, Versions) and the
Problems scope otherwise. The canvas can precede the lazy panel, so
`requestAuthoringScope` holds the scope and target until they mount and read them.

The Home hero is a named region inside workspace main, not a second page banner.
The authoring canvas is an explicitly named programmatic focus target, JSON
feedback uses status/alert semantics, and decorative edge badges do not duplicate
the directed edge announcement. Browser checks cover keyboard focus, serious and
critical axe findings, overflow and readable text at compact and desktop widths.

Colour has two roles. Blue (`--we-people`, the brand primary `#1f66d1`) marks
people and the product; cyan (`--we-agent`, `#0e7490`, with the `#17a7c4`
accent) marks agents. Status fills, their `-text` inks and soft grounds share
one lightness per role, and text always uses an ink token, never a fill.
`styles/palette-contrast.test.ts` checks every ink against the surfaces and
its soft ground in both themes. The top bar is navy (`--we-navy`) in both
themes: it re-binds the neutral aliases for its contents and hands the page
tokens back to the popovers that open from it. `we-machine-text` sets exact
calls in mono on navy. Shared pills, chips and kickers use sentence case.

The mark is a person and a four-point spark flowing into one step, on the
blue-to-cyan tile. `lib/brand-mark.ts` holds its geometry for `BrandMark`; the
static files in `web/public/` (gradient, navy and one-colour marks, light and
navy wordmarks, 16/32 px PNG favicons and a full-bleed apple-touch icon) draw
the same shapes, and `brand-mark.test.ts` fails if they drift. The same two
signs mark actors everywhere through `ActorGlyph` (`components/ui/ActorGlyph.tsx`):
a person is an ink circle with initials or a bust, an agent a white spark on
a cyan tile with its name in mono, Janusly AI the spark on the brand gradient,
and the system a slate `SY` square. Surfaces never pick a kind themselves:
`lib/actors.ts` maps stored ids (`agent:<clientId>` or a member's user id),
recovery actor kinds and observed agent sessions to one `Actor`. Decision
deadlines use `DeadlineRing` (`components/ui/DeadlineRing.tsx`): a ring that
empties between the request and its deadline (30 minutes when the start is
unknown) with the time left in the numeral face, minutes under an hour and
hours above. It is green for the first sixth of the window, amber after and
red in the last five minutes (the last sixth of a shorter window); expiry
shows the caller's words for what it means, and run approvals say "denied"
only when the step's `onTimeout` is `auto_reject`, which tool approvals now
always send. It replaces the deadline text on the run approval card, agent
session gates (whose payload now carries `createdAt`) and publish request
rows, announces "N minutes left", reads one shared 5-second clock
(`hooks/useNow.ts`) and drops its transition under reduced motion. Writes-skipped validation pills use
the slate, hatched `validation` tone.

Inter Tight ships with the bundle; nothing loads from another origin. The face
lives in `src/assets/fonts/` with its OFL license and `foundations.css` imports it,
so Vite emits it under `/assets/` with a content hash and the one-year immutable
cache; the handler sets `font/woff2` itself rather than relying on host MIME files. It is a 20.5 KB woff2 subset of the Fontsource 5.3.0 Latin file: the
400–800 weight axis the CSS uses, `kern` and `tnum`, no hinting, and only
U+0020-007E, U+00A0-00FF, en and em dashes, curly quotes, bullet, ellipsis, euro
and minus. `unicode-range` lists exactly those code points, so arrows, check
marks and other symbols render from the next face in the stack. `font-display:
swap` with no preload keeps the first paint on the system fallback; a preload
measured 130 ms later LCP. No italic file ships: the three italic uses (readiness
suggestions, `<em>` in SafeMarkdown and the recovery delta skeleton hint)
render as a synthesized oblique, because an italic face would add cold-path bytes.
JetBrains Mono ships the same way for machine text (calls, ids, agent names):
a 12 KB woff2 of its 500–700 axis with the same Latin range and kerning only.
`--font-numeral` names a 2.5 KB static Fraunces 600 (optical size 72) holding
digits, space and `. , : $ %`, with equal-width digits; the `we-numeral` class uses it for standalone
numbers such as the Home counts, and any other glyph falls through to Inter
Tight. Each file has its OFL text beside it and a row in
`THIRD-PARTY-NOTICES.md`. `cold-load-polish.test.ts` pins the faces, the ranges
and both stacks, and `test/browser-setup.ts` loads all three faces before any browser
test measures text. The Recover toolbar test keeps a Verdana override as a
wider bound for the swap period. Spanish product copy uses neutral Latin American
tuteo. Canonical product terms stay distinct: workflow/flujo, run/ejecución,
replay/reproducción or reejecución, retry/reintento, and redrive are not treated
as interchangeable.

Copy/paste semantics and automatic layout remain evidence-gated. This slice does
not add global keyboard interception, regenerate ids, rewrite persisted positions,
or introduce a layout library without representative difficult graphs and a
measured operator need.

## Run map

The run canvas and the Timeline and Steps tabs read `GET /v1/runs/{runId}/map` through
`contractApi` and its generated guard, sharing one feed per run
(`src/hooks/useRunMap.ts`; the refetch rules are in
`docs/architecture/agent-platform.md`). `src/run-map.ts` projects it purely:
node facts and the decision a step offers, and the agent lanes;
`src/run-actor-lanes.ts` builds the Timeline's actor lanes on top of it. Facts render
inside `WorkflowStepNode`, so the editor shows them too; actions come from
`RunMapActionsContext`, which only `RunObservationWorkspace` provides. Each
action button is named after its step, and focusing one pans an off-screen
node into view. Stuck is a dashed full border plus a clock icon and the word
"Stuck"; a step that needs the viewer gets a full outline and the words
"Needs you". Approve and Deny open the shared confirm dialog with the tool
and its parameters (`ToolApprovalDetails`, the same block the run panel shows)
and submit the approval id and digest read when it opened; if the live
request differs on confirm, nothing is sent, the map refreshes and the dialog
opens again on the new request. The form and rerun dialogs and the approval
details load on demand from the run panel's chunk.

## Data invalidation

Panel reads subscribe to the resources they depend on through
`src/lib/query-cache.ts` (tags typed as `ResourceTag`). Resource-only readers
use `useInvalidationNonce(tags)`; readers with explicit retry use
`useResourceRefresh(tags)` for one local nonce and a stable refresh action,
without a second retry counter. Mutations name what they changed: the store action
`bumpPlatformVersion(tags)` invalidates only those tags, while the bare
`bumpPlatformVersion()` still broadcasts through the `platform` bridge tag.
Every panel subscribes to `[PLATFORM_TAG, ...its tags]`, so a same-domain
mutation (a member role change, an MCP connection, a budget save) refreshes
only the panels that read that resource, and a cross-domain command (a run
start, a workflow save, a recovery replay) still refreshes everything. Bumps
within 100 ms coalesce into one invalidation wave without updating the workflow
store. There is no parallel global refresh counter. When adding a panel,
declare its tags next to the component; when adding a mutation, pass the tags
it changes, or leave the call untagged when the blast radius is unclear.

## Version history ownership

History pages and suggestions belong to the current organization, operator,
saved workflow and effective permissions. Refresh or navigation aborts owned
work; a new comparison cannot reactivate an older suggestion request. Loading,
read failure and empty history are distinct, and retry creates a fresh request.

Loading a history row retains its immutable version ID and number in the canvas,
so an unedited run can bind the exact source version. Confirming discarded edits
must still match the initiating context and semantic canvas revision; a stale
confirmation does not overwrite a workflow selected or edited in the meantime.

Rollback confirmation owns a cloned current/target preview and the initiating
operator, permissions and canvas revision. Cancel receives initial focus, and
unsaved edits are disclosed before confirmation. Context changes abort local
ownership, not an already accepted server write. A success receipt must match
the workflow and source version and identify a newly created version before
hydration or success feedback; the canvas retains that new immutable identity.
Success closes the dialog and announces the new version in a toast. Workflow
commands and rollback share the same canvas ownership token and immutable
identity parser, rather than maintaining independent copies. Rollback subscribes
to store changes synchronously: switching away and back within one React update
still disposes the original request, rather than reviving an old confirmation.

## Recovery comparison evidence

The applied-recovery delta owns its health read, exact-version preview and
rollback intent for one operator, organization, canvas revision and permission
scope. Changing that scope, cutoff, signature or refresh disposes pending work;
synchronous ownership also handles batched away-and-back context changes. A
captured before snapshot is not shown under a different context. Revoking read
access clears the surface and stops its reads.

Health payloads pass the generated guard, then bind the workflow/cutoff, the
delta to the sample gate, the run-count split and the recurrence references
before display; score ranges and sample caps stay server policy. Native progress
exposes completed samples against the comparison floor.
Rollback fetches both
exact versions and binds the prior immutable ID to the health evidence. Cancel
restores focus to the preview trigger after its asynchronous loading state.

The comparison covers versions **from** the cutoff, not only that version. Its
sample floor counts terminal health observations, not in-flight jobs. Zero matching
failures is neutral observed evidence, never proof of a successful repair. Recurring
failure links use the canonical queue hash route, not an unsupported query key.

## Workflow deployment ownership

Rollout controls own their reads, qualification evidence and pending writes for
one organization, operator, saved workflow and permission mode. Changing that
context remounts the controls and aborts their requests; refresh also invalidates
pending confirmations. A stale confirmation cannot dispatch even if its dialog
was already open. Cancellation does not undo a write the server already received;
the next read is authoritative.

While an operator can start a canary, the start controls and the
qualification for the chosen pair live in the Promote dialog, next to the
version compare; otherwise the panel shows the qualification itself.
Qualification evidence must match the selected immutable baseline/candidate pair.
Malformed deployment or qualification payloads fail closed with an inline retry,
not an empty deployment or permission to start. The numeric controls retain
native range validation and visible localized labels.

## Bundle budgets

`performance-budgets.json` is a ratchet, not a target: the total artifact,
the worst single-locale artifact, the eager `index.css` stylesheet and the
eager `workflow-workspace` chunk are capped, and every other chunk may grow at
most 10 % over its recorded baseline. The caps moved through three reviewed measurements in 2026-09: the measured
cost of the controller/view splits and hash router (about 1.5 KiB of gzip for
the object keys a model boundary needs), the per-chunk stylesheet split
(roughly 12 KiB of total gzip in exchange for 16 KiB less on every cold load),
and a 0.5 KiB single-locale allowance for the fail-closed RecoveryDialog AI
response parser. The complete-artifact cap remained 605 KiB for that security
change; the parser stays in the existing lazy dialog rather than adding a
network request. The cold path is what the caps protect: `index.css`, `workflow-workspace` and the
route budgets in `performance/routes.performance.spec.ts` only ratchet down. The review workspace fix that keeps ordinary AI Studio results and the example registry across unrelated refreshes added a measured 0.3 KiB of reset logic; the artifact and worst-locale caps moved by exactly that (605.9 → 606.3 and 562.0 → 562.1 KiB). In 2026-11 the owner approved moving the artifact, worst-locale and per-chunk caps by each workspace redesign change's measured cost, stated in its pull request. The owner approved one exception for the self-hosted
Inter Tight face, which every cold load downloads: the Home route budget moved
250 → 252 KiB and the Spanish Home budget 250 → 257 KiB (measured 251.6 and
256.9 KiB). The decision inbox moved the Home route budgets by its measured cost
the same way, with main already measuring 278.9 / 284.6 / 57.7 KiB on Home, Spanish
Home and the locale switch: 272 → 288, 277 → 294 and 56 → 58 KiB. The decision pane
loads only once the inbox has a decision and moved them by its measured cost, with
main measuring 288.0 / 293.7 / 58.0 KiB: 288 → 302, 294 → 308 and 58 → 59 KiB; the
artifact and worst-locale caps moved 715.9 → 726.5 and 663.9 → 674.0 KiB, and the eager
`workflow-workspace` cap by the 100 B its preload map grew (16.5 → 16.6 KiB).

## Closing failures without recovery

Individual, bulk, keyboard and Activity-detail DLQ closure share an explicit
accepted-loss confirmation. The dialog snapshots IDs and available workflow, step
and occurrence facts; polling or a changed selection cannot change the
acknowledged request. It requires a reason, which the API stores on the audit
row, and the destructive action stays disabled until the reason is filled. The
reason field is the initial focus, where Enter cannot submit; Escape cancels
before submission, and submission is guarded against duplicate activation. While
a request is pending, dismissal and competing queue actions are disabled.
Context/permission changes invalidate pending consent.

A partial bulk response keeps failed rows selected for a new acknowledgement.
An unconfirmed or failed closure never advances triage or claims recovery. Closing
uses the existing tenant-scoped API authorization and transition rules; the UI is
not a substitute for either. Accepted loss does not publish the recovered
all-clear celebration or promise undo of external effects.


### Home signals

Home is the decision inbox. The hero leads with how many decisions wait on the
viewer, in Fraunces, and an amber line counts approvals that lapse within 30
minutes. One list replaces the old priority card and Today strip: filter chips
(All, Approvals with recovery patches, Agent drafts, Handoffs, Forms) carry their
counts; "Closing soon" holds every decision with a real deadline, soonest first,
with its deadline ring, and "No deadline" the rest, oldest first. Each row shows
the requester's glyph and name (agents and people in mono), what they ask and the
kind. The selected row has a full outline over a tint; J and K move it while focus
is inside the list, and the footer totals the day's decisions by the viewer and
by others since the viewer's local midnight. The selected decision sits beside the
list and is answered there. Its header names the kind, asks the question and shows
the deadline ring with what the deadline does ("until 10:42, then it is denied",
from the request's own timeout rule). A tool approval reads
`GET /v1/needs-you/tool-approvals/{approvalId}` and shows the exact call in mono
on navy with its digest and masked values (`ExactCall`, shared with the run's
decision panel and the canvas inspector), the tool calls the run made first, who
may decide and who may not, what a denial does, and two collapsed disclosures:
earlier decisions on the step and how the run got here. Approve binds the digest
of the read that rendered the call; a refused decision re-reads the request so the
pane names who decided first. Agent gates decide through their session route,
approval steps resume through `POST /v1/resume`, and recovery patches open their
case, where the patch is approved against its exact binding. Forms, agent drafts
and handoffs answer in the pane: the form reads its schema and one-use token from
`/status` and opens the run-input form, the draft embeds the publish request
review (`PublishRequestDetail` with `embedded`), and a handoff takes a written
answer. The form and draft review sit behind `I18nNamespaceGate namespace="workspace"`
because Home renders with the core catalog only. A, D and O press Approve, Deny
and Open from the list or the pane (`lib/decision-keys.ts`, shared with the run
page), never from a field, a dialog or the cards below the pane, and only once the
button has been enabled on screen for a second; a decision that succeeded keeps
its buttons locked until the inbox drops it. The decision on screen stays pinned when a later
read adds a sooner one, and a tool approval whose deadline passes while open reads as denied. The ranked setup step closes the list. Ranked operator-brief
work that is not a decision (failure clusters, triage, outcome incidents) stays
under Act now, without the approvals and patches the inbox already lists, and
workspace health with its contributors sits below it. Trends, breakdowns and
history live in Reports. An AI budget banner renders only once `/billing/budget`
reports the warning threshold crossed.

The Operator panel is a lazy chunk with its own stylesheet, loaded the first time
the operator opens Ask Janusly in the hero. It is a non-modal side panel that holds
the question field: Home stays usable behind it, the field takes focus on open, and
closing or Escape returns focus to Ask Janusly unless another Home field holds it.
A typed question goes to `/ai/explain-workflow` when a draft is loaded, otherwise to
`/ai/explain-run` for the most recent open failure. The
panel cites only the run in the response's `report.summary.runId`. Its action opens
the recovery case when that run is the failed run Home asked about; workflow
answers return no run, so they cite nothing and offer only AI Studio. A fallback
answer always says that no AI provider answered, and shows the report's root
cause, failed step, error and next action with the full report one click away.

A failure cluster or open failure under Act now that names a run has an
Investigate action. It opens a second lazy, non-modal side panel that reads
`GET /v1/runs/{runId}/investigation` and shows the same rules-based result as
Steps, an ordered list of checks with their evidence runs, or Tree, the question
with one card per cause. Tabs follow the arrow-key tab pattern and closing
returns focus to Investigate unless another Home field holds it. With both side
panels open, Escape closes one per press: the focused one, else the one on top. The panel belongs to the workspace it was opened
in; switching workspace closes it and the Operator panel and drops their reads. Its only action, Fix in Recover, opens the Recover
queue on the open failure, where Suggest fix keeps its own permissions and
confirmation; the server omits it when nothing is validated or the role cannot
use recovery.

### Home evidence states

Home derives health from validated production metrics, not the visible run page.
An empty completed-run sample is neither healthy nor failed. First-load errors
are unavailable; retained metrics are explicitly stale during refresh, after
metrics read failures, or five minutes after the last successful full metrics
read (checked by the existing minute clock). Missing required queue, semantic
case or operator-brief evidence (including brief warnings) makes health
unavailable even when the metrics sample succeeds. Missing queue is not zero.
Impact-only polling does not renew the metrics timestamp. Full and impact reads
share request ordering: an older result or failure cannot replace newer impact
evidence. Brief and queue snapshots are scoped to organization and user.
Home publishes semantic blocker run IDs to the shell only when their ordered
values or subscriber change. Re-rendering a pending snapshot or refreshing the
same case projection must not repeatedly set the shell's blocker state; an
organization change still clears blockers that belonged to the previous org.
Retry calls the invalidator without forwarding a click event.
Each full, impact and brief request owns an AbortController and aborts on cleanup;
this also bypasses the API client’s short rejected-GET cache so an immediate
retry actually requests fresh evidence. The hero withholds scores,
healthy-history copy and celebrations while evidence is empty or unconfirmed;
known work remains accessible through the action inbox.

A genuinely empty workspace leads with the existing permission-gated controlled
drill and workflow creation actions rather than two empty work cards. No drill
starts on mount; the missing-billing-secret fixture fails before provider egress,
and its validation evidence stays out of production metrics. Dismissing the
entry is session-only. Existing workspaces
with a filtered empty run page keep their operational overview.


### Workflows table

The saved-workflows list is a real table, repeated per section when folders
exist, with one sort state across sections and fixed column widths so sections
stay aligned. Sort headers are buttons inside `th` elements carrying `aria-sort`;
the column and direction persist with the other list filters, and the previous
switch values map onto Last run, Name and Status. Sorting orders loaded rows only,
like the filters it sits beside, and ties fall back to the most recent run.

Open failures, last run and version come from the list row. Scores come from each
row's health read, so a Health sort keeps not-yet-scored rows last until they
report. The trend is `GET /workflows/health/delta` against the current version:
single-version flows and samples under the server's floor show the score alone.
The run count stays visible under Last run and is never reused as a failure count.

### Recovery queue hierarchy

The queue leads with one toolbar: search, a failure-status radio group whose
chips carry organization-wide counts, then native owner, severity and sort
menus. Counts never represent the filtered or paginated result: the chips show
them only while owner, severity, search and day are unfiltered, and omit them
while they load or when the counts request fails. Failure status is distinct
from the linked recovery item's progress; the status group's tooltip and
accessible description say both, and the Closed radio's accessible name keeps
"without recovery". Filters keep their existing combined server query and
persistence semantics. Refresh may reorder rows without moving focus or clearing
the selected failure or bulk selection. Queue shortcuts pause while a toolbar
control has focus.

Rows retain the fixed height required by virtualization. In a row's recovery
badge the owner gives way first, then the severity text and, at the narrowest
widths, the occurrence text; both end in an ellipsis and keep their full text in
a tooltip, so the SLA pill is never clipped. From a 1280px window the toolbar
holds one row in English for every menu choice, because search absorbs width
changes. Spanish, with short sort labels ("Más recientes", "SLA próximo") and
menus that draw their own chevron, holds one row from 1280px on macOS and from
1310px on Linux, where Chromium rounds glyph advances to whole pixels; the
Chromium check uses a 1320px window. Counts in the thousands can wrap Sort to a
second row.
It reflows without hiding actions at narrower widths; full
failure details remain available in the detail pane. Chromium checks cover long identifiers, English/Spanish labels,
keyboard filter traversal and 390/640/1280 CSS-pixel widths. The 640px case is a
200%-zoom layout proxy, not a screen-reader or physical browser-zoom certificate.
