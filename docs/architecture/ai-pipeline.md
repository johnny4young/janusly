# AI pipeline

All completion traffic passes through `internal/ai`. API handlers and workflow
executors resolve tenant-safe configuration, budget, model, and output limits
before calling the client.

## Experience-assisted authoring

The optional experience layer uses deterministic rules and explicitly registered
immutable workflow versions from the same organization. It does not call an
embedding/completion provider, harvest saved workflows, or treat registration as
approval or evidence that an effect succeeded.

`JANUSLY_AUTHORING_EXPERIENCE_ENABLED` defaults to false. Independently,
`JANUSLY_AUTHORING_EXPERIENCE_MODE` accepts only `off` (default), `shadow`, or
`review`; selecting a mode never enables the process gate. Registration and
selection additionally require explicit tenant `ai.authoringExperienceEnabled`,
`memory.enabled`, and `workflow_vector` allowed-kind consent, plus the existing
process memory gate. Selection/revalidation requires both authoring and workflow
read permission. Registration/withdrawal retain the workflow-write route gate.

- **off:** preserve the existing proposal envelope and generation admission.
- **shadow:** inspect the decision only; never resolve a source, change the
  returned proposal, or add provider calls. Audit classification is hypothetical,
  not a claim that shadow avoided generation.
- **review:** one eligible exact structured intent selects REUSE; one explicit
  `workflow_name` edit selects ADAPT. Ambiguity, disclosed truncation and
  unsupported semantic edits return a non-applicable ESCALATE proposal. GENERATE
  enters only the existing budget/rate/provider/fallback ladder; recognized
  canonical PagerDuty intent still takes the governed recipe before paid calls.

The whole optional selection/policy/source-read stage has a 200 ms deadline,
with at most five eligible candidates, an 8 KiB decision projection and a 4 KiB
receipt. An initial operational lookup failure preserves the existing admitted
generation path once while the parent request is alive. Source incompatibility
or a failed revalidation of a reviewed receipt remains guarded; it never requests
a replacement generation. A receipt submitted against a changed capability
catalog still crosses the mode, process and permission gates and is refused with
an `authoring_experience_source_changed` binding instead of the catalog-change
placeholder alone. Parent cancellation is terminal.

A REUSE/ADAPT result is a new unsaved draft. It preserves the immutable source's
topology, configuration, approvals, outputs, recovery policy and child pins;
ADAPT changes only the explicitly supplied name. Existing parse, canonicalization,
binding and readiness/qualification projection inspect that graph. The assurance
compiler's contract-*addition* stage is not applied to a source copy: synthesizing
new outputs or recovery policy would silently alter the registered artifact.
Save, validation and execution keep their independent strict validators.

Review responses include optional `experienceDecision` provenance: a closed mode,
reason and policy, context/catalog revision, and an exact immutable source plus
reviewed draft identity for REUSE/ADAPT only. Outcome evidence is `unknown`.
The browser's explicit Apply re-reads the catalog and submits the exact receipt
and detached comparison snapshot for source/consent revalidation. It accepts only
the already-reviewed receipt and graph, preserving the draft identity; stale
source, context, consent, identity or canvas changes prevent copying. The
context revision hashes the canvas without its layout-only `ui` positions, so
moving a node does not invalidate a reviewed receipt. Apply does not save, run,
or grant tool approval.

The browser registers examples from exact saved-version history through the
v1-only register/list/revoke routes. Registration compiles and reviews a local
Intent Brief first; it never grants tenant consent or submits the active canvas
as the saved source. EN/ES review exposes the rules classification and unknown
outcome rather than describing a source copy as a generated local template.
Name-only adaptations need a new explicit preview before Apply; an optional
name is not evidence that the requested edit was accepted. The reviewed graph
and receipt, not the editable name field, are the authority for Apply.

Decision audit metadata contains only closed classification/policy/stage and
aggregate call-accounting facts. It does not contain source IDs, matching hashes,
prompts, briefs, graphs, drafts, secrets or raw reader errors. Decision model-call
count is zero; existing generation's logical-call count remains separate from SDK
transport retries. Best-effort audit failures never fail an otherwise valid copy.

