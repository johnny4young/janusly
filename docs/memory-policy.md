# Runtime memory policy

Janusly memory is an optional, tenant-controlled aid for workflow generation,
recovery suggestions, and operator context. It is never an authorization or
policy source.

## Gates

Memory is active only when both conditions are true:

1. `JANUSLY_MEMORY_ENABLED=true` for the process;
2. the organization enables memory and at least one allowed memory kind.

When either gate is closed, recall and commit paths return without provider
calls or storage writes.

## Storage and retrieval

Memory rows are organization-scoped in PostgreSQL 18 and retain workflow/run
attribution when created from an execution. The implemented
embedding protocol is Ollama, using BGE-m3 by default; Janusly does not expose
provider names it cannot execute. Recall is bounded by kind, count, similarity,
and organization scope. Agent episodes use a same-workflow-first tier before
the database limit, followed by organization-wide semantic matches; ordinary
`vector.search` remains organization-wide and similarity-first. Commit content
and provider-bound queries are limited to
64 KiB; metadata is sanitized and limited to 16 KiB. Oversize text is rejected
rather than semantically truncated. Raw secret-like material and exact
secret/environment values resolved for the current execution are scrubbed
before provider calls, storage, and recall output.

Recalled text is framed as untrusted data. It cannot override permissions,
write consent, workflow validation, recovery policy, or system instructions.

## Retention and audit

Consent revocation schedules durable deletion. Retention sweeps delete expired
entries, and memory creation, recall failure, purge, and consent changes are
auditable without logging recalled content or credentials.

`memory.retentionDaysByKind` is a validated JSON object. Empty means the
defaults below; a partial object overrides only the listed kinds. Unknown
kinds, fractional/non-positive values, and values above the per-kind maximum
are rejected before persistence and ignored defensively if found in a legacy
row.

| Kind | Default days | Maximum days |
| --- | ---: | ---: |
| `recovery_rationale` | 180 | 730 |
| `run_summary` | 90 | 365 |
| `runbook_fragment` | 365 | 36,500 |
| `patch_rationale` | 365 | 730 |
| `generated_workflow` | 365 | 730 |
| `workflow_vector` | 180 | 730 |
| `agent_episode` | 180 | 730 |

Each committed entry resolves the active tenant override for its own kind and
freezes the resulting `retain_until`; later configuration changes affect new
entries. The per-org data retention sweep deletes rows in bounded batches once
`retain_until` passes. An organization that needs a shorter limit across every
kind can set an age ceiling by `created_at` (`retention.memoryEntriesDays` /
`JANUSLY_RETENTION_MEMORY_ENTRIES_DAYS`, 7..730 days); whichever fires first
then wins, including for entries already stored. The default, `0`, sets no
ceiling. Rows with an active legal hold (`hold_until > now()`) are exempt from
the data retention sweep until the hold expires.

See `rust/crates/janusly-core/src/ai.rs`, `rust/crates/janusly-server/src/ai_runtime.rs`,
`rust/crates/janusly-server/src/background_loops.rs`, and
`rust/crates/janusly-server/src/routes/ai_surfaces.rs`.

## Explicit authoring experiences

The separate reference registry described in
[experience authoring](architecture/experience-authoring.md) shares the memory
process/tenant consent and exact allowed kind `workflow_vector`, plus default-off
authoring gates. It stores no vector or duplicate DAG and makes no embedding call.
Registration is explicit on an immutable saved version, not a successful-outcome
label. Disabling/deleting the relevant tenant consent atomically revokes existing
registrations; re-granting requires fresh explicit registration. The process gates
(`JANUSLY_MEMORY_ENABLED`, `JANUSLY_AUTHORING_EXPERIENCE_ENABLED`) only suspend
reads and registration: unexpired, unrevoked rows become eligible again when a
gate is restored, so withdraw tenant consent to revoke. Existing maintenance
sweeps physically remove expired/revoked rows; request-time eligibility closes first.
The list and audit surfaces omit briefs, matching keys and graphs.
