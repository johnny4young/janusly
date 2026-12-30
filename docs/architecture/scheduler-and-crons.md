# Scheduling and maintenance

Schedules are durable PostgreSQL rows evaluated by supervised loops in the
Janusly process. Workflow deletion disables scheduling; restoration rebuilds
active schedule state from the latest workflow version.

Cron expressions are evaluated in UTC only: a schedule entry stores no time
zone, its five fields are read against the UTC clock, and the persisted
`next_fire_at` is a UTC instant. The schedule editor's preview renders those
instants in the browser's own zone so an operator sees local wall-clock times
while authoring in UTC. A per-schedule time zone is a known gap tracked for a
later baseline edition; until then a workflow that must fire at a local hour
declares the UTC equivalent.

Approval and form deadlines use generation-bound durable checkpoints. A stale
deadline cannot overwrite manual resume, cancellation, or a newer deadline.

Maintenance covers retention, stalled-task reaping, recovery campaign pacing,
subworkflow reconciliation, memory consent purge, upstream health, and
supervised auto-healing. Every loop is bounded, restartable, and drains during
shutdown.

The run purge locks a batch of expired runs, checks again that no other run
started from them, and deletes them in one transaction. A start locks its source
run or event in share mode, so it never waits for another start, only for a purge
that already holds the row.

After the row purge, the retention loop deletes the files of purged runs and
events. It leases up to 100 due rows for 30 minutes in a short transaction,
deletes their files with no transaction open, and then removes the rows, so
several instances never share a file and a crash only delays it. A pass stops
after five minutes, or after eight failed deletes without a success in a batch.

The weekly digests that are due have an hourly loop of their own. A pass stops
after ten minutes and the next one starts with the organizations that have
waited longest. See
[platform services](platform-services.md#runtime-pools-and-background-supervision).

## Concurrency posture

Each scheduled tick is identified by its logical due time. The first claim
stores that time on the entry (`claimed_due_at`) and every later claim returns
it until the entry advances, so a lease that expires mid-batch, a crash before
the clock advances, or a second process claiming the same entry all key
run-start idempotency and rollout assignment on the same tick and resolve to
one run. Only the holder of the current claim advances the entry, and a tick
whose run already started is recorded before anything else is checked. A tick
that fails on a read, a start or the clock advance keeps its claim, retries
after the lease and marks the sweep unhealthy. A tick that can never run is
dropped with one `schedule.tick.dropped` audit row and the entry moves to its
next cron occurrence: the paused workflow, an entry version that no longer
parses, invalid input, or a rollout arm that is missing, fails validation or
lacks the schedule trigger. An entry version that parses with validation
issues still starts without a rollout and fails at its first step, as
[snapshot compatibility](run-model.md#snapshot-compatibility) describes; under
a rollout the same version is an arm that cannot run. Auto-healing candidates, replay-campaign items, upstream health sources,
and alert dispatches are claimed before their work begins rather than after,
and post-commit effects belong to the transaction that won its compare-and-set.

## Stalled-node reaping

A `running` node whose worker has sent no heartbeat for the reaper threshold
(`JANUSLY_REAPER_THRESHOLD_MS`, default one hour, floor fifteen minutes) is failed
into the dead-letter queue. A node is never re-executed behind an operator's back.

A live node has its own limit. Agent, multi-agent and loop nodes may run until one
minute before the threshold; other types have shorter fixed budgets. A node that
reaches its limit fails with `NODE_TIMEOUT`. Raise the threshold for a deployment
whose agents or loops legitimately run longer.

The reaper cadence, requested threshold and floor are validated once at boot and
injected into the engine. Scoped stalled-node drills use the identical effective
threshold, including deployments configured above 24 hours; they cannot infer a
different policy from a later environment read. Both HTTP and stdio entry points
use this configuration. See [configuration](../configuration.md#process-reaper-settings)
for ranges, restart semantics and the explicit floor-override warning.