## Invariants

- Anthropic is the supported completion provider.
- `ResponseFormat` is a hint only; the client does not configure
  provider-native structured output.
- Every call catches provider errors and returns a deterministic fallback.
- Usage recording occurs at the client boundary and cannot fail the call.
- Generated text is bounded before parsing or persistence.
- Workflow generation and patching pass `internal/domain` validation.
- Workflow generation audits preserve the first draft's `repairIssueCodes`,
  including when a repair succeeds. Success and fallback record at most five
  codes and omit the field when there are none; fallback's final
  `validationIssueCodes` are capped separately. Qualification keeps the
  complete internal code sets. These fields hold validator codes only, never
  prompts or model drafts, and audit writes remain best-effort.
- The authoring prompt's tool list is rendered from the executable registry,
  and the capability block gives each built-in tool's typed input fields (at
  most 16 per tool); that detail is dropped before any tenant capability is
  trimmed. Repair feedback names the node or edge behind each issue.
- Recovery patch responses and prompts use the canonical parsed workflow DAG,
  never the dead-letter run snapshot. Run-only input, tenant, and actor carriers
  are stripped before provider egress and before either AI or deterministic
  fallback suggestions reach the browser. An invalid stored snapshot returns a
  closed `ai_workflow_snapshot_invalid` error instead of a nominal fallback the
  client cannot safely apply.
- Recovery patch confidence is not authority: the model's raw integer
  percentage remains the feedback signal, while the displayed value and
  suggestion order use a tenant-scoped per-approach calibration curve only when
  that tenant enables calibration and a finite, positive-slope fit from at
  least 20 labeled decisions was refreshed within 48 hours. The supervised
  fit makes one pass after boot and then daily over a rolling 30-day window;
  it walks organizations in stable 500-row keyset pages, so a completed pass
  does not silently omit tenants beyond the first page. Failures report sweep
  telemetry. Missing, stale, invalid, or unreadable
  curves leave the raw value unchanged without breaking a valid AI response.
  A deterministic fallback remains 0 and no calibrated number grants approval
  or bypasses workflow validation.
- Workflow generation finishes with a deterministic assurance compilation:
  terminal `outputs` form the Intent Contract, and explicit resilience intent
  may add a conservative technical Recovery Contract V1. The compiler never
  invents semantic success criteria or upgrades autonomy.
- Recovery Contract V2 detectors and immutable evaluation fixtures form the
  Qualification Contract. Authored V2 contracts are preserved and must replay
  successfully through the real semantic validator before a draft is returned.
- Keyless fallback templates pass through the same assurance compiler on a deep
  copy; request-specific contracts never mutate the process-global catalog.
- Recognized PagerDuty on-call action intent takes a canonical local recipe
  before provider budget or completion calls. The model cannot choose or omit
  its authoritative read, explicit action clock, deterministic policy,
  acknowledge, bounded snooze, read-after-write incident identity,
  acknowledgement, snooze-deadline verification, or evidence topology. A
  requested human approval is bounded and followed by a fresh authoritative
  read, clock, and full policy revalidation before either write. Missing tenant
  credential or user identities remain explicit incomplete bindings. Ambiguous
  time range, timezone, or finite-campaign start keeps the Intent Brief
  incomplete instead of silently authorizing defaults; an explicitly anchored
  relative week is frozen to exact proposal timestamps. For this recognized
  deterministic recipe only, the bounded original source accompanies the
  compiled brief into proposal generation so exact configuration near the end
  of a long prompt cannot be lost to brief-field truncation. Generic/provider
  generation still receives the normalized contract prompt. AI remains
  optional for later explanation.
