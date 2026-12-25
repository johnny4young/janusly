-- Runs, nodes, events, subworkflows: lifecycle reads and writes.

-- name: InsertRun :exec
INSERT INTO runs (id, org_id, workflow_version_id, status, input_json, created_by, replay_mode, validation_evidence_level,
  parent_run_id, parent_node_id, parent_link_kind, workflow_rollout_id, workflow_rollout_variant, trace_id,
  workflow_id, trigger_kind)
VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16);

-- name: RunNodeSupersededByRerun :one
-- Walks the whole rerun lineage, siblings included. A later run that ran or will
-- run the step, or any other run holding its success, makes a replay a repeat. A
-- later clone of a failure is skipped, and an earlier failed attempt supersedes nothing.
WITH RECURSIVE up AS (
  SELECT r.id, r.parent_run_id, r.parent_link_kind FROM runs r
  WHERE r.org_id = sqlc.arg(org_id) AND r.id = sqlc.arg(run_id)
  UNION
  SELECT p.id, p.parent_run_id, p.parent_link_kind FROM runs p JOIN up ON p.id = up.parent_run_id
  WHERE up.parent_link_kind = 'rerun' AND p.org_id = sqlc.arg(org_id)
), lineage AS (
  SELECT up.id FROM up
  UNION
  SELECT c.id FROM runs c JOIN lineage l ON c.parent_run_id = l.id
  WHERE c.parent_link_kind = 'rerun' AND c.org_id = sqlc.arg(org_id)
)
SELECT EXISTS (
  SELECT 1 FROM lineage l JOIN runs c ON c.id = l.id JOIN run_nodes n ON n.run_id = c.id
  WHERE c.id <> sqlc.arg(run_id) AND n.node_id = sqlc.arg(node_id)
    AND (n.status = 'succeeded'
      OR (c.created_at >= (SELECT s.created_at FROM runs s WHERE s.id = sqlc.arg(run_id))
          AND (n.attempts > 0 OR n.status IN ('pending', 'queued', 'running', 'waiting'))))
);

-- name: RunHasLiveSubworkflowChild :one
SELECT EXISTS (
  SELECT 1 FROM runs
  WHERE org_id = $1 AND parent_run_id = sqlc.arg(run_id)::text
    AND (parent_link_kind = 'subworkflow' OR (parent_link_kind IS NULL AND replay_mode IS NULL))
    AND status NOT IN ('succeeded', 'failed', 'cancelled', 'timed_out')
);

-- Recovery drills reproduce a server-authored historical claim and therefore
-- need an explicit creation clock. Ordinary run starts must keep using
-- InsertRun so callers cannot backdate production traffic.
-- name: InsertRecoveryDrillRun :exec
INSERT INTO runs (
  id, org_id, workflow_version_id, status, input_json, created_by,
  replay_mode, validation_evidence_level, created_at, workflow_id
)
VALUES ($1, $2, $3, $4, $5, $6, 'validation', 'static', $7, $8);

-- name: GetRun :one
SELECT id, org_id, workflow_version_id, status, input_json, output_json,
       parent_run_id, parent_node_id, replay_mode, created_by, created_at,
       outcome_status, semantic_violation_count, validation_evidence_level, trace_id
FROM runs
WHERE id = $1 AND org_id = $2;

-- The child of a subworkflow inherits the parent's correlation id so the
-- whole chain stays copyable as one trace (reference start-run posture).
-- name: GetRunTraceID :one
SELECT trace_id FROM runs WHERE id = $1;

-- name: ListRuns :many
SELECT id, org_id, workflow_version_id, status, created_by, created_at
FROM runs
WHERE org_id = $1
  AND (created_at, id) < (sqlc.arg(before_created_at)::timestamptz, sqlc.arg(before_id)::text)
ORDER BY created_at DESC, id DESC
LIMIT sqlc.arg(page_limit);

-- name: UpdateRunStatusCAS :execrows
UPDATE runs SET status = $4, output_json = COALESCE($5, output_json)
WHERE id = $1 AND org_id = $2 AND status = $3;

-- Initial executable roots expose one Node-compatible rollback generation;
-- pending descendants do not become publishable until readiness queues them.
-- Run start writes every node row in one COPY; the queued roots carry the
-- publication stamp InsertRunNode computes in SQL.
-- name: InsertRunNodes :copyfrom
INSERT INTO run_nodes (
  id, run_id, org_id, node_id, status, attempts, state_json,
  queue_publication_repair_after, queue_publication_generation
)
VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9);

-- Server-owned sandbox adapters seed only the checkpoints required to enter
-- one exact runtime boundary. This is deliberately not a general mutation API.
-- name: InsertSeededRunNode :exec
INSERT INTO run_nodes (
  id, run_id, org_id, node_id, status, attempts, state_json,
  started_at, finished_at,
  queue_publication_repair_after, queue_publication_generation
)
VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11);

-- name: GetRunNode :one
SELECT id, run_id, node_id, status, state_json, attempts, started_at,
       finished_at, error_json
FROM run_nodes
WHERE run_id = $1 AND node_id = $2;

-- name: ListRunNodesByRun :many
SELECT id, run_id, node_id, status, state_json, attempts, started_at,
       finished_at, error_json
FROM run_nodes
WHERE run_id = $1
ORDER BY id;

-- Tenant-facing reads scope by the row's own org_id: a run id alone, however
-- it was obtained, never returns another organization's rows.
-- name: ListRunNodesByRunForOrg :many
SELECT id, run_id, node_id, status, state_json, attempts, started_at,
       finished_at, error_json
FROM run_nodes
WHERE run_id = $1 AND org_id = $2
ORDER BY id;

-- Aggregate comparison telemetry in Postgres so the read stays exact without
-- materializing an unbounded usage-event slice in the API process. Malformed
-- or unknown costs remain null; token quantities still aggregate independently.
-- Only model calls count: tool and auth events carry a nodeId but no tokens.
-- name: ListRunComparisonUsage :many
SELECT coalesce(run_id, '')::text AS run_id,
       coalesce(metadata->>'nodeId', '')::text AS node_id,
       coalesce(sum(quantity), 0)::bigint AS tokens,
       count(*) FILTER (WHERE jsonb_typeof(metadata->'costUsd') = 'number') > 0 AS has_cost,
       coalesce(sum((metadata->>'costUsd')::double precision)
         FILTER (WHERE jsonb_typeof(metadata->'costUsd') = 'number'), 0)::double precision AS cost_usd
FROM usage_events
WHERE org_id = sqlc.arg(org_id)
  AND metric = 'llm.completion'
  AND run_id = ANY(sqlc.arg(run_ids)::text[])
  AND metadata->>'nodeId' IS NOT NULL
GROUP BY run_id, metadata->>'nodeId'
ORDER BY run_id, metadata->>'nodeId';

-- The claim is the queue's consume operation, split in TWO statements

