-- name: ListRunMapNodes :many
SELECT node_id, status, coalesce(attempts, 0)::int AS attempts, started_at, finished_at, state_json,
       coalesce(error_json->>'childRunId', '')::text AS failed_child_run_id
FROM run_nodes
WHERE org_id = $1 AND run_id = $2
ORDER BY node_id;

-- name: ListRunNodeCosts :many
SELECT coalesce(metadata->>'nodeId', '')::text AS node_id,
       coalesce(sum(greatest((metadata->>'costUsd')::double precision, 0))
         FILTER (WHERE jsonb_typeof(metadata->'costUsd') = 'number'), 0)::float8 AS cost_usd,
       coalesce(sum(quantity), 0)::bigint AS tokens
FROM usage_events
WHERE org_id = $1 AND run_id = $2 AND metric = 'llm.completion'
  AND metadata->'providerSimulated' IS DISTINCT FROM 'true'::jsonb
GROUP BY 1;

-- How long this step usually takes in this workflow: the median of its
-- successful executions in the workflow's last 200 runs, so the cost of a
-- poll never grows with the workflow's history.
-- name: ListRunNodeTypicalDurations :many
WITH recent_runs AS (
  SELECT r.id FROM runs r
  WHERE r.org_id = sqlc.arg(org_id) AND r.workflow_id = sqlc.arg(workflow_id)::text AND r.id <> sqlc.arg(run_id)
  ORDER BY r.created_at DESC, r.id DESC
  LIMIT 200
)
SELECT rn.node_id,
       (percentile_cont(0.5) WITHIN GROUP (ORDER BY extract(epoch FROM rn.finished_at - rn.started_at) * 1000))::float8 AS median_ms
FROM recent_runs
JOIN run_nodes rn ON rn.org_id = sqlc.arg(org_id) AND rn.run_id = recent_runs.id
WHERE rn.status = 'succeeded' AND rn.started_at IS NOT NULL AND rn.finished_at IS NOT NULL
  AND rn.node_id = ANY(sqlc.arg(node_ids)::text[])
GROUP BY rn.node_id;

-- The latest events of each agent node, so one busy node cannot hide another's lane.
-- name: ListRunAgentEvents :many
SELECT node_id, type, payload, created_at FROM (
  SELECT coalesce(node_id, '')::text AS node_id, type, payload, created_at, seq,
         row_number() OVER (PARTITION BY node_id ORDER BY seq DESC) AS recent
  FROM run_events
  WHERE org_id = sqlc.arg(org_id) AND run_id = sqlc.arg(run_id) AND (type LIKE 'agent.%' OR type LIKE 'multi_agent.%')
) events
WHERE recent <= sqlc.arg(per_node)::int
ORDER BY seq;