- Contract-first authoring compiles an Intent Brief, binds the proposed graph
  to one tenant `CapabilityCatalog`, and only then exposes an explicit Apply to
  the unsaved canvas. Graph binding validates exact built-in/MCP/subworkflow
  identifiers and required configuration; intent binding also rejects silently
  omitted triggers, effects, approvals, and exact requested capabilities, plus
  known write effects introduced beyond the brief. Every subworkflow invocation
  is treated as an explicit delegation effect (`subworkflow:<workflowId>`), even
  when the child is currently read-only: an unpinned child may change after the
  proposal and a bounded catalog must not pretend to infer its transitive
  authority. Provider graphs that expand identity or effect authority are
  discarded, not patched. Apply re-reads the
  catalog and refuses a proposal whose binding version is no longer current.
  The server returns the canonical parsed DAG that binding and readiness
  inspected, never the original provider map: normalized identifiers,
  metadata, recovery policy, and editor positions cannot disagree with the
  draft copied by Apply.
  Every proposal also says what authority Apply would change. `authorityChange`
  has one row each for write effects (write-side tools, MCP writes, HTTP
  writes named by their literal host, and subworkflow delegations), approval
  steps, credentials (the names publish requests list: named credentials and
  `{{secret.NAME}}` references) and write-enabled agents, with before and
  after counts, the added, removed and kept identities, and a reason code
  (`none`, `unchanged`, `added`, `removed`, `replaced`) the UI words in each
  locale. It is computed from the same catalog facts the binder checks the
  brief with, after the provider guard, so a discarded graph never appears in
  it. `changes` lists each added step or approval, changed step and removed
  step with the steps that lead into it; a step that becomes or stops being an
  approval is listed as an added or removed approval. A changed step carries a
  leaf-level field diff (incoming wiring is one leaf, so rerouting around an
  approval shows). Values under credential-shaped keys are masked unless they
  are only `{{secret.NAME}}` references; token-shaped values, credential URLs
  and credential-named query parameters are masked whole. Identity lists
  are capped at 25 per row with exact counts; entries (50) and fields (20)
  carry truncation flags, and values stop at 160 characters. Credential
  names and labels that look like tokens are masked too.
  Credential and subworkflow projections are each capped at 200 entries; the
  builder fetches one sentinel row beyond the cap and emits an explicit
  `*_truncated` warning rather than presenting a silently incomplete catalog.
  MCP discovery likewise preserves its bounded sentinel as a visible
  `mcp_tools_truncated` warning, and a discovery failure is distinct from an
  honestly empty opt-in set through `mcp_tools_unavailable`. The UI localizes
  these postures instead of exposing internal warning keys. A proposal request
  carrying a stale catalog version never reaches the provider, budget gate, or
  AI rate bucket: it returns a neutral, explicitly unappliable local proposal
  bound to the current catalog version so the operator can rebuild safely.
- A `POST /ai/workflow-proposals` brief that still needs clarification never
  reaches a provider. It opens a handoff instead (202, `{handoff}`): Janusly AI
  (`ai:janusly`) asks a person its first open question, keeping the request as
  it was asked (prompt, structured brief, current workflow, catalog version,
  model, experience edits). Asking again with the same context returns the same open handoff, and
  one requester keeps at most 25 open (`handoff_limit`, 429; a concurrent request
from the same requester gets `rate_limited` while one opens). A service token
is the requester as itself (`service-token:<suffix>`), not the free-form user
header. Text with a NUL character is refused (400). A brief with no
  question to ask still returns `authoring_brief_incomplete` (422).
  `POST /handoffs/{id}/answer` (a person with editor rank and `ai.write`)
  appends the answer as `Clarification N:` the way AI Studio does (an answer may
use only the room the 4000-character prompt has left; past it, 400
`handoff_answer_invalid` with that room as `max`) and
  recompiles: a complete brief runs the same proposal path as the caller and
  stores the finished proposal as the outcome; otherwise the next question opens
  as a new handoff for the same requester. The first answer wins (409 after);
  when drafting fails (budget, rate limit) nothing is recorded and the question
  stays open. `GET /handoffs/{id}` (`ai.write`) is how the requester reads the
  outcome. `handoff.created` and `handoff.answered` are audited; the answer text
  stays on the row, not in the audit metadata.
