# AI surfaces

Janusly uses a provider-neutral Rust client in `rust/crates/janusly-core/src/ai.rs`
and `rust/crates/janusly-server/src/ai_runtime.rs`. The supported
completion posture is Anthropic with `claude-haiku-5-5`; embeddings are
independent and may use self-hosted Ollama. Completions send
`output_config.effort: low` so default provider-side thinking cannot consume a
short output cap; the Haiku 4.5 and Sonnet 4.5 families, which reject the
field, are called without it.

## Guarantees

- Every provider call is wrapped and returns a deterministic fallback envelope
  on missing credentials, timeout, quota failure, malformed output, or schema
  rejection.
- Provider telemetry is recorded from the central client. A telemetry failure
  never changes the user result.
- Organization recorded-spend thresholds and output limits are checked before
  each provider call. The budget control is not an atomic prepaid reservation:
  concurrent or already in-flight calls can finish above the threshold.
- Prompt context is scrubbed, bounded, and framed as data rather than policy.
- Generated or patched workflows always pass deterministic workflow validation
  before being returned.
- Model output never grants mutation authority. The API, permissions, consent,
  readiness checks, and execution engine remain authoritative.
- Workflow validation and readiness never contact the completion provider or
  episodic-memory embeddings. They exercise only local configuration/schema/
  PromptOps/tool-authority checks, return explicit skipped evidence for AI
  execution, and consume no provider budget or rate admission.

## HTTP surfaces

- `POST /ai/generate-workflow`
- `POST /ai/explain-workflow`
- `POST /ai/review-workflow`
- `POST /ai/suggest-improvement`
- `POST /ai/patch-workflow`
- `POST /ai/explain-run`

The React AI Studio consumes these routes and clearly labels provider-backed
and fallback results. The Home Operator panel consumes the two explain routes
with the same labels, and cites a run only from the `report` the response returns.

## Registered authoring examples

The optional, default-off experience layer can reuse an exact registered saved
version or adapt only its name. It requires explicit process and tenant consent;
registration is not approval or proof of a successful business effect. The
existing contract-first proposal path returns a source-bearing review receipt,
and Apply revalidates that receipt before copying to an unsaved canvas. No source
is harvested automatically, and Save/Run remain separate.