-- inside one transaction on purpose. A single UPDATE-with-subquery is

-- vulnerable to an EvalPlanQual race under READ COMMITTED: when the locked

-- row changed since the statement snapshot, the NOT EXISTS wake-up guard

-- re-evaluates against the OLD snapshot — which predates a retry's

-- freshly-committed future wake-up — and a delayed retry gets claimed

-- instantly. Statement one locks candidates (SKIP LOCKED keeps workers

-- disjoint); statement two re-checks every guard under a FRESH snapshot on

-- rows we already hold, where no EPQ re-evaluation can occur.

-- Serializes node-completion transactions per run: the xact lock releases

-- on commit, so a concurrent sibling's readiness scan always observes this

-- completion — the fan-in gate for joins.

-- Every outcome of a claim compares the generation it consumed: a redrive
-- resets attempts, so a stalled worker's claim would match the newer one.
-- name: CompleteRunNode :execrows
UPDATE run_nodes
SET status = 'succeeded', state_json = sqlc.arg(state_json),
    finished_at = sqlc.arg(finished_at), heartbeat_at = NULL
WHERE run_id = sqlc.arg(run_id) AND node_id = sqlc.arg(node_id)
  AND status = 'running'
  AND queue_publication_generation = sqlc.arg(claim_generation);

-- name: FailRunNode :execrows
UPDATE run_nodes
SET status = 'failed', error_json = sqlc.arg(error_json),
    finished_at = sqlc.arg(finished_at), heartbeat_at = NULL
WHERE run_id = sqlc.arg(run_id) AND node_id = sqlc.arg(node_id)
  AND status = 'running'
  AND queue_publication_generation = sqlc.arg(claim_generation);

-- name: GetRunExecution :one
SELECT status, org_id, workflow_version_id, input_json, replay_mode, parent_link_kind FROM runs WHERE id = $1;

-- input_json carries the whole workflow snapshot, so the callers that only
-- need to know whether this is a sandbox replay must not pay to transfer
-- it: one node cycle asks that question up to four times.
-- name: GetRunReplayMode :one
SELECT status, org_id, replay_mode FROM runs WHERE id = $1;

-- Completion paths re-check the run's status and identity inside their own
-- transaction; the workflow snapshot itself rides the claim, so this read
-- must not transfer input_json.
-- name: GetRunHeader :one
SELECT status, org_id, workflow_version_id, replay_mode FROM runs WHERE id = $1;

-- Keeps the run that a new run starts from until that start commits. The lock
-- only conflicts with the retention purge, never with another start.
-- name: LockSourceRun :one
SELECT status FROM runs WHERE id = $1 AND org_id = $2 FOR KEY SHARE;

-- name: LockSourceTriggerEvent :one
SELECT id FROM trigger_events WHERE id = $1 AND org_id = $2 FOR KEY SHARE;

-- The Node outbox deadline is the same instant as Go's retry wakeup. Node's
-- reconciler therefore cannot publish the rollback delivery before backoff.
-- name: RequeueRunNodeForRetry :execrows
UPDATE run_nodes
SET status = 'queued', attempts = sqlc.arg(attempt),
    -- A retry is present in the durable queue during backoff, but it is not
    -- eligible work yet. Persist the due clock as the queue clock so wait
    -- latency remains correct even after the wake-up sweeper removes its row.
    enqueued_at = COALESCE(sqlc.arg(wake_at), clock_timestamp()),
    heartbeat_at = NULL,
    queue_publication_repair_after = sqlc.arg(wake_at),
    queue_publication_generation = queue_publication_generation + 1
WHERE run_id = sqlc.arg(run_id) AND node_id = sqlc.arg(node_id)
  AND status = 'running'
  AND queue_publication_generation = sqlc.arg(claim_generation);

-- name: GetRunNodeClaim :one
SELECT status, queue_publication_generation FROM run_nodes
WHERE run_id = sqlc.arg(run_id) AND node_id = sqlc.arg(node_id);

-- name: ListRunNodeStatuses :many
SELECT node_id, status FROM run_nodes WHERE run_id = $1;

-- name: GetRunOwner :one
SELECT org_id, status FROM runs WHERE id = $1;

-- Cancellation is a terminal transition: the CAS keeps it from
-- overwriting a run that reached succeeded/failed/timed_out between the
-- API's status read and this write (the only regression-capable window).
-- Arming parent_notification_after mirrors MarkRunTerminalFromRunning so
-- a cancelled subworkflow child still settles its waiting parent.
-- name: CancelRun :execrows
UPDATE runs SET status = 'cancelled',
    parent_notification_after = CASE
      WHEN parent_run_id IS NOT NULL AND parent_node_id IS NOT NULL
           AND (parent_link_kind = 'subworkflow'
                OR (parent_link_kind IS NULL AND replay_mode IS NULL))
      THEN now() ELSE parent_notification_after END
WHERE id = $1
  AND status NOT IN ('succeeded', 'failed', 'cancelled', 'timed_out');