-- name: ListPendingToolApprovalsForOrg :many
SELECT t.id, t.run_id, t.node_id, t.tool, t.requester_ids, t.expires_at, t.created_at,
       coalesce(r.workflow_id, '')::text AS workflow_id, coalesce(r.created_by, '')::text AS started_by,
       coalesce((SELECT sa.actor FROM run_actors sa WHERE sa.run_id = r.id AND sa.node_id = '' AND sa.role = 'service' LIMIT 1), '')::text AS service_principal,
       coalesce(w.name, r.input_json->'workflow'->>'name', '')::text AS workflow_name,
       coalesce(jsonb_path_query_first(r.input_json, '$.workflow.nodes[*] ? (@.id == $node).label', jsonb_build_object('node', t.node_id)) #>> '{}', '')::text AS step_label
FROM tool_approval_requests t
JOIN runs r ON r.id = t.run_id AND r.org_id = t.org_id
LEFT JOIN workflows w ON w.org_id = r.org_id AND w.id = r.workflow_id
WHERE t.org_id = sqlc.arg(org_id) AND t.status = 'pending' AND t.consumed_at IS NULL AND t.expires_at > now()
  AND (sqlc.narg(exclude_viewer)::text IS NULL OR sqlc.narg(exclude_viewer)::text <> ALL (t.requester_ids))
  AND r.status = 'running' AND r.replay_mode IS NULL
  AND EXISTS (SELECT 1 FROM run_nodes rn WHERE rn.org_id = t.org_id AND rn.run_id = t.run_id AND rn.node_id = t.node_id
              AND rn.status = 'waiting' AND rn.state_json #>> '{waiting,kind}' = 'tool_approval')
ORDER BY t.created_at
LIMIT 50;

-- name: ListWaitingPersonStepsForOrg :many
SELECT rn.run_id, rn.node_id, rn.started_at, coalesce(rn.state_json->'waiting'->>'kind', '')::text AS kind,
       coalesce(r.workflow_id, '')::text AS workflow_id, coalesce(r.created_by, '')::text AS started_by,
       coalesce((SELECT sa.actor FROM run_actors sa WHERE sa.run_id = r.id AND sa.node_id = '' AND sa.role = 'service' LIMIT 1), '')::text AS service_principal,
       coalesce(w.name, r.input_json->'workflow'->>'name', '')::text AS workflow_name,
       coalesce(rn.state_json->'waiting'->>'title', '')::text AS waiting_title,
       coalesce(jsonb_path_query_first(r.input_json, '$.workflow.nodes[*] ? (@.id == $node).label', jsonb_build_object('node', rn.node_id)) #>> '{}', '')::text AS step_label,
       coalesce(CASE WHEN rn.state_json->'waiting'->>'kind' = 'human_form' THEN rn.state_json->'waiting'->>'resumeTokenExpiresAt'
                     WHEN rn.state_json->'waiting'->'timeoutState' IS NULL OR rn.state_json->'waiting'->'timeoutState' = 'null'::jsonb
                     THEN rn.state_json->'waiting'->>'deadlineAt' END, '')::text AS deadline_at,
       coalesce(rn.state_json->'waiting'->>'onTimeout', '')::text AS on_timeout
FROM run_nodes rn
JOIN runs r ON r.org_id = rn.org_id AND r.id = rn.run_id
LEFT JOIN workflows w ON w.org_id = r.org_id AND w.id = r.workflow_id
WHERE rn.org_id = $1 AND rn.status = 'waiting' AND r.status = 'running' AND r.replay_mode IS NULL
  AND (rn.state_json->'waiting'->>'kind' = 'approval'
       OR (rn.state_json->'waiting'->>'kind' = 'human_form'
           AND (rn.state_json->'waiting'->>'resumeTokenExpiresAt')::timestamptz > now()))
ORDER BY nullif(CASE WHEN rn.state_json->'waiting'->>'kind' = 'human_form' THEN rn.state_json->'waiting'->>'resumeTokenExpiresAt'
                     WHEN rn.state_json->'waiting'->'timeoutState' IS NULL OR rn.state_json->'waiting'->'timeoutState' = 'null'::jsonb
                     THEN rn.state_json->'waiting'->>'deadlineAt' END, '') NULLS LAST,
         rn.started_at NULLS LAST
LIMIT 50;

-- name: ListPendingToolApprovalRequesters :many
SELECT node_id, requester_ids, eligible_approvers FROM tool_approval_requests
WHERE org_id = $1 AND run_id = $2 AND status = 'pending' AND consumed_at IS NULL AND expires_at > now();

-- Recovery patches a person must approve: validated, awaiting approval, and
-- not yet approved at the case's current revision.
-- name: ListRecoveryPatchesAwaitingApproval :many
SELECT c.id, c.run_id, c.source_node_id, coalesce(c.workflow_id, '')::text AS workflow_id, c.updated_at,
       coalesce(w.name, r.input_json->'workflow'->>'name', '')::text AS workflow_name,
       coalesce(jsonb_path_query_first(r.input_json, '$.workflow.nodes[*] ? (@.id == $node).label', jsonb_build_object('node', c.source_node_id)) #>> '{}', '')::text AS step_label,
       coalesce(cand.actor_kind, 'system')::text AS candidate_actor_kind, coalesce(cand.actor_id, '')::text AS candidate_actor_id,
       coalesce(val.actor_id, '')::text AS validation_actor_id
FROM recovery_cases c
LEFT JOIN runs r ON r.org_id = c.org_id AND r.id = c.run_id
LEFT JOIN workflows w ON w.org_id = c.org_id AND w.id = c.workflow_id
LEFT JOIN LATERAL (
  SELECT a.actor_id, a.payload_json FROM recovery_case_artifacts a
  WHERE a.org_id = c.org_id AND a.case_id = c.id AND a.kind = 'validation'
  ORDER BY a.created_at DESC, a.id DESC LIMIT 1
) val ON true
LEFT JOIN recovery_case_artifacts cand ON cand.org_id = c.org_id AND cand.case_id = c.id
  AND cand.kind = 'candidate' AND cand.id = val.payload_json->>'candidateArtifactId'
WHERE c.org_id = sqlc.arg(org_id) AND c.state = 'awaiting_approval' AND c.source = 'semantic_violation'
  AND NOT EXISTS (
    SELECT 1 FROM recovery_approval_grants g
    WHERE g.org_id = c.org_id AND g.case_id = c.id AND g.case_revision = c.revision
      AND g.consumed_at IS NULL AND g.revoked_at IS NULL AND g.expires_at > now()
  )
ORDER BY c.updated_at, c.id
LIMIT 50;

-- Decisions people took since a moment: tool approvals, publish requests,
-- agent gates, recovery approvals (a repeated approval of one revision counts
-- once) and approval or form steps a member resumed.
-- name: CountDecisionsSince :one
WITH decided AS (
  SELECT t.decided_by AS actor FROM tool_approval_requests t
  WHERE t.org_id = sqlc.arg(org_id) AND t.decided_at >= sqlc.arg(since)::timestamptz AND t.decided_by IS NOT NULL
  UNION ALL
  SELECT p.decided_by FROM publish_requests p
  WHERE p.org_id = sqlc.arg(org_id) AND p.decided_at >= sqlc.arg(since)::timestamptz AND p.decided_by IS NOT NULL
  UNION ALL
  SELECT g.decided_by FROM agent_session_gates g
  WHERE g.org_id = sqlc.arg(org_id) AND g.decided_at >= sqlc.arg(since)::timestamptz AND g.decided_by IS NOT NULL
  UNION ALL
  SELECT h.answered_by FROM handoffs h
  WHERE h.org_id = sqlc.arg(org_id) AND h.answered_at >= sqlc.arg(since)::timestamptz AND h.answered_by IS NOT NULL
  UNION ALL
  SELECT rg.granted_by FROM (
    SELECT DISTINCT ra.case_id, ra.case_revision, ra.granted_by FROM recovery_approval_grants ra
    WHERE ra.org_id = sqlc.arg(org_id) AND ra.created_at >= sqlc.arg(since)::timestamptz
  ) rg
  UNION ALL
  SELECT a.user_id FROM audit_logs a JOIN runs r ON r.org_id = a.org_id AND r.id = a.target_id
  WHERE a.org_id = sqlc.arg(org_id) AND a.action = 'run.resumed' AND a.created_at >= sqlc.arg(since)::timestamptz
    AND a.user_id IS NOT NULL
    AND (a.user_id = sqlc.arg(viewer)::text
         OR EXISTS (SELECT 1 FROM org_members m WHERE m.org_id = a.org_id AND m.user_id = a.user_id))
    AND jsonb_path_exists(r.input_json, '$.workflow.nodes[*] ? (@.id == $node && (@.type == "approval" || @.type == "human_form"))',
                          jsonb_build_object('node', a.metadata->>'nodeId'))
)
SELECT count(*) FILTER (WHERE d.actor = sqlc.arg(viewer)::text)::int AS by_you,
       count(*) FILTER (WHERE d.actor <> sqlc.arg(viewer)::text)::int AS by_others
FROM decided d;

-- name: GetToolApprovalDecision :one
SELECT t.id, t.run_id, t.node_id, t.tool, t.params_json, t.params_digest, t.requester_ids, t.status,
       t.decided_by, t.decided_at, t.consumed_at, t.expires_at, t.created_at,
       r.status AS run_status, (r.replay_mode IS NOT NULL)::bool AS replay,
       coalesce(r.workflow_id, '')::text AS workflow_id, coalesce(r.created_by, '')::text AS started_by,
       coalesce((SELECT sa.actor FROM run_actors sa WHERE sa.run_id = r.id AND sa.node_id = '' AND sa.role = 'service' LIMIT 1), '')::text AS service_principal,
       coalesce(v.created_by, '')::text AS version_saved_by,
       coalesce(w.name, r.input_json->'workflow'->>'name', '')::text AS workflow_name,
       coalesce(jsonb_path_query_first(r.input_json, '$.workflow.nodes[*] ? (@.id == $node).label', jsonb_build_object('node', t.node_id)) #>> '{}', '')::text AS step_label,
       coalesce(r.input_json->'workflow', '{}'::jsonb)::jsonb AS workflow,
       EXISTS (SELECT 1 FROM run_nodes rn WHERE rn.org_id = t.org_id AND rn.run_id = t.run_id AND rn.node_id = t.node_id
               AND rn.status = 'waiting' AND rn.state_json #>> '{waiting,approvalId}' = t.id)::bool AS waiting
FROM tool_approval_requests t
JOIN runs r ON r.id = t.run_id AND r.org_id = t.org_id
LEFT JOIN workflow_versions v ON v.org_id = r.org_id AND v.id = r.workflow_version_id
LEFT JOIN workflows w ON w.org_id = r.org_id AND w.id = r.workflow_id
WHERE t.id = sqlc.arg(id) AND t.org_id = sqlc.arg(org_id);

-- The steps of a run that finished before a moment, latest first, with the total.
-- name: ListRunStepsFinishedBefore :many
SELECT node_id, status, finished_at, count(*) OVER ()::int AS total
FROM run_nodes
WHERE org_id = sqlc.arg(org_id) AND run_id = sqlc.arg(run_id) AND node_id <> sqlc.arg(node_id)
  AND finished_at IS NOT NULL AND finished_at <= sqlc.arg(before)::timestamptz
ORDER BY finished_at DESC, node_id DESC
LIMIT sqlc.arg(page_limit);

-- name: ListMemberEmails :many
SELECT user_id, coalesce(email, '')::text AS email FROM org_members
WHERE org_id = sqlc.arg(org_id) AND user_id = ANY(sqlc.arg(user_ids)::text[]);

-- A publish request's name: the live workflow's, else the draft's.
-- name: ListPublishRequestNames :many
SELECT pr.id, coalesce(w.name, d.document->>'name', '')::text AS name
FROM publish_requests pr
LEFT JOIN workflows w ON w.org_id = pr.org_id AND w.id = pr.workflow_id
LEFT JOIN workflow_drafts d ON w.id IS NULL AND d.org_id = pr.org_id AND d.id = pr.draft_id
WHERE pr.org_id = sqlc.arg(org_id) AND pr.id = ANY(sqlc.arg(ids)::text[]);

-- name: ListRunActivity :many
SELECT id, user_id, action, target_id, metadata, created_at FROM (
  (SELECT a.id, coalesce(a.user_id, '')::text AS user_id, a.action, coalesce(a.target_id, '')::text AS target_id, a.metadata, a.created_at
   FROM audit_logs a
   WHERE sqlc.arg(include_mcp)::bool AND a.org_id = sqlc.arg(org_id) AND a.action = 'mcp.tool.invoked'
     AND (a.metadata #>> '{subject,runId}') = sqlc.arg(run_id)::text
   ORDER BY a.created_at DESC, a.id DESC
   LIMIT sqlc.arg(page_limit))
  UNION ALL
  (SELECT a.id, coalesce(a.user_id, '')::text AS user_id, a.action, coalesce(a.target_id, '')::text AS target_id, a.metadata, a.created_at
   FROM audit_logs a
   WHERE a.org_id = sqlc.arg(org_id) AND a.target_id = sqlc.arg(run_id)::text AND a.action = 'ai.run.explained'
   ORDER BY a.created_at DESC, a.id DESC
   LIMIT sqlc.arg(page_limit))
) activity
ORDER BY created_at DESC, id DESC
LIMIT sqlc.arg(page_limit);

-- The write attempts each step spent after its latest claim, in one pass
-- over the run's claim and attempt events.
-- name: ListRunWriteAttempts :many
SELECT node_id, count(*)::int AS attempts FROM (
  SELECT coalesce(e.node_id, '')::text AS node_id, e.type, e.seq,
         max(e.seq) FILTER (WHERE e.type = 'node.running') OVER (PARTITION BY e.node_id) AS claimed
  FROM run_events e
  WHERE e.org_id = sqlc.arg(org_id) AND e.run_id = sqlc.arg(run_id)
    AND (e.type = 'node.running' OR e.type LIKE '%.write.attempted')
) marks
WHERE type LIKE '%.write.attempted' AND seq > coalesce(claimed, 0)
GROUP BY node_id;

-- Who started a run, how it was triggered and the version it runs. The
-- run.started actor is the run's first event until retention purges it; then
-- the run's service principal or creator stands in, as for decisions.
-- name: GetRunOrigin :one
SELECT
  coalesce((SELECT CASE WHEN first.type = 'run.started' THEN first.actor END
            FROM (SELECT e.type, e.actor FROM run_events e WHERE e.run_id = r.id AND e.org_id = r.org_id ORDER BY e.seq LIMIT 1) first),
           (SELECT sa.actor FROM run_actors sa WHERE sa.run_id = r.id AND sa.node_id = '' AND sa.role = 'service' LIMIT 1),
           r.created_by, '')::text AS started_by,
  coalesce(r.trigger_kind, '')::text AS trigger_kind,
  coalesce(v.version, 0)::int AS version, coalesce(v.created_by, '')::text AS version_saved_by
FROM runs r
LEFT JOIN workflow_versions v ON v.org_id = r.org_id AND v.id = r.workflow_version_id
WHERE r.org_id = sqlc.arg(org_id) AND r.id = sqlc.arg(run_id);

-- Earlier answers to the same step across the workflow's last 200 runs: the
-- latest five, each carrying the approved and denied totals of the window.
-- name: ListEarlierToolDecisions :many
WITH recent AS (
  SELECT r.id FROM runs r
  WHERE r.org_id = sqlc.arg(org_id) AND r.workflow_id = sqlc.arg(workflow_id)::text
  ORDER BY r.created_at DESC, r.id DESC
  LIMIT 200
)
SELECT t.run_id, t.status, t.decided_by::text AS decided_by, t.decided_at::timestamptz AS decided_at,
       (count(*) FILTER (WHERE t.status = 'approved') OVER ())::int AS approved,
       (count(*) FILTER (WHERE t.status = 'denied') OVER ())::int AS denied
FROM tool_approval_requests t
JOIN recent ON t.run_id = recent.id
WHERE t.org_id = sqlc.arg(org_id) AND t.node_id = sqlc.arg(node_id) AND t.id <> sqlc.arg(id)
  AND t.status IN ('approved', 'denied')
ORDER BY t.decided_at DESC, t.id DESC
LIMIT 5;