Use [registering and reviewing authoring examples](runbooks/authoring-experiences.md)
for the operator procedure. [Experience authoring](architecture/experience-authoring.md)
and the [AI pipeline](architecture/ai-pipeline.md#experience-assisted-authoring)
describe exact-match policy, default-off/shadow/review modes, fallback and privacy
limits. REUSE/ADAPT need no new model; GENERATE uses existing provider admission.

## Engine surfaces

The `ai`, `agent`, and `multi_agent` workflow task types resolve tenant-safe AI
configuration in `rust/crates/janusly-server/src/ai_executors.rs` before calling
`rust/crates/janusly-server/src/ai_runtime.rs`. Sequential multi-agent execution
may use the bounded summaries of completed agents; parallel execution may not.

Agents are read-only unless four gates agree: process
`JANUSLY_AGENT_WRITES_ENABLED`, tenant `ai.agentWriteConsent`, node
`allowWriteTools`, and human approval on every path into the node. Safe HTTP
reads are method-sensitive and limited to literal targets already authored in
the node. The planner sees only currently eligible capabilities, and the
executor independently enforces the same boundary.

Provider prompts never receive raw workflow/run structures. Sensitive keys and
resolved values are redacted, literal credential shapes are scrubbed, and
operator/model/external text is labeled as data under a non-overridable system
policy. Janusly template references remain intact because they name a runtime
lookup rather than carrying the secret value.

## Evaluation experiments

The Experiments surface compares a control and candidate against an immutable
snapshot of recovery feedback that was explicitly consented for evaluation.
Datasets may be kept until manual deletion or assigned a 1..3650 day retention
period. The supervised hourly retention sweep deletes an expired dataset and
its raw examples atomically; completed aggregate experiment summaries remain as
non-sensitive evidence.

Consent is one unticked box on a validated recovery fix, shown before Apply, or
`evalConsent: true` on `POST /recovery/feedback`. A run sends the failure
signature of each consented example to the AI provider, plus the operator
comment if there is one, with the list of valid fix types. The accepted fix type
goes only to the LLM judge.

The signature is saved with the feedback at that moment, so the example outlives
its dead letter and expires with `retention.recoveryFeedbackDays`. Feedback
without consent stores no signature. Sending the same decision again renews its
row instead of adding one.

Consent for one fix cannot be withdrawn. Deleting a dataset removes its copy of
the example, but a new dataset includes it again until the feedback expires.

A dataset scrubs signatures and comments when they are stored, read and sent, and
a signature is scrubbed before it is shortened. The scrub hides:

- known token formats, such as `ghp_` or a bearer token;
- the user part of a URL, and query or fragment values under one of the names
  below;
- `key`, `sig`, `signature`, `auth` and `sid` values, and a `code` that is not a
  number of up to three digits, in a URL or a form with several parameters;
- text that follows `:`, `=` or `>` after a name containing `password`,
  `passwd`, `pwd`, `passphrase`, `secret`, `token`, `jwt`, `credential`,
  `cookie`, `authorization`, or an API, access, account, auth, encryption,
  private, secret, signing or subscription key. A quoted value is hidden up to
  its closing quote when the next key or a closing bracket follows; anything else
  is hidden up to the end of the text;
- the same after such a name in quotes when `value` comes next
  (`{"name":"x-api-key","value":"..."}`, `key="Password" value="..."`) or the
  next item of a list, also in quotes (`["x-api-key","..."]`).

Text after such a name stays when it holds nothing but status words
(`password: required`), is empty, `null`, `true` or `false`, is a token count, or
follows a tokenizer, an error class, a missing secret or an expression token. It
also stays after the URL of a failed request (`Post "https://.../token": dial tcp`)
when that URL has no query and a connection, TLS or timeout error follows. For a
closed connection, a blocked address or the redirect limit, only the cause stays,
with the blocked address if it is IPv4.

A list stays when the message announces it as names: after `missing` or
`required` with a word such as `fields` or `properties`, after `expected one of`
or `be one of`, or after `expected` when it ends in `or`. Each item must be quoted
and hold only letters, `_`, `-` or `.`, without brackets around the list. What
follows the list is hidden unless it is only status words.

The scrub does not find a credential without a known format or such a name. It
also misses one that only a space separates from its name
(`--password hunter2`), the part of a URL value after a space, a pair with the
value first, another key in between or a name without quotes, and a list item
when it or the name has no quotes.

Every run is advisory and bounded to 20 provider requests, including LLM-judge
calls: 10 examples, or 5 with `llm_judge`. A larger dataset runs on its newest
examples. A repeated failure counts once, whatever its comments, with its latest
consented fix. Failures whose error has no message are told apart by comment.
The saved history shows the examples used, not the dataset total. SDK retries
are disabled. Model comparisons accept only normalized Anthropic model
references; when a real provider is configured, both models must have complete
known pricing before the experiment is admitted. Without a provider, the run
still terminalizes deterministically as inconclusive.

The summary counts generation and judge spend and latency together. An LLM-judge
response must be one finite number in `[0,1]`; invalid or unavailable judgments
retain a deterministic score for diagnosis but mark the comparison inconclusive.
The score compares only the examples both arms answered, and is unknown when
there are none (`comparedCount` is 0). A promotion needs a
mean gain of 0.05 and an exact one-sided sign test at 0.05 over them. That takes
at least 5 clear wins, so at least 5 different failures, and all 5 of 5 with
`llm_judge`. With fewer than 5 such examples, or a gain or loss of 0.05 that
fails the test, the result is inconclusive with the reason
`insufficient_sample`. Janusly also refuses to recommend a candidate that
produced more failed outputs than the control; calls that Janusly itself
stopped, such as at the rate limit, do not count. A canceled HTTP request cannot
strand a run in `running`: terminal persistence uses a separate five-second
finalization context and records the failure explicitly.

Setup has three steps: Dataset, Control vs candidate, and Scorer and run. A
disabled Run comparison names the first thing still missing.

The comparison shows the aggregates in each summary, with either arm as the
baseline. The recommendation always compares candidate with control. Failed
examples add no cost or latency, so those two metrics get no better or worse
verdict when the arms finished different counts, and cost gets none when the
arms measured cost on different call counts. A judge fallback scores by token
overlap and records no judge latency, so score and latency get no verdict then.
Score changes under the recommendation's 0.05 floor, or with too small a sample,
get no verdict. A cost with no measured calls stays unknown and is never
compared. Summaries hold aggregates only, so a per-example view needs
per-example outputs and scores to be persisted first.

See [AI pipeline architecture](architecture/ai-pipeline.md) and
[memory policy](memory-policy.md).
