# Experience authoring

Janusly integrates an authoring-owned, local `DecisionProvider` with the existing
HTTP proposal pipeline and explicit editor review behind default-off gates.
Sources are opt-in, immutable versions from the same organization, not generic
semantic-memory hits. The ordinary authoring path remains unchanged when disabled;
routing and recovery keep their independent authority boundaries.

See [registering and reviewing examples](../runbooks/authoring-experiences.md)
for the operator procedure, and [AI pipeline](ai-pipeline.md#experience-assisted-authoring)
for process modes, admission, fallback and receipt revalidation.

## Policy and authority

A provider proposes one of four closed modes: REUSE, ADAPT, GENERATE or ESCALATE.
The independent policy validator recomputes admission from a caller-owned
projection and rejects stale/invented references. Only a valid receipt contains
the exact workflow and immutable version reference to resolve later. The
projection's eligibility facts must be obtained from scoped readers, not model
output or generic memory metadata. Artifact resolution, current consent,
binding, assurance, readiness and explicit Apply remain separate requirements.

REUSE requires exactly one retained, readable, compatible, same-organization
version and an exact canonical structured brief. The key preserves every field,
ordered list and literal machine identifier without inference or case folding.
ADAPT additionally requires an explicit workflow-name edit only. Configuration,
secrets, approval, effects, topology, trigger timing and child pins cannot be
adapted. A canonical governed recipe retains precedence. Missing exact matches
request GENERATE without granting provider admission; incomplete intent, missing
consent, ambiguity, truncation or unsupported edits require ESCALATE.

Eligibility uses registration, immutable-version availability, retention and
revocation as of a supplied instant. These predicates must also precede top-K
in any persistent reader; this pure contract does not perform a query. A maximum
of five candidate summaries fits in an 8 KiB request. Proposal decoding accepts
one strict JSON object bounded to 4 KiB. Input is copied for the provider and
validated against a separate snapshot. Cancellation fences late responses;
local implementations must honor the 200 ms stage deadline synchronously.

Receipts use closed reasons, rules/fixture provenance and a versioned policy;
they do not expose confidence, verified outcomes or execution permission. Brief
keys are internal matching data, not audit or metric dimensions. There is no
new paid provider, model, embedding process, worker or execution callback.

## Explicit saved-version registry

Registration is an opt-in command, never an automatic consequence of Save,
Apply, a successful run or a model-created memory row. The process gate
`JANUSLY_AUTHORING_EXPERIENCE_ENABLED` is a strict boolean and defaults to false.
Registration and listing also require `JANUSLY_MEMORY_ENABLED=true`, tenant
`ai.authoringExperienceEnabled=true`, `memory.enabled=true`, and exact allowed
kind `workflow_vector`. Malformed or absent required tenant consent is closed.

The same-origin versioned commands are:

- `POST /v1/authoring/experiences/register`: exact `workflowId`, saved `versionId`
  and a complete structured `brief` with all fields/arrays present.
- `GET /v1/authoring/experiences?workflowId=...`: at most five active provenance
  records in registration-time/identity descending order, plus `truncated`.
- `POST /v1/authoring/experiences/revoke`: exact registration `id`; idempotent and
  still available when consent/process gates are closed.

All three require existing `ai.write` and `workflows.read`; mutations additionally
require editor rank and `workflows.write`. Organization and actor come only from
centralized authentication, never the body. Requests reject unknown, duplicate
or differently cased keys, explicit nulls, invalid UTF-8 and lossy normalization.
Briefs are bounded to 8 KiB in both canonical JSON and stored jsonb text;
command objects allow only 512 additional bytes for
reference fields/framing. Secret-shaped material is rejected rather than changed
into a redacted key that could match a different authoritative intent.

The registry stores a validated canonical brief and references, not a duplicate
DAG, credential value, prompt or run snapshot. Composite foreign keys enforce
organization/workflow/version identity. Registration privately parses the exact
saved version, rejects deleted parents and checks the current workflow validator
and capability/intent binder. It never substitutes the latest version. List and
command responses contain provenance only, with `outcomeEvidence: "unknown"`.
Audits record registration identity and closed policy/outcome metadata, not briefs,
content hashes, source graphs or provider errors. Only a new registration or
an active-to-revoked transition is audited; duplicate registrations and repeat
withdrawals return the existing state without another audit event.

Sorted consent-row locks fence insertion against concurrent revocation. A database
trigger invalidates active registrations atomically when tenant consent is disabled,
deleted or no longer includes `workflow_vector`; rollback also rolls back revocation.
Re-granting never resurrects old registrations. Duplicate explicit requests preserve
the original identity/deadline. Retention follows `workflow_vector` policy (180 days
by default, validated tenant override up to 730); expired registrations may be
explicitly registered anew, never silently renewed. Existing supervised retention
and memory-consent sweeps remove expired/revoked references. Version/workflow hard
deletion cascades; soft-deleted parents are excluded immediately. No new worker,
loop, inference process, embedding call or provider completion is introduced.

The registry itself does not select proposals or grant automatic reuse. The
review pipeline separately re-reads stored sources and checks current consent,
binding and policy before returning a proposal for explicit review.

## Local decisions and exact copies

`RulesProvider` predicts the closed mode from the bounded projection without
receiving expected labels or making network calls. Policy admission remains a
separate snapshot/recomputation. A copied source passes receipt/reference checks,
canonical parsing, current capability/intent binding and workflow validation.
The new unsaved draft has a fresh identity and only an explicitly requested
workflow-name edit; graph identities, configuration, effects, approvals, timing,
outputs and child pins are not repaired or changed. Incompatible sources are
rejected rather than silently upgraded. Source bytes remain unchanged.

The copy primitive consumes a privately supplied exact artifact, not provider
output. It does not itself grant read authority or query the registry: a live
caller must still re-read the source and fence current consent/deletion. The HTTP
review pipeline uses this primitive after admission; editor Apply revalidates the
exact reviewed receipt and detached graph before copying to an unsaved canvas.
Save, validation and Run retain their independent checks.

## Live registered-version boundary

The private registry reader derives consent and its current instant from the
server, not caller/model projection bits. The supplied catalog and organization
must come from the centralized authorized caller. Temporal, tenant, brief-key,
policy, retention and source-size predicates precede a bounded source-work scan.
Current reads reject any tombstone; historical SQL applies explicit as-of dates
but cannot infer historical consent from mutable configuration. The offline
replay therefore consumes independently frozen consent snapshots.

The reader scans at most six exact source graphs plus one sentinel, without
N+1 queries or an unbounded history walk. Compatibility is checked using the
current binder and workflow validator before the final five-candidate top-K.
If the source horizon cannot establish completeness, `truncated` requires
review; it never fabricates an empty match or chooses an arbitrary first row.
A brief whose matching candidates would overflow the bounded decision request
is treated the same way: the candidates are withheld and `truncated` requires
review instead of failing the decision.
Historical matching has an organization/key/time index and explicit C-collation
identity ordering, consistent with the frozen replay across database locales.

Resolution re-reads all matching candidates and the exact source. New ambiguity,
revocation, deletion, expiration, catalog/brief drift or unsupported edits
invalidate the prior receipt instead of substituting the latest version. Sorted
exclusive consent-row locks are acquired initially for resolution, avoiding
lock upgrades and fencing both registration and consent writers. Source/version
row locks fence mutation through the copy's admission point. Registration and
ordinary provenance listing retain their shared consent locks. The stage remains
bounded to 200 ms with caller cancellation terminal. Decision, resolution and
listing change no data, so they commit without waiting for a WAL flush; only
registration commits durably. The reader itself never
calls a provider, saves a draft or grants Apply/Run permission. At HTTP admission,
an initial operational lookup failure may preserve the existing generation path
once while the parent request is alive. Source incompatibility or failed
revalidation of a reviewed receipt instead blocks the copy without requesting
replacement generation. The [AI pipeline](ai-pipeline.md#experience-assisted-authoring)
defines these distinct failure paths; the [frontend boundary](web-frontend.md)
fences deferred results and pending Apply snapshots.

## Verification and PostgreSQL fixture coverage

Core decision, projection, eligibility, brief-compilation, and source-copy
invariants live in `rust/crates/janusly-core/src/authoring.rs` and
`rust/crates/janusly-db/src/authoring.rs`, wired into the HTTP review and
registry routes in `rust/crates/janusly-server/src/routes/authoring.rs`. Run
the workspace unit and PostgreSQL integration suites with:

```sh
make test
make test-integration
```

The rules-based decision contract is evaluated against balanced EN/ES
authoring cases across all four closed modes (REUSE, ADAPT, GENERATE, ESCALATE),
covering fixture-proposal validation, legacy recipe/template selection and
binding, chronological consent/retention/revocation filtering before stable
top-K, and exact source copying through the live validator.

Reports preserve every outcome and denominator, including invalidated reuse,
cancellations and escalation. Canonical recipe construction is counted separately
from requests for the generative path; neither grants provider admission.
Generation requests avoided by selecting a source
are counted separately from requests deferred to review. Actual logical model
calls and transport requests are both zero in provider-free mode. No real calls
avoided, probability, semantic-model accuracy, successful business effects or
time saved are inferred from synthetic decisions.

Live registry behavior (registration, exact copy, descriptive adaptation,
tenant isolation, new ambiguity, revocation, cancellation, and default-off
gating) is verified against an isolated PostgreSQL 18 database by `make verify`
and `make test-integration` (`rust/crates/janusly-server/tests/dag_engine_e2e.rs`).
The 200 ms decision-stage ceiling, caller-cancellation termination, and bounded
source scans hold under both unit and PostgreSQL integration coverage.

See [AI pipeline](ai-pipeline.md) for the existing authoring authority boundary.