-- Running nodes are signalled cooperatively via janusly_run_cancel and
-- heartbeat polling so an in-flight executor settles through CancelRunningRunNode
-- (or finishes naturally if it already returned before seeing cancellation).
-- Waiting subworkflow nodes preserve childRunId under subworkflow.childRunId so
-- run maps keep linking to the cancelled child run.
-- name: CancelRunNodes :execrows
UPDATE run_nodes
SET status = 'cancelled',
    state_json = CASE
      WHEN COALESCE(state_json #>> '{waiting,childRunId}', state_json #>> '{subworkflow,childRunId}') IS NOT NULL
        THEN jsonb_build_object(
          'subworkflow',
          jsonb_build_object('childRunId', COALESCE(state_json #>> '{waiting,childRunId}', state_json #>> '{subworkflow,childRunId}'))
        ) || sqlc.arg(state_json)::jsonb
      ELSE sqlc.arg(state_json)::jsonb
    END,
    finished_at = sqlc.arg(finished_at), heartbeat_at = NULL
WHERE run_id = sqlc.arg(run_id)
  AND status IN ('pending', 'queued', 'waiting');

-- name: ListSubworkflowChildren :many
SELECT id, status FROM runs
WHERE org_id = sqlc.arg(org_id)
  AND parent_run_id = sqlc.arg(parent_run_id)::text
  AND parent_node_id IS NOT NULL
  AND (parent_link_kind = 'subworkflow' OR (parent_link_kind IS NULL AND replay_mode IS NULL))
ORDER BY status IN ('succeeded', 'failed', 'cancelled', 'timed_out'), created_at ASC, id ASC;

-- Driven from live subworkflow children, nearest the cancelled ancestor first so
-- an orphan's cascade, not its child's failure, settles it. Crosses terminal
-- intermediates (e.g. cancelled -> failed -> running) but never rerun/replay.
-- name: ListOrphanedSubworkflowChildrenOfCancelledAncestors :many
WITH RECURSIVE active_children AS (
  SELECT id, org_id, parent_run_id
  FROM runs
  WHERE parent_run_id IS NOT NULL
    AND parent_node_id IS NOT NULL
    AND (parent_link_kind = 'subworkflow' OR (parent_link_kind IS NULL AND replay_mode IS NULL))
    AND status NOT IN ('succeeded', 'failed', 'cancelled', 'timed_out')
),
ancestors AS (
  SELECT c.id AS child_id, p.id AS ancestor_id, p.org_id, p.parent_run_id, p.parent_node_id,
         p.parent_link_kind, p.replay_mode, p.status AS ancestor_status,
         1 AS depth, ARRAY[c.id, p.id] AS path
  FROM active_children c
  JOIN runs p ON p.id = c.parent_run_id AND p.org_id = c.org_id
  UNION ALL
  SELECT a.child_id, p.id, p.org_id, p.parent_run_id, p.parent_node_id,
         p.parent_link_kind, p.replay_mode, p.status,
         a.depth + 1, a.path || p.id
  FROM ancestors a
  JOIN runs p ON p.id = a.parent_run_id AND p.org_id = a.org_id
  WHERE a.ancestor_status <> 'cancelled'
    AND a.parent_run_id IS NOT NULL
    AND a.parent_node_id IS NOT NULL
    AND (a.parent_link_kind = 'subworkflow' OR (a.parent_link_kind IS NULL AND a.replay_mode IS NULL))
    AND NOT (p.id = ANY(a.path))
)
SELECT id, cancelled_ancestor_id FROM (
  SELECT DISTINCT ON (child_id) child_id AS id, ancestor_id AS cancelled_ancestor_id, depth
  FROM ancestors
  WHERE ancestor_status = 'cancelled'
  ORDER BY child_id, depth ASC
) orphans
ORDER BY depth ASC, id ASC
LIMIT sqlc.arg(row_limit);

-- name: HasCancelledSubworkflowAncestor :one
WITH RECURSIVE ancestors AS (
  SELECT r.id, r.org_id, r.parent_run_id, r.parent_node_id,
         r.parent_link_kind, r.replay_mode, r.status,
         ARRAY[r.id] AS path
  FROM runs r
  WHERE r.id = sqlc.arg(run_id) AND r.org_id = sqlc.arg(org_id)
  UNION ALL
  SELECT p.id, p.org_id, p.parent_run_id, p.parent_node_id,
         p.parent_link_kind, p.replay_mode, p.status,
         a.path || p.id
  FROM ancestors a
  JOIN runs p ON p.id = a.parent_run_id AND p.org_id = a.org_id
  WHERE a.parent_run_id IS NOT NULL
    AND a.parent_node_id IS NOT NULL
    AND (a.parent_link_kind = 'subworkflow' OR (a.parent_link_kind IS NULL AND a.replay_mode IS NULL))
    AND NOT (p.id = ANY(a.path))
)
SELECT EXISTS (
  SELECT 1 FROM ancestors WHERE cardinality(path) > 1 AND status = 'cancelled'
);

-- name: CancelRunningRunNode :execrows
UPDATE run_nodes
SET status = 'cancelled', state_json = sqlc.arg(state_json),
    finished_at = sqlc.arg(finished_at), heartbeat_at = NULL
WHERE run_id = sqlc.arg(run_id) AND node_id = sqlc.arg(node_id)
  AND status = 'running'
  AND queue_publication_generation = sqlc.arg(claim_generation);

-- name: MarkRunTerminalFromRunning :execrows
UPDATE runs SET status = sqlc.arg(status), output_json = sqlc.arg(output_json),
    parent_notification_after = CASE
      WHEN parent_run_id IS NOT NULL AND parent_node_id IS NOT NULL
           AND (parent_link_kind = 'subworkflow'
                OR (parent_link_kind IS NULL AND replay_mode IS NULL))
      THEN now() ELSE parent_notification_after END
WHERE id = sqlc.arg(id) AND status = 'running';

-- name: MarkRunNodeWaiting :execrows
UPDATE run_nodes SET status = 'waiting', state_json = sqlc.arg(state_json), heartbeat_at = NULL
WHERE run_id = sqlc.arg(run_id) AND node_id = sqlc.arg(node_id)
  AND status = 'running'
  AND queue_publication_generation = sqlc.arg(claim_generation);

-- A tool approval resumes only through its decision, which runs the tool.
-- name: MarkWaitingNodeSucceeded :one
UPDATE run_nodes
SET status = 'succeeded', state_json = sqlc.arg(state_json),
    finished_at = sqlc.arg(finished_at)
WHERE run_id = sqlc.arg(run_id) AND node_id = sqlc.arg(node_id)
  AND status = 'waiting'
  AND state_json #>> '{waiting,kind}' IS DISTINCT FROM 'tool_approval'
RETURNING id;

-- Exact approval-deadline generation CAS. Manual resume, cancellation,
-- escalation, or duplicate sweep delivery makes this a no-op.
-- name: FailWaitingApprovalDeadline :execrows
UPDATE run_nodes
SET status = 'failed', error_json = sqlc.arg(error_json),
    finished_at = sqlc.arg(finished_at), waiting_repair_after = NULL
WHERE run_id = sqlc.arg(run_id) AND node_id = sqlc.arg(node_id)
  AND status = 'waiting'
  AND state_json #>> '{waiting,kind}' = 'approval'
  AND state_json #>> '{waiting,deadlineAt}' = sqlc.arg(expected_deadline_at)::text
  AND state_json #>> '{waiting,timeoutState}' IS NULL;

-- A due timer whose run snapshot this executable cannot interpret fails
-- instead of retrying. Manual resume or cancellation makes this a no-op.
-- name: FailWaitingTimerNode :execrows
UPDATE run_nodes
SET status = 'failed', error_json = sqlc.arg(error_json),
    finished_at = sqlc.arg(finished_at), waiting_repair_after = NULL
WHERE run_id = sqlc.arg(run_id) AND node_id = sqlc.arg(node_id)
  AND status = 'waiting'
  AND state_json #>> '{waiting,kind}' = 'timer';

-- name: EscalateWaitingApprovalDeadline :execrows
UPDATE run_nodes
SET state_json = sqlc.arg(state_json), waiting_repair_after = NULL
WHERE run_id = sqlc.arg(run_id) AND node_id = sqlc.arg(node_id)
  AND status = 'waiting'
  AND state_json #>> '{waiting,kind}' = 'approval'
  AND state_json #>> '{waiting,deadlineAt}' = sqlc.arg(expected_deadline_at)::text
  AND state_json #>> '{waiting,timeoutState}' IS NULL;

-- name: UpdateWaitingApprovalNudge :execrows
UPDATE run_nodes
SET state_json = sqlc.arg(state_json), waiting_repair_after = NULL
WHERE run_id = sqlc.arg(run_id) AND node_id = sqlc.arg(node_id)
  AND status = 'waiting'
  AND state_json #>> '{waiting,kind}' = 'approval'
  AND state_json #>> '{waiting,nextNudgeAt}' = sqlc.arg(expected_nudge_at)::text;

-- name: SkipRunNode :execrows
UPDATE run_nodes
SET status = 'skipped', state_json = sqlc.arg(state_json),
    finished_at = sqlc.arg(finished_at)
WHERE run_id = sqlc.arg(run_id) AND node_id = sqlc.arg(node_id)
  AND status = 'pending';

-- name: InsertRunEvent :exec
INSERT INTO run_events (id, run_id, org_id, node_id, type, payload, actor)
VALUES ($1, $2, $3, $4, $5, $6, $7);

-- name: InsertRunEventAt :exec
INSERT INTO run_events (id, run_id, org_id, node_id, type, payload, created_at, actor)
VALUES ($1, $2, $3, $4, $5, $6, $7, $8);

-- One COPY for every event a completion-family transaction appends:
-- same columns and payload bytes as InsertRunEventAt, one
-- round trip instead of one per event.
-- name: InsertRunEvents :copyfrom
INSERT INTO run_events (id, run_id, org_id, node_id, type, payload, created_at, actor)
VALUES ($1, $2, $3, $4, $5, $6, $7, $8);

-- The /causal decision explorer: one exact decision.made event,
-- pinned to run + node so a foreign event id cannot leak.
-- name: GetDecisionEvent :one
SELECT id, run_id, node_id, type, payload, created_at
FROM run_events
WHERE id = $1 AND run_id = $2 AND node_id = $3 AND type = 'decision.made';

-- Ascending page for the SSE catch-up in commit order: everything strictly
-- after the sequence cursor.
-- name: ListRunEventsAfterSeqForOrg :many
SELECT id, run_id, node_id, type, payload, created_at, seq, actor
FROM run_events
WHERE run_id = $1 AND org_id = sqlc.arg(org_id) AND seq > sqlc.arg(after_seq)::bigint
ORDER BY seq
LIMIT sqlc.arg(page_limit);

-- name: GetRunEventSeqForOrg :one
SELECT seq FROM run_events
WHERE id = $1 AND run_id = $2 AND org_id = sqlc.arg(org_id);

-- name: ListRunEvents :many
SELECT id, run_id, node_id, type, payload, created_at
FROM run_events
WHERE run_id = $1
  AND (created_at, id) < (sqlc.arg(before_created_at)::timestamptz, sqlc.arg(before_id)::text)
ORDER BY created_at DESC, id DESC
LIMIT sqlc.arg(page_limit);

-- name: ListRunEventsForOrg :many
SELECT id, run_id, node_id, type, payload, created_at, actor
FROM run_events
WHERE run_id = $1 AND org_id = sqlc.arg(org_id)
  AND (created_at, id) < (sqlc.arg(before_created_at)::timestamptz, sqlc.arg(before_id)::text)
ORDER BY created_at DESC, id DESC
LIMIT sqlc.arg(page_limit);

-- Run summaries for the list surface: saved identity joins through the exact

-- version snapshot; honest ad-hoc runs retain only their submitted display id
-- from the frozen input snapshot (or their run-scoped identity when unnamed).
-- This grouping identity never makes an ad-hoc run count as a saved version.
-- The waiting-node flag is what the Activity UI reads, with the

-- (created_at, id) keyset the web walks via `before=<iso>|<id>` cursors, and

-- the contract's optional filters.

-- name: ListRunSummaries :many
SELECT r.id, r.org_id, r.workflow_version_id, r.status,
       r.outcome_status, r.semantic_violation_count,
       r.validation_evidence_level, r.output_json,
       r.parent_run_id, r.parent_node_id, r.replay_mode, r.created_by,
       r.created_at, r.trace_id,
       coalesce(r.workflow_id, r.workflow_version_id) AS workflow_id,
       coalesce(w.name, r.input_json->'workflow'->>'name', '') AS workflow_name,
       EXISTS (
         SELECT 1 FROM run_nodes rn
         WHERE rn.run_id = r.id AND rn.status = 'waiting'
       ) AS has_waiting_nodes
FROM runs r
LEFT JOIN workflows w ON w.id = r.workflow_id AND w.org_id = r.org_id
WHERE r.org_id = $1
  AND (r.created_at, r.id) < (sqlc.arg(before_created_at)::timestamptz, sqlc.arg(before_id)::text)
  AND (sqlc.narg(filter_workflow_id)::text IS NULL OR r.workflow_id = sqlc.narg(filter_workflow_id))
  AND (sqlc.narg(filter_status)::text IS NULL OR r.status = sqlc.narg(filter_status))
ORDER BY r.created_at DESC, r.id DESC
LIMIT sqlc.arg(page_limit);

-- Stalled running nodes: the one failure mode the atomic claim cannot

-- self-heal (a worker killed mid-execution). Joined to open runs only.

-- The claim is also the lifecycle flip: one statement takes the causal

-- replay claim AND moves the row open → replayed, so a claimed dead letter

-- can never linger as an eligible "open" member of a second cohort.

-- A Go-created redrive remains recoverable by Node before its Go claim.
-- name: RedriveFailedRunNode :one
UPDATE run_nodes
SET status = 'queued', attempts = 1, enqueued_at = clock_timestamp(),
    heartbeat_at = NULL,
    queue_publication_repair_after = clock_timestamp(),
    queue_publication_generation = queue_publication_generation + 1,
    loop_replay_confirm_inputs = sqlc.arg(confirm_changed_inputs)::boolean,
    loop_replay_confirm_unknown = sqlc.arg(confirm_unknown_items)::boolean
WHERE run_id = sqlc.arg(run_id) AND node_id = sqlc.arg(node_id)
  AND status = 'failed'
RETURNING COALESCE(attempts, 1)::int AS attempt;

-- Atomically installs a new fencing token for a for_each execution and
-- consumes any one-shot replay confirmations stored on the node. The recorded
-- digest only changes here while no item has succeeded under it. Every queueing
-- bumps the generation, so a claim that is no longer current matches no row.
-- name: ClaimRunLoopExecution :one
WITH prev AS (
  SELECT p.id AS prev_id,
         p.loop_replay_confirm_inputs AS prev_confirm_inputs,
         p.loop_replay_confirm_unknown AS prev_confirm_unknown
  FROM run_nodes p
  WHERE p.org_id = sqlc.arg(org_id)
    AND p.run_id = sqlc.arg(run_id)
    AND p.node_id = sqlc.arg(node_id)
    AND p.status = 'running'
    AND p.queue_publication_generation = sqlc.arg(claim_generation)
  FOR UPDATE
)
UPDATE run_nodes rn
SET loop_execution_id = sqlc.arg(execution_id),
    loop_item_count = sqlc.arg(item_count),
    loop_config_digest = CASE WHEN EXISTS (
      SELECT 1 FROM run_loop_items rli
      WHERE rli.org_id = rn.org_id AND rli.run_id = rn.run_id AND rli.node_id = rn.node_id
        AND rli.status = 'succeeded'
    ) THEN rn.loop_config_digest ELSE sqlc.arg(config_digest) END,
    loop_replay_confirm_inputs = false,
    loop_replay_confirm_unknown = false
FROM prev
WHERE rn.id = prev.prev_id
RETURNING prev.prev_confirm_inputs AS confirm_changed_inputs,
          prev.prev_confirm_unknown AS confirm_unknown_items;

-- After a confirmed pass covered every item: records its config and drops the
-- checkpoints of items the loop no longer has, which would ask again forever.
-- name: SettleRunLoopReplay :exec
WITH settled AS (
  UPDATE run_nodes rn
  SET loop_config_digest = sqlc.arg(config_digest)
  WHERE rn.org_id = sqlc.arg(org_id)
    AND rn.run_id = sqlc.arg(run_id)
    AND rn.node_id = sqlc.arg(node_id)
    AND rn.loop_execution_id = sqlc.arg(execution_id)
  RETURNING rn.org_id, rn.run_id, rn.node_id, rn.loop_item_count
)
DELETE FROM run_loop_items rli
USING settled s
WHERE rli.org_id = s.org_id AND rli.run_id = s.run_id AND rli.node_id = s.node_id
  AND rli.item_index >= s.loop_item_count;

-- Promotes crashed in-flight writes to unknown and stamps the active fencing
-- token so a stale worker can never overwrite them later.
-- name: PromoteInFlightLoopItemsToUnknown :execrows
UPDATE run_loop_items
SET status = 'unknown',
    execution_id = sqlc.arg(execution_id),
    updated_at = now()
WHERE org_id = sqlc.arg(org_id)
  AND run_id = sqlc.arg(run_id)
  AND node_id = sqlc.arg(node_id)
  AND status = 'in_flight';

-- name: ListRunLoopItems :many
SELECT item_index, tool, input_hash, status, result_json, result_truncated
FROM run_loop_items
WHERE org_id = sqlc.arg(org_id)
  AND run_id = sqlc.arg(run_id)
  AND node_id = sqlc.arg(node_id)
ORDER BY item_index ASC;

-- Fenced pre-dispatch checkpoint: affects 0 rows if a newer
-- execution took over the node, stopping a stale worker before dispatch.
-- name: MarkRunLoopItemInFlight :execrows
WITH guard AS (
  SELECT 1 FROM run_nodes rn
  WHERE rn.org_id = sqlc.arg(org_id)::text
    AND rn.run_id = sqlc.arg(run_id)::text
    AND rn.node_id = sqlc.arg(node_id)::text
    AND rn.loop_execution_id = sqlc.arg(execution_id)::text
  FOR SHARE
)
INSERT INTO run_loop_items (
  run_id, node_id, item_index, org_id, tool, input_hash, status, execution_id
)
SELECT
  sqlc.arg(run_id)::text,
  sqlc.arg(node_id)::text,
  sqlc.arg(item_index)::integer,
  sqlc.arg(org_id)::text,
  sqlc.arg(tool)::text,
  sqlc.arg(input_hash)::text,
  'in_flight',
  sqlc.arg(execution_id)::text
FROM guard
ON CONFLICT (run_id, node_id, item_index) DO UPDATE
SET tool = EXCLUDED.tool,
    input_hash = EXCLUDED.input_hash,
    status = 'in_flight',
    execution_id = EXCLUDED.execution_id,
    result_json = NULL,
    result_truncated = false,
    updated_at = now();

-- Fenced outcome persistence: requires matching execution_id and
-- status = 'in_flight' so promoted unknown rows cannot be clobbered.
-- name: SaveRunLoopItemOutcome :execrows
UPDATE run_loop_items
SET status = sqlc.arg(status),
    result_json = sqlc.narg(result_json),
    result_truncated = sqlc.arg(result_truncated),
    updated_at = now()
WHERE org_id = sqlc.arg(org_id)
  AND run_id = sqlc.arg(run_id)
  AND node_id = sqlc.arg(node_id)
  AND item_index = sqlc.arg(item_index)
  AND execution_id = sqlc.arg(execution_id)
  AND status = 'in_flight';

-- name: GetRunLoopItemSummary :one
SELECT
  rn.status AS node_status,
  COALESCE(rn.error_json->>'code', '')::text AS node_error_code,
  COALESCE(rn.loop_item_count, 0)::int AS total_count,
  COUNT(*) FILTER (WHERE rli.status = 'succeeded')::int AS succeeded_count,
  COUNT(*) FILTER (WHERE rli.status = 'failed')::int AS failed_count,
  COUNT(*) FILTER (
    WHERE rli.status = 'unknown'
       OR (rli.status = 'in_flight' AND rn.status = 'failed')
  )::int AS unknown_count,
  COUNT(*) FILTER (WHERE rli.status = 'in_flight' AND rn.status <> 'failed')::int AS in_flight_count,
  COALESCE(MAX(rli.tool), '')::text AS tool,
  COALESCE(rn.loop_config_digest, '')::text AS loop_config_digest,
  (rn.loop_item_count IS NOT NULL)::boolean AS has_loop_state
FROM run_nodes rn
LEFT JOIN run_loop_items rli
  ON rli.org_id = rn.org_id
 AND rli.run_id = rn.run_id
 AND rli.node_id = rn.node_id
WHERE rn.org_id = sqlc.arg(org_id)
  AND rn.run_id = sqlc.arg(run_id)
  AND rn.node_id = sqlc.arg(node_id)
GROUP BY rn.id;

-- name: ReviveFailedRun :execrows
UPDATE runs SET status = 'running'
WHERE id = sqlc.arg(id) AND status = 'failed';

-- Garbage-collects consumed wake-ups. Correctness never depends on this:

-- the claim's anti-join reads wake_at against now(), so a due retry is

-- claimable the moment its clock passes — this just trims rows and nudges

-- idle workers awake.

-- Due timers attached to still-waiting nodes: the sweeper resumes these —

-- the auto-completion path for wait_until. Fairness under a mass-expiry

-- backlog (a downtime window leaving thousands due): round-robin by run —

-- every run's FIRST due timer sorts before any run's second — so one run

-- with a huge pile cannot starve the rest of the fleet out of a batch.

-- Event-stream signal: fired inside every transaction that appends run

-- events, so SSE subscribers re-query exactly when something committed.

-- The start-claim CAS: runs inside the run-start transaction so "event

-- claimed" and "run exists" commit or roll back together (the contract

-- claims inside startRun's transaction the same way).

-- name: ListFailedRunNodeSamples :many
SELECT rn.run_id, rn.node_id, rn.error_json, rn.finished_at,
       r.input_json
FROM run_nodes rn
JOIN runs r ON r.id = rn.run_id
WHERE r.org_id = $1
  AND rn.status = 'failed'
  AND r.replay_mode IS NULL
  -- Keep both branches sargable. COALESCE over finished_at hid the partial
  -- failed-row index and made this bounded sample walk accumulated history.
  AND (rn.finished_at >= $2 OR (rn.finished_at IS NULL AND r.created_at >= $2))
ORDER BY COALESCE(rn.finished_at, r.created_at) DESC
LIMIT 500;

-- Cancellation counts the items it actually cancelled: an item a pump claims
-- mid-cancel is skipped here and counted when it settles.
-- name: CancelRunningReplayCampaign :one
WITH cancelled AS (
  UPDATE replay_campaign_items i
  SET status = 'cancelled', completed_at = now()
  WHERE i.org_id = sqlc.arg(org_id) AND i.campaign_id = sqlc.arg(id) AND i.status = 'pending'
    AND EXISTS (
      SELECT 1 FROM replay_campaigns c
      WHERE c.org_id = sqlc.arg(org_id) AND c.id = sqlc.arg(id) AND c.status = 'running')
  RETURNING i.id)
UPDATE replay_campaigns
SET status = 'cancelled', cancelled_by = sqlc.arg(cancelled_by), cancelled_at = now(), updated_at = now(),
    cancelled_count = replay_campaigns.cancelled_count + (SELECT count(*) FROM cancelled)
WHERE replay_campaigns.org_id = sqlc.arg(org_id) AND replay_campaigns.id = sqlc.arg(id)
  AND replay_campaigns.status = 'running'
RETURNING *;

-- The pump's dispatch claim: lease one due running campaign and push its

-- clock forward by its own pacing in the same statement, so concurrent

-- pumps can't double-dispatch a step.

-- name: GetStartIdempotencyRun :one
SELECT run_id, request_hash, actor FROM run_start_idempotency
WHERE org_id = $1 AND idempotency_key = $2;

-- name: FindOpenDeadLetterForNode :one
SELECT id FROM dead_letters
WHERE org_id = $1 AND run_id = $2 AND node_id = $3 AND status = 'open'
ORDER BY created_at DESC
LIMIT 1;

-- Batched per-org data retention (the contract's subquery+LIMIT shape):

-- each round-trip removes at most one batch, honoring per-row legal holds.

-- run_events scopes through the parent run (it has no org column).

-- name: DeleteExpiredRunEventsBatch :execrows
DELETE FROM run_events WHERE id IN (
  SELECT re.id FROM run_events re
  JOIN runs r ON r.id = re.run_id
  WHERE r.org_id = sqlc.arg(target_org)::text
    AND re.created_at < sqlc.arg(cutoff)::timestamptz
    AND (re.hold_until IS NULL OR re.hold_until <= now())
  LIMIT sqlc.arg(batch_size));

-- Archival reads the EXACT batch it will hand to the object store, and the
-- delete below takes those ids back — never a second cutoff scan, so a row
-- can never be deleted without having been exported first.
-- name: SelectExpiredRunEventsBatch :many
SELECT re.id, re.run_id, re.node_id, re.type, re.payload, re.created_at, re.seq, re.actor
FROM run_events re
JOIN runs r ON r.id = re.run_id
WHERE r.org_id = sqlc.arg(target_org)::text
  AND re.created_at < sqlc.arg(cutoff)::timestamptz
  AND (re.hold_until IS NULL OR re.hold_until <= now())
ORDER BY re.created_at, re.id
LIMIT sqlc.arg(batch_size);

-- name: DeleteRunEventsByID :execrows
DELETE FROM run_events WHERE id = ANY(sqlc.arg(ids)::text[]);

-- Batched per-org retention for terminal runs and their child history tables.
-- Active/paused runs, runs with open dead letters or open recovery cases, and
-- runs carrying an active legal hold on run_events never age out. Locks only: a
-- start from one of these runs holds a key-share lock, so its run is skipped.
-- name: LockExpiredRunsBatch :many
SELECT r.id
FROM runs r
WHERE r.org_id = sqlc.arg(target_org)::text
  AND r.status IN ('succeeded', 'failed', 'cancelled', 'timed_out')
  AND r.created_at < sqlc.arg(cutoff)::timestamptz
  AND NOT EXISTS (
    SELECT 1 FROM run_events re
    WHERE re.run_id = r.id
      AND (
        sqlc.arg(protect_unarchived_events)::boolean
        OR re.created_at >= sqlc.arg(events_cutoff)::timestamptz
        OR (re.hold_until IS NOT NULL AND re.hold_until > now())
      )
  )
  AND NOT EXISTS (
    SELECT 1 FROM dead_letters dl
    WHERE dl.org_id = r.org_id AND dl.run_id = r.id
  )
  AND NOT EXISTS (
    SELECT 1 FROM recovery_cases rc
    WHERE rc.org_id = r.org_id AND rc.run_id = r.id
      AND rc.state NOT IN ('verified_recovered', 'recurred', 'accepted_loss', 'abandoned')
  )
  AND NOT EXISTS (
    SELECT 1 FROM auto_healing_runs ahr
    WHERE ahr.validation_run_id = r.id AND ahr.status = 'validating'
  )
  AND NOT EXISTS (
    SELECT 1 FROM runs child
    WHERE child.parent_run_id = r.id
  )
ORDER BY r.created_at, r.id
LIMIT sqlc.arg(batch_size)
FOR UPDATE OF r SKIP LOCKED;

-- Needs the locks above. The new snapshot shows a child that committed just
-- before them. The files of the purged rows become due here, but never within a
-- day of the upload: a redelivery stores its file before it inserts the event.
-- name: DeleteLockedRuns :execrows
WITH expired AS (
  SELECT r.id FROM runs r
  WHERE r.org_id = sqlc.arg(target_org)::text AND r.id = ANY(sqlc.arg(ids)::text[])
    AND NOT EXISTS (SELECT 1 FROM runs child WHERE child.parent_run_id = r.id)
),
del_nodes AS (DELETE FROM run_nodes WHERE run_id IN (SELECT id FROM expired) RETURNING id),
del_loop_items AS (DELETE FROM run_loop_items WHERE run_id IN (SELECT id FROM expired)),
del_wakeups AS (DELETE FROM run_wakeups WHERE run_node_id IN (SELECT id FROM del_nodes)),
del_seq AS (DELETE FROM run_event_sequences WHERE run_id IN (SELECT id FROM expired)),
del_events AS (DELETE FROM run_events WHERE run_id IN (SELECT id FROM expired)),
del_idem AS (DELETE FROM run_start_idempotency WHERE org_id = sqlc.arg(target_org)::text AND run_id IN (SELECT id FROM expired)),
del_triggers AS (DELETE FROM trigger_events WHERE org_id = sqlc.arg(target_org)::text AND run_id IN (SELECT id FROM expired) RETURNING id),
due_run_objects AS (
  UPDATE stored_objects SET check_after = GREATEST(now(), stored_at + interval '1 day')
  WHERE org_id = sqlc.arg(target_org)::text AND root_run_id IS NOT NULL AND root_run_id IN (SELECT id FROM expired)
),
due_event_objects AS (
  UPDATE stored_objects SET check_after = GREATEST(now(), stored_at + interval '1 day')
  WHERE org_id = sqlc.arg(target_org)::text AND trigger_event_id IS NOT NULL AND trigger_event_id IN (SELECT id FROM del_triggers)
),
del_actors AS (DELETE FROM run_actors WHERE run_id IN (SELECT id FROM expired)),
del_memory_jobs AS (DELETE FROM run_summary_memory_jobs WHERE org_id = sqlc.arg(target_org)::text AND run_id IN (SELECT id FROM expired)),
del_approvals AS (DELETE FROM tool_approval_requests WHERE org_id = sqlc.arg(target_org)::text AND run_id IN (SELECT id FROM expired)),
del_rollout_outcomes AS (DELETE FROM workflow_rollout_outcomes WHERE org_id = sqlc.arg(target_org)::text AND run_id IN (SELECT id FROM expired))
DELETE FROM runs WHERE id IN (SELECT id FROM expired);

-- Terminal orphan/skipped trigger events not attached to any run and not parked for backfill.
-- The row lock rechecks both conditions, so an event that a redelivery is
-- starting keeps its row and its files.
-- name: DeleteExpiredOrphanTriggerEventsBatch :one
WITH expired AS (
  SELECT te.id FROM trigger_events te
  WHERE te.org_id = sqlc.arg(target_org)::text
    AND te.run_id IS NULL
    AND te.status NOT IN ('buffered', 'backfilling')
    AND te.created_at < sqlc.arg(cutoff)::timestamptz
  ORDER BY te.created_at, te.id
  LIMIT sqlc.arg(batch_size)
  FOR UPDATE SKIP LOCKED
),
deleted AS (DELETE FROM trigger_events WHERE id IN (SELECT id FROM expired) RETURNING id),
due_objects AS (
  UPDATE stored_objects SET check_after = GREATEST(now(), stored_at + interval '1 day')
  WHERE org_id = sqlc.arg(target_org)::text AND trigger_event_id IS NOT NULL AND trigger_event_id IN (SELECT id FROM deleted)
)
SELECT count(*) FROM deleted;

-- Newest bounded usage slice for one run (the /run/usage read). The

-- explicit NULLS LAST matches the index order — created_at is

-- historically nullable even though new writes default it.

-- name: ListRunUsageSlice :many
SELECT metric, quantity, metadata FROM usage_events
WHERE org_id = $1 AND run_id = $2
ORDER BY created_at DESC NULLS LAST, id DESC NULLS LAST
LIMIT $3;

-- Queue health over the Postgres substrate: waiting = queued nodes of

-- running runs whose wake-up (if any) has passed; active = running nodes.

-- The oldest age starts at ELIGIBILITY — the latest node.queued event or

-- the retry wake-at, whichever is later. A node with neither signal has

-- unknown age and is excluded (the queue eligibility

-- retry/stalled-age caveat).

-- name: CountRunSemanticCases :one
SELECT count(*) AS total,
  count(*) FILTER (WHERE action = 'quarantine'
    AND state NOT IN ('verified_recovered','recurred','accepted_loss','abandoned')) AS open_quarantines
FROM recovery_cases WHERE org_id = $1 AND run_id = $2;

-- name: SetRunSemanticOutcome :exec
-- A node that finishes after its run was cancelled must not reopen the run.
UPDATE runs SET
  status = CASE WHEN sqlc.arg(quarantine)::boolean AND status <> 'cancelled' THEN 'waiting' ELSE status END,
  outcome_status = sqlc.arg(outcome_status),
  semantic_violation_count = sqlc.arg(violation_count)
WHERE id = $1;

-- name: ResolveRecoveryItemFromTerminal :execrows
UPDATE recovery_items
SET status = 'resolved', resolution_reason = 'sandbox_replay_succeeded',
    resolved_by = sqlc.arg(actor), resolved_at = sqlc.arg(recovered_at),
    first_action_at = COALESCE(first_action_at, sqlc.arg(first_action_at)),
    updated_at = sqlc.arg(recovered_at)
WHERE org_id = $1 AND id = $2 AND status = sqlc.arg(from_status);

-- name: UpdateRunWorkflowSnapshot :exec
UPDATE runs SET input_json = jsonb_set(input_json, '{workflow}', sqlc.arg(workflow)::jsonb)
WHERE id = $1;

-- name: FindLatestDeadLetterForRun :one
SELECT node_id, node_json, error_json FROM dead_letters
WHERE org_id = $1 AND run_id = $2
ORDER BY created_at DESC, id DESC LIMIT 1;

-- name: FindLatestDeadLetterForNode :one
SELECT id, node_id, attempt, node_json, error_json FROM dead_letters
WHERE org_id = $1 AND run_id = $2 AND node_id = $3
ORDER BY created_at DESC, id DESC LIMIT 1;

-- name: FindLatestPatchAuditForRun :one
SELECT created_at, metadata FROM audit_logs
WHERE org_id = $1 AND action = 'ai.workflow.patch_suggested'
  AND (metadata ->> 'runId' = sqlc.arg(run_id)::text OR target_id = sqlc.arg(run_id)::text)
ORDER BY created_at DESC LIMIT 1;

-- name: InsertExternalRuntimeConnection :one
INSERT INTO external_runtime_connections (id, org_id, name, runtime_key,
                                          signing_credential_name, enabled, created_by)
VALUES ($1, $2, $3, $4, $5, $6, $7)
RETURNING *;

-- name: ListExternalRuntimeConnections :many
SELECT * FROM external_runtime_connections
WHERE org_id = $1
ORDER BY name ASC
LIMIT 100;

-- name: GetExternalRuntimeConnection :one
SELECT * FROM external_runtime_connections
WHERE org_id = $1 AND id = $2;

-- name: GetExternalRuntimeConnectionForCallback :one
SELECT * FROM external_runtime_connections
WHERE id = $1;

-- name: UpdateExternalRuntimeConnection :one
UPDATE external_runtime_connections
SET name = $3, runtime_key = $4, signing_credential_name = $5, enabled = $6,
    updated_at = now()
WHERE org_id = $1 AND id = $2
RETURNING *;

-- name: DeleteExternalRuntimeConnection :one
DELETE FROM external_runtime_connections
WHERE org_id = $1 AND id = $2
RETURNING *;

-- name: GetActiveExternalRuntimeConnection :one
SELECT id FROM external_runtime_connections
WHERE id = $1 AND org_id = $2 AND enabled = true;

-- name: InsertExternalRuntimeEventReceipt :execrows
INSERT INTO external_runtime_events (id, org_id, connection_id, event_id, source,
                                     event_type, subject, event_time, sequence,
                                     payload_json, projection_state, received_at)
VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, 'pending', $11)
ON CONFLICT (connection_id, source, event_id) DO NOTHING;

-- name: GetExternalRuntimeEventReceipt :one
SELECT * FROM external_runtime_events
WHERE connection_id = $1 AND source = $2 AND event_id = $3;

-- name: SetExternalRuntimeEventProjectionState :exec
UPDATE external_runtime_events SET projection_state = $2 WHERE id = $1;

-- name: UpsertExternalRunPlaceholder :exec
INSERT INTO external_runs (id, org_id, connection_id, external_workflow_id,
                           external_run_id, status, evidence_json, last_sequence)
VALUES ($1, $2, $3, $4, $5, 'unknown', '[]'::jsonb, -1)
ON CONFLICT (connection_id, external_run_id) DO NOTHING;

-- name: UpsertExternalRunObservation :execrows
INSERT INTO external_runs (id, org_id, connection_id, external_workflow_id,
                           external_run_id, status, started_at, completed_at,
                           snapshot_json, evidence_json, last_sequence,
                           last_event_id, last_observed_at)
VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
ON CONFLICT (connection_id, external_run_id) DO UPDATE SET
  external_workflow_id = excluded.external_workflow_id, status = excluded.status,
  started_at = excluded.started_at, completed_at = excluded.completed_at,
  snapshot_json = excluded.snapshot_json, evidence_json = excluded.evidence_json,
  last_sequence = excluded.last_sequence, last_event_id = excluded.last_event_id,
  last_observed_at = excluded.last_observed_at, updated_at = now()
WHERE external_runs.last_sequence < excluded.last_sequence;

-- name: ListExternalRuns :many
SELECT * FROM external_runs
WHERE org_id = $1
ORDER BY last_observed_at DESC NULLS LAST, created_at DESC
LIMIT 100;

-- name: ListExternalRunSteps :many
SELECT * FROM external_run_steps
WHERE org_id = $1
ORDER BY last_observed_at DESC NULLS LAST, created_at DESC
LIMIT 200;

-- name: GetRunNodeSnapshot :one
SELECT status, state_json, error_json
FROM run_nodes
WHERE run_id = $1 AND node_id = $2;

-- name: GetFirstFailedRunNode :one
SELECT node_id, error_json
FROM run_nodes
WHERE run_id = $1 AND status = 'failed'
ORDER BY finished_at ASC NULLS LAST, node_id ASC
LIMIT 1;

-- Claim BEFORE diagnosing. The sweep runs on every replica and its
-- loop-breaker was a read-then-write, so overlapping ticks proposed the
-- same repair twice and paid for two LLM diagnoses. The unique
-- dead_letter_id index makes this claim the serialization point; the row
-- is settled with the real proposal, or deleted when no patch is found so
-- the candidate stays eligible.
-- name: ClaimAutoHealingCandidate :execrows
INSERT INTO auto_healing_runs (id, org_id, dead_letter_id, signature, status,
                               loop_attempt_count)
VALUES ($1, $2, $3, $4, 'diagnosing', $5)
ON CONFLICT (dead_letter_id) WHERE status = 'diagnosing' DO NOTHING;

-- name: SettleAutoHealingProposal :execrows
UPDATE auto_healing_runs
SET status = 'proposed', proposed_patch_json = sqlc.arg(proposed_patch_json),
    approach_label = sqlc.arg(approach_label), confidence = sqlc.arg(confidence),
    metadata = sqlc.arg(metadata), updated_at = now()
WHERE id = sqlc.arg(id) AND status = 'diagnosing';

-- name: DeleteAutoHealingClaim :exec
DELETE FROM auto_healing_runs WHERE id = $1 AND status = 'diagnosing';

-- A replica that died mid-diagnosis leaves its claim behind; without this
-- the candidate would never be healable again.
-- name: ExpireStaleAutoHealingClaims :execrows
DELETE FROM auto_healing_runs
WHERE status = 'diagnosing' AND updated_at < now() - interval '15 minutes';

-- name: ListValidatingAutoHealingRuns :many
SELECT ahr.id, ahr.org_id, ahr.validation_run_id, r.status AS run_status,
       r.validation_evidence_level
FROM auto_healing_runs ahr
JOIN runs r ON r.id = ahr.validation_run_id
WHERE ahr.status = 'validating'
  AND r.status IN ('succeeded', 'failed', 'cancelled', 'timed_out')
LIMIT 200;

-- name: ListPendingAutoHealingRuns :many
SELECT * FROM auto_healing_runs
WHERE org_id = $1 AND status = 'validated'
ORDER BY created_at DESC
LIMIT $2;

-- name: GetAutoHealingRun :one
SELECT * FROM auto_healing_runs WHERE org_id = $1 AND id = $2;

-- name: ListAutoHealingAutonomyFacts :many
WITH selected AS (
  SELECT id, dead_letter_id, signature
  FROM auto_healing_runs
  WHERE org_id = sqlc.arg(org_id)
    AND id = ANY(sqlc.arg(ids)::text[])
), verified AS (
  SELECT ahr.signature,
         count(DISTINCT rie.dead_letter_id)::bigint AS prior_verified_recoveries
  FROM auto_healing_runs ahr
  JOIN recovery_impact_events rie
    ON rie.org_id = ahr.org_id
   AND rie.dead_letter_id = ahr.dead_letter_id
  WHERE ahr.org_id = sqlc.arg(org_id)
    AND ahr.status = 'applied'
    AND ahr.signature IN (SELECT signature FROM selected)
  GROUP BY ahr.signature
)
SELECT selected.id AS auto_healing_id,
       (dl.id IS NOT NULL)::boolean AS context_found,
       COALESCE(dl.workflow_json, '{}'::jsonb)::jsonb AS workflow_json,
       COALESCE(dl.node_id, '')::text AS node_id,
       COALESCE(dl.error_json, '{}'::jsonb)::jsonb AS error_json,
       COALESCE(verified.prior_verified_recoveries, 0)::bigint AS prior_verified_recoveries
FROM selected
LEFT JOIN dead_letters dl
  ON dl.org_id = sqlc.arg(org_id)
 AND dl.id = selected.dead_letter_id
LEFT JOIN verified ON verified.signature = selected.signature
ORDER BY selected.id
LIMIT 200;

-- name: DecideAutoHealingRun :execrows
UPDATE auto_healing_runs
SET status = $3, decision_actor = $4, decline_reason = $5, updated_at = now()
WHERE org_id = $1 AND id = $2 AND status = 'validated';