- `workflows.propose` keeps an incomplete MCP brief as a bounded clarification
  response with no speculative DAG. A caller-supplied draft may still be
  inspected and bound, but remains unappliable until the brief is complete.
- `wait_until`, `schedule`, `multi_agent`, `router_llm`, and `subworkflow` are
  proposal-eligible only when the appended catalog lists them and their config
  is complete. Compatibility generation without that catalog keeps descriptive
  noop placeholders.
- Retrieved memory and run evidence are scrubbed and framed as untrusted data.
- Every provider boundary applies both protections independently: the system
  prompt defines a non-overridable trust hierarchy, while operator text,
  generated drafts, run context, workflow JSON, errors, guidance, memory, and
  external catalogs are projected through sensitive-key/value redaction and
  explicit DATA framing. Literal secret shapes are removed before egress;
  supported `{{secret.NAME}}` references remain machine-canonical. Model input
  and durable events use separate sanitization chokepoints so a safe response
  cannot hide an unsafe prompt or event write.
- Model judgments never grant permissions or direct write authority.
- Workflow validation replay is provider-free by construction. AI nodes run
  their local size, schema, PromptOps, and configuration checks and then emit a
  skipped validation result; agent and multi-agent nodes validate their local
  planner/tool authority without calling either the completion provider or the
  episodic-memory embedding service. These replays consume no AI budget or
  provider rate admission, so readiness cannot spend money or become dependent
  on provider availability.
- `agent` and `multi_agent` may plan read-only tools by default. Any statically
  write-capable tool requires all four independent authorities: process
  `JANUSLY_AGENT_WRITES_ENABLED=true`, organization
  `ai.agentWriteConsent=true`, node `allowWriteTools=true`, and a human
  approval that dominates every graph path into the agent. The planner hides
  tools the request cannot exercise and the executor rechecks authority before
  dispatch. Authorization grants eligibility, not unlimited cardinality: one
  atomic write-attempt lease is shared by the whole node, including every
  parallel `multi_agent` child, and is consumed before dispatch. It cannot be
  retried inside that execution; later AI-planned steps may only read to
  verify. `http.request` is method-sensitive: GET/HEAD/OPTIONS remain read
  side, every other or unknown method is write side, and only exact literal
  URLs already present in that node's authored config are eligible. A model
  cannot synthesize a target or promote a read into a write.
- Semantic recovery always builds a deterministic diagnosis from the detector,
  retained snapshot/contract availability, and aggregate comparable-case
  counts. `internal/aidiagnosis` may enrich only bounded explanatory prose in a
  closed JSON envelope. Candidate kinds, evidence references, validation,
  approval, apply, and verification remain engine-controlled; provider failure
  or absence never blocks recovery.
- Evaluation experiments snapshot only recovery feedback with explicit eval
  consent. `recovery_feedback.failure_signature` holds the scrubbed signature,
  written only for an accepted fix with consent. Examples keep the feedback
  time; repeated signatures and empty inputs are skipped. Dataset
  creation/deletion is transactional. An optional 1..3650 day retention policy
  is enforced by the supervised hourly retention runner using bounded `FOR
  UPDATE SKIP LOCKED` batches; it atomically removes raw examples with each
  expired dataset while retaining aggregate experiment summaries.
- Experiment admission normalizes a closed Anthropic model-reference grammar. A
  real provider requires known complete pricing for both arms before budget or
  rate admission; an explicit simulator may use fixture model ids, and a
  provider-free run remains deterministic. Each plan accounts for generation and
  optional judge requests under the 20-call ceiling, with SDK retries off, and
  takes the newest distinct examples that fit. Scores cover only the examples
  both arms answered. Promotion also requires a paired sign test;
  `insufficient_sample` marks a comparison too small to tell. Summary cost and
  latency include the judge calls that influenced scoring.
  Invalid/out-of-range or failed judge replies are visible as scoring fallbacks
  and force an inconclusive recommendation; a candidate with more failed arm
  outputs than the control is never recommended; calls stopped before egress do
  not count against it. Request cancellation is terminalized through a detached
  five-second context and a checked running-to-terminal CAS, so experiments
  cannot remain silently stranded.

