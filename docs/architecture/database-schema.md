# Database schema

Janusly supports PostgreSQL 18 only. The complete fresh-install schema lives in
`db/migrations/00001_baseline.sql` (embedded by
`rust/crates/janusly-server/src/migrate.rs`); migration state lives in
`janusly_schema_version`.

The runtime does not upgrade databases created by another schema generation.
Startup checks schema completeness before opening public listeners: every
baseline has the same version number, so it reads the required tables, columns
and constraints and refuses a database from another baseline. Running
`janusly migrate` twice is safe.
Migration and startup schema inspection (`rust/crates/janusly-server/src/migrate.rs`)
accept the runtime PostgreSQL URL and run on a single-connection SQLx pool under
a session advisory lock; pool-only parameters such as `pool_max_conns` must not
be forwarded to PostgreSQL as server settings.
The [binary/snapshot/schema compatibility matrix](../local-deployment.md#binary-snapshot-and-schema-compatibility)
defines replacement and isolated restore; matching migration-source hashes
are necessary but do not by themselves qualify a different executable.

`schema.sql` is generated from an empty migrated database as the committed
schema snapshot:
`scripts/verify-isolated.sh schema` (or `make schema` against a migrated Compose
project) writes it, `make verify` regenerates it and fails on drift, and it is
never edited by hand — a schema change is an edit to the baseline migration
followed by that regeneration.
SQLx queries and organization-scoped repositories live in
`rust/crates/janusly-db/src/`, and higher layers call those tenant-scoped
repository modules.

Every workflow-version append (save, rollback, and solution-pack import) locks
the active parent and commits the parent name, next immutable version,
inherited SLO, optionally replaced upstream declarations, and PostgreSQL
schedule-entry replacement in one transaction. SLO mutation remains the
separate admin-only chokepoint; an editor save can inherit but cannot replace
it. The parent lock is shared with rollout creation, so a save
cannot appear behind an active traffic split. Bounded retries handle only the
two known unique-write races; all other database errors fail closed. A rollback
copies the selected DAG exactly but carries the current reliability policy
forward rather than silently restoring an obsolete or empty declaration.
The admin SLO mutation takes the same parent lock before reading and updating
the latest version, so a concurrent save or rollback cannot strand a newly
declared policy on the version that just stopped being latest.

Each version records its `source`, checked against the write paths:
`editor` for a canvas save or pack import, `ai_apply` for a save of an applied
AI proposal or suggestion, `recovery` for a recovery patch, `mcp` for an MCP
save or a published agent draft, and `rollback`. A save request may name only
`editor`, `ai_apply` or `recovery`; the engine refuses an append without a
known source. `created_by` stays the saving principal: a person, or
`agent:<client id>` for an agent's own save or publication.

The durable workflow queue uses PostgreSQL rows plus `janusly_wake` and
`janusly_run_events` notifications. Notifications reduce latency but do not
replace polling or durable state.

Best-effort semantic indexing has its own durable queue,
`run_summary_memory_jobs`. `(org_id, run_id)` is the producer idempotency key;
lease tokens protect finalization from stale workers, while a partial unique
index on `memory_entries (org_id, run_id, kind)` is the final `run_summary`
deduplication boundary.

Weekly digest delivery uses `org_digest_state` as a resumable batch rather than
as a pre-send timestamp. Its lease token is the multi-replica claim and
`delivered_recipients` holds the addresses already taken, each recorded before
its message leaves and marked `unconfirmed` until the provider accepts it. A
message that was certainly not sent gives its address back, so a later pass
retries only that one.

`organizations.owner_user_id` is the durable organization authority. Database
triggers protect the matching `org_members` row from role/user-id mutation or
deletion across every write path; the HTTP layer adds owner-specific errors and
an audited transactional transfer operation.

`invitations (org_id, email)` is one current lifecycle row, not the immutable
history. The unique key plus a shared transaction advisory lock serializes
create, accept, and revoke. Reactivating an accepted or revoked invitation
replaces its opaque id and resets it to pending; audit rows retain prior
transitions.

`trigger_events.submitted_by` is who sent the event, from the authenticated
request: a user, an `agent:*` client, `service-token:<suffix>`, or a `system:*`
actor for a verified provider webhook. `NULL` means unknown. Like
`runs.created_by` it can name a person: it is deleted with its row by run
retention, the event list does not return it, and the approval requests of its
run name it among the requesters.

## Tenant columns on run rows

`run_nodes`, `run_loop_items`, and `run_events` carry `org_id NOT NULL` alongside `run_id`. The
hot writers — run start, the claim's `node.running` event, executor events,
`for_each` item checkpoints, and the completion-family event buffer — stamp it
from the tenant they already hold; every other insert path is stamped by the
`stamp_run_row_org` trigger from the run row, so a node, loop item, or event can
never exist without its organization and a row for an unknown run is refused.
The run-retention purge deletes `run_loop_items` alongside `run_nodes` and
`runs`, and makes the purged rows' files due in `stored_objects`. That ledger
has no foreign key on purpose: a row outlives its run or event until the file is
gone. `check_after` only says when to look again; a missing owner is what allows
the delete. Tenant-facing reads (run detail,
reports, comparisons, the event stream, the MCP server) use the `ForOrg` query
variants that scope by the row's own `org_id`: a run id alone, however it was
obtained, never returns another organization's rows. Engine-internal reads
stay run-scoped because the claim already carries the tenant.

Every run event stores its `actor`, with the ids the rest of the schema uses:
a member's user id, `agent:<clientId>`, `service-token:<suffix>`,
`agent-step:<nodeId>` for an agent or crew step's own events, `ai:janusly`,
or an automation id such as `system:engine` or `system:scheduler`. The engine
writes it on every insert: who started, resumed, decided, cancelled or redrove
the run, the step for agent events, and `system:engine` for everything it does
on its own. A service token is credited as `service-token:<suffix>` even when
its caller names a user id, and the stdio MCP server's own principal (`mcp`)
counts as the system. The column defaults to `system:engine` for raw inserts,
refuses an empty actor, and archived events keep it.

History pages order run events by `(created_at, id)`, and `created_at` has
millisecond precision. Event ids are UUIDv7, which ascend in generation
order within one process, so a step's events written within one millisecond
keep their order. Across HA instances the ids carry each host's
sub-millisecond clock, so cross-instance order within a millisecond depends
on clock synchronization.

Timestamps follow when a step stamped its event, not when it committed, so
the SSE stream pages by `run_events.seq` instead. The `run_events_assign_seq`
trigger takes every insert, COPY included, from the run's
`run_event_sequences` counter row. That row stays locked until commit, so a
later commit always carries a higher seq and a reader's cursor can never pass
an event that has not committed yet. Inserts into different runs never wait
on each other. A transaction that appends events holds its run's counter until
it commits, so it appends them after its other row writes, as the
completion-family buffer does. Frame ids are the seq; a legacy
`<iso>|<id>` cursor resumes at that event's seq.

## Tenant-scoped substring search

Active workflow name/id and non-validation recovery node id/run id/error-message
substring searches use two partial `pg_trgm` GIN expression indexes from the
fresh baseline. Each expression joins its searchable fields with a control
separator that the HTTP boundary rejects, so one index preserves exact
per-field substring semantics without maintaining five separate GIN indexes.
The partial predicates match the production queries (`deleted_at IS NULL` and
`replay_mode IS NULL`) and avoid indexing tombstones or validation evidence.

The organization-first Btree indexes remain independent and every query still
has a mandatory organization predicate. PostgreSQL may combine tenant and
trigram indexes or apply the organization predicate after a highly selective
trigram lookup; neither plan can cross the tenant boundary.

Search terms are limited to 100 Unicode code points and need one contiguous run
of at least three letters or numbers. This is a performance boundary, not only
input validation: a `LIKE`/`ILIKE` pattern with no extractable trigram can
degenerate to a full-index or table scan. `%`, `_`, and `\` are escaped and
matched literally once the term passes that boundary.

## Handoffs

`handoffs` holds the questions Janusly AI asks a person to finish a draft: the
asking actor, the requester, the question and the draft context (prompt, brief,
answers so far) as JSON. A partial unique index keeps one open handoff per
requester and context digest, so a repeated request returns it; checks bind an
answered row to its answerer, answer, time and outcome. Partial indexes serve
one organization's open questions and the day's answers.

## Authoring experience references

`authoring_experiences` contains bounded canonical intent briefs and exact saved
version references, not copied DAGs or credentials. Composite organization/workflow/
version foreign keys prevent cross-tenant registration. Active source/key/policy
uniqueness preserves idempotent identity and retention; explicit revocation allows
a new registration without reviving history. A consent trigger on `org_configs`
revokes registrations in the same transaction as withdrawal. Scoped, ordered list
indexes support a five-row result plus truncation sentinel; all availability and
retention predicates precede LIMIT. A full (non-partial) source index serves the
workflow/version cascades and the per-org consent purge, which partial active-row
indexes cannot. Expiry/revocation indexes support the existing bounded maintenance
sweep. See [experience authoring](experience-authoring.md).