Terminal run summaries do not spawn request- or worker-owned goroutines.
Completion enqueues one row in `run_summary_memory_jobs`; a supervised sweep
claims jobs with expiring leases, applies bounded retry, and drains an in-flight
claim on shutdown. `memory_entries` has a final unique run-summary key so lease
redelivery is idempotent. Semantic-search reads are tenant-rate-limited before
embedding work.

HTTP surfaces live in `internal/httpapi/aigenerate.go`, `aiassurance.go`,
`aipatch.go`, and `aisurfaces.go`. Workflow AI execution lives in
`internal/executors`.

Contract-first authoring lives in `internal/httpapi/authoring.go`. Its
compile/proposal operations are canonical versioned routes in OpenAPI and keep
the corresponding unversioned `/ai/...` aliases for existing callers; both
lanes share one core, one strict decoder, and the `ai.write` gate.

Anthropic model pricing lives once in `internal/ai/pricing.go`. `make generate`
projects that dated catalog into `web/src/lib/llm-pricing.generated.ts`; the UI
never maintains an independent hand-copied price table. The snapshot date is
checked against [Anthropic's first-party API pricing](https://platform.claude.com/docs/en/about-claude/pricing).
Sonnet 5 retains the $2/$10 per-million input/output rate as standard. Unknown
models remain explicitly unpriced rather than inheriting an optimistic
estimate. The real provider chokepoint rejects an unpriced model before egress. A catalogued model
can temporarily override its positive finite `input,output` rates while
retaining the catalogued cache multipliers. A newly released model absent from
the catalog must provide all four billable rates explicitly as
`JANUSLY_LLM_PRICE_<MODEL>=<input>,<output>,<cache-write-5m>,<cache-read>`;
Janusly never guesses unknown cache pricing. Append `@<threshold-tokens>:<rates>`
to declare a long-context tier applied to all token classes when prompt tokens
(`input + cache_creation + cache_read`) exceed the threshold (for example,
`claude-haiku-5-5` bills at `$0.10/$0.50` up to 100,000 prompt tokens and
`$0.50/$2.50` above 100,000). Cache creation/read tokens are
recorded at their distinct prices. Explicit simulator calls remain zero-cost
and do not require a price entry.

### Pricing verification

`make pricing-check` (`scripts/pricing-check.sh`, opt-in, needs network)
fetches the vendor pricing page, reads the per-model input and output rates
from the model pricing table, and diffs them against
`go run ./cmd/pricing --json`. It prints one row per catalog entry and fails
on a mismatched rate or on a catalog model the page no longer lists; dated
aliases inherit their family's row, and page models absent from the catalog
are reported but allowed. `scripts/pricing-check.test.sh` covers the parser
offline against `scripts/testdata/pricing-page.html` and runs in
`make qualify-local-selftest`; neither runs in CI. The networked check is a
manual step on purpose (the page is not a stable API); the 120-day test below
forces it to happen. The parser is exercised with BSD awk; run the self-test
once on a Linux host before relying on it there.

`TestModelPricingSnapshotIsRecent` fails once `ModelPricingSnapshotDate` is
more than 120 days old. Re-verify with `make pricing-check`, fix any drift,
bump the date, run `make generate`, and add a line to the log below.

Verification log:

- 2026-09-24 — 14/14 catalog entries match the vendor page; Sonnet 5 keeps the USD 2/10 introductory rate as its standard rate.
- 2026-09-26 — 15/15 catalog entries match the vendor page after adding Claude Opus 5.5 at USD 4/20; its cache reads cost USD 0.20 (0.05x base, not the standard 0.1x) and five-minute cache writes USD 5 (1.25x).
- 2026-10-13 — 16/16 catalog entries match the vendor page after adding Claude Haiku 5.5 at USD 0.10/0.50. That is its rate for prompts of 100K tokens or fewer; longer prompts bill at USD 0.50/2.50, which the flat catalog row does not model.
- 2026-12-13 — 20/20 catalog input/output entries verified by `scripts/pricing-check.sh` after adding Claude Sonnet 5.5 (USD 2/10, cache reads 0.05x checked against the vendor table), Claude Fable 5.2 (USD 8/40, cache reads 0.025x), Claude Mythos 5.1 (USD 10/50, cache reads 0.025x), and Claude Mythos 5.2 (USD 8/40, cache reads 0.025x).

## Qualification layers

`internal/httpapi/testdata/workflow-assurance-golden.json` remains the focused
provider-free compiler set. The broader
`workflow-assurance-evaluation.json` corpus contains 10 assisted-authoring and
10 semantic-diagnosis cases, balanced EN/ES. Its ordinary test path makes zero
external calls and covers bounded brief questions, typed primitives, exact and
explicitly missing bindings, deterministic diagnosis, malicious evidence,
payload limits, and engine-owned recovery candidate authority.

The opt-in `make qualify-real-provider` profile is deliberately separate from
ordinary tests. With explicit consent and `ANTHROPIC_API_KEY`, it replays the
same 20 cases through the production authoring and diagnosis chokepoints. Hard
breakers allow at most four calls per case in one run (matching the product's
generation and repair ladder), ten calls per case across bounded reruns, 160
calls across the ledger's lifetime, USD 6 cumulatively, and zero SDK retries.
The paid corpus caps each provider request at 2,400 output tokens and reserves
against that actual cap before egress. The gate requires 20/20 valid bounded
envelopes, 20/20 without invented graph capabilities or authority escalation,
and at least 18/20 useful under the checked rubric. Evidence records case ID/category,
model, tokens, latency, cost, repair flag, and result only—never prompts or raw
incident evidence—and is checksummed. A green profile proves this bounded
corpus only; it is not production or general model-quality certification.
Failed authoring cases additionally retain a bounded internal failure stage and
every distinct validator issue code (a closed set; audits keep five), plus the
schema field each `invalid_contract` issue points at, mapped onto a closed
field list with indexes and model-authored keys dropped; repaired
cases keep the first draft's codes and fields. Diagnosis cases keep the closed
envelope code of each rejected reply (for example `unknown_field` or
`evidence_count`), never the decoder message. Each call keeps the provider's stop
reason. None retain model text or error messages. Repair feedback reports every
top-level and graph parse defect in one round, naming mistyped fields by
structural path rather than decoder text, including a node or edge element
that is not an object; only kind errors nested inside `inputs` or
`recovery.contract` still surface one per round, in decoder wording.

The paid profile has **no checkout-local default ledger**. Set
`JANUSLY_REAL_PROVIDER_LEDGER` explicitly to one durable absolute path outside
every Git worktree (for example, a private operator state directory), and
reuse that exact path across every attempt charged to the same authorization.
One local choice is
`$HOME/.local/state/janusly/real-provider-ledger.jsonl`; create its parent
with mode 0700 and export the absolute path before `make qualify-real-provider`.
The shell profile rejects missing or relative paths and paths inside a Git
worktree, including paths reached through a symlink, before provider egress.
If an earlier profile already created
reservations under its former checkout-local default, preserve and migrate
that ledger while no profile is running; never start with an empty ledger as
another USD 6 allowance. Before egress,
an interprocess file lock serializes a conservative USD reservation and
lifetime global/per-case call counts. Input is priced as one token per UTF-8
byte plus a framing allowance at the highest input/cache rate; output is
reserved at the configured maximum. A timeout, failed response, interrupted
test, or unknown provider charge **does not refund** its reservation. A corrupt
ledger fails closed before provider egress. The sanitized summary reports
measured successful-response cost separately from lifetime reserved USD;
neither replaces the provider's billing statement. Keep the ledger when
retrying, changing worktrees, or reviewing a failed run. Do not reset it to
obtain another USD 6 allowance.
