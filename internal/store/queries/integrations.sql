-- Credentials/secret store, MCP, Slack, external runtimes, upstream, triggers.

-- name: InsertTriggerEvent :execrows
INSERT INTO trigger_events (id, org_id, trigger_type, workflow_id,
                            workflow_version_id, node_id, status, dedupe_key, payload_json,
                            workflow_rollout_id, workflow_rollout_variant)
VALUES ($1, $2, $3, $4, $5, $6, 'received', $7, $8, $9, $10)
-- Deterministic provider event IDs and the tenant dedupe key identify the
-- same delivery. Concurrent first deliveries can arbitrate on either unique
-- index; catch both, then let the caller re-read by the scoped dedupe key.
-- A pathological unrelated primary-key collision still fails closed because
-- that scoped re-read returns no row.
ON CONFLICT DO NOTHING;

-- name: FindTriggerEventByDedupe :one
SELECT id, org_id, trigger_type, workflow_id, workflow_version_id, node_id,
       status, run_id, dedupe_key, payload_json, skipped_reason, created_at,
       workflow_rollout_id, workflow_rollout_variant
FROM trigger_events
WHERE org_id = $1 AND dedupe_key = $2;

-- name: GetTriggerEvent :one
SELECT id, org_id, trigger_type, workflow_id, workflow_version_id, node_id,
       status, run_id, dedupe_key, payload_json, skipped_reason, created_at
FROM trigger_events
WHERE org_id = $1 AND id = $2;

-- name: MarkTriggerEventOutcome :execrows
UPDATE trigger_events
SET status = $3, skipped_reason = $4
WHERE org_id = $1 AND id = $2 AND status = 'received';

-- The trigger storm guard and its admission marker must share one transaction:
-- a process crash after the counter increment but before StartRun must not make
-- the accepted event consume the same fixed-window budget again on retry.
-- name: GetTriggerEventRateAdmissionForUpdate :one
SELECT status, rate_admitted_at
FROM trigger_events
WHERE org_id = $1 AND id = $2
FOR UPDATE;

-- name: MarkTriggerEventRateAdmitted :execrows
UPDATE trigger_events
SET rate_admitted_at = $3
WHERE org_id = $1 AND id = $2
  AND status = 'received' AND rate_admitted_at IS NULL;

-- name: MarkTriggerEventRateLimited :execrows
UPDATE trigger_events
SET status = 'skipped', skipped_reason = 'rate_limited'
WHERE org_id = $1 AND id = $2
  AND status = 'received' AND rate_admitted_at IS NULL;

-- A window is taken over when it expired, when the same event retries, or
-- when the run that owns it ended without succeeding, so a failed run never
-- swallows the resource's later events. The database clock decides expiry.
-- name: ClaimTriggerResourceDedupe :one
INSERT INTO trigger_resource_dedupes (
  org_id, workflow_id, node_id, resource_key_hash, trigger_event_id, claimed_at, expires_at
)
VALUES ($1, $2, $3, $4, $5, now(), now() + make_interval(secs => sqlc.arg(window_seconds)::int))
ON CONFLICT (org_id, workflow_id, node_id, resource_key_hash) DO UPDATE
SET trigger_event_id = EXCLUDED.trigger_event_id,
    run_id = NULL,
    claimed_at = EXCLUDED.claimed_at,
    expires_at = EXCLUDED.expires_at
WHERE trigger_resource_dedupes.expires_at <= EXCLUDED.claimed_at
   OR trigger_resource_dedupes.trigger_event_id = EXCLUDED.trigger_event_id
   OR EXISTS (
     SELECT 1 FROM runs r
     WHERE r.org_id = trigger_resource_dedupes.org_id
       AND r.id = COALESCE(trigger_resource_dedupes.run_id, (
         SELECT te.run_id FROM trigger_events te
         WHERE te.org_id = trigger_resource_dedupes.org_id
           AND te.id = trigger_resource_dedupes.trigger_event_id))
       AND r.status IN ('failed', 'cancelled', 'timed_out'))
RETURNING trigger_event_id;

-- name: GetTriggerResourceDedupe :one
SELECT org_id, workflow_id, node_id, resource_key_hash, trigger_event_id, run_id, claimed_at, expires_at
FROM trigger_resource_dedupes
WHERE org_id = $1 AND workflow_id = $2 AND node_id = $3 AND resource_key_hash = $4;

-- name: SetTriggerResourceDedupeRunID :exec
UPDATE trigger_resource_dedupes
SET run_id = $5
WHERE org_id = $1 AND workflow_id = $2 AND node_id = $3
  AND resource_key_hash = $4 AND trigger_event_id = $6;

-- name: ReleaseTriggerResourceDedupe :exec
DELETE FROM trigger_resource_dedupes
WHERE org_id = $1 AND workflow_id = $2 AND node_id = $3
  AND resource_key_hash = $4 AND trigger_event_id = $5 AND run_id IS NULL;

-- name: DeleteExpiredTriggerResourceDedupesBatch :execrows
DELETE FROM trigger_resource_dedupes WHERE (org_id, workflow_id, node_id, resource_key_hash) IN (
  SELECT d.org_id, d.workflow_id, d.node_id, d.resource_key_hash FROM trigger_resource_dedupes d
  WHERE d.org_id = sqlc.arg(target_org)::text
    AND d.expires_at < sqlc.arg(cutoff)::timestamptz
  ORDER BY d.expires_at
  LIMIT sqlc.arg(batch_size)
);

-- name: ListWorkflowTriggerEvents :many
SELECT id, org_id, trigger_type, workflow_id, workflow_version_id, node_id,
       status, run_id, payload_json, skipped_reason, created_at
FROM trigger_events
WHERE org_id = $1 AND workflow_id = $2
ORDER BY created_at DESC, id DESC
LIMIT $3;

-- name: GetWorkflowTriggerEvent :one
SELECT id, org_id, trigger_type, workflow_id, workflow_version_id, node_id,
       status, run_id, payload_json, skipped_reason, created_at
FROM trigger_events
WHERE org_id = $1 AND workflow_id = $2 AND id = $3;

-- name: GetMcpConnectionByAlias :one
SELECT * FROM mcp_connections WHERE org_id = $1 AND alias = $2;

-- name: GetMcpConnectionByAliasForUpdate :one
SELECT * FROM mcp_connections WHERE org_id = $1 AND alias = $2 FOR UPDATE;

-- name: InsertMcpConnection :exec
INSERT INTO mcp_connections (id, org_id, alias, transport, command, args, url, env_refs, enabled, status, created_by)
VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11);

-- name: GetMcpToolDescriptor :one
SELECT * FROM mcp_tool_descriptors WHERE connection_id = $1 AND name = $2;

-- Discovery locks the stored rows it is about to refresh, so what it audits
-- as the previous definition is what the upsert replaced.
-- name: ListMcpToolDescriptorsByNamesForUpdate :many
SELECT * FROM mcp_tool_descriptors
WHERE connection_id = $1 AND name = ANY(sqlc.arg(names)::text[])
ORDER BY name
FOR UPDATE;

-- An admin approves a definition, not a name: when a stored definition
-- changes, the tool goes back to disabled, write-side and hidden from AI, and
-- one that had been approved waits for review.
-- name: UpsertMcpToolDescriptor :exec
WITH locked_connection AS (
  SELECT mcp_connections.id
  FROM mcp_connections
  WHERE mcp_connections.id = sqlc.arg(connection_id)
  FOR KEY SHARE
)
INSERT INTO mcp_tool_descriptors (id, connection_id, name, description, input_schema, definition_sha256, write_side, enabled, rate_limit_per_min)
SELECT sqlc.arg(id), locked_connection.id, sqlc.arg(name), sqlc.arg(description),
       sqlc.arg(input_schema), sqlc.arg(definition_sha256), sqlc.arg(write_side), sqlc.arg(enabled), sqlc.arg(rate_limit_per_min)
FROM locked_connection
ON CONFLICT (connection_id, name) DO UPDATE SET
  description = EXCLUDED.description,
  input_schema = EXCLUDED.input_schema,
  definition_sha256 = EXCLUDED.definition_sha256,
  review_required = mcp_tool_descriptors.review_required
    OR (mcp_tool_descriptors.definition_sha256 IS DISTINCT FROM EXCLUDED.definition_sha256
      AND (mcp_tool_descriptors.enabled OR mcp_tool_descriptors.expose_to_ai OR NOT mcp_tool_descriptors.write_side)),
  enabled = mcp_tool_descriptors.enabled
    AND mcp_tool_descriptors.definition_sha256 IS NOT DISTINCT FROM EXCLUDED.definition_sha256,
  write_side = mcp_tool_descriptors.write_side
    OR mcp_tool_descriptors.definition_sha256 IS DISTINCT FROM EXCLUDED.definition_sha256,
  expose_to_ai = mcp_tool_descriptors.expose_to_ai
    AND mcp_tool_descriptors.definition_sha256 IS NOT DISTINCT FROM EXCLUDED.definition_sha256,
  updated_at = now();

-- name: ListMcpToolDescriptorsByConnection :many
SELECT * FROM mcp_tool_descriptors WHERE connection_id = $1 ORDER BY name LIMIT 200;

-- The connections panel only needs counts, and fetching every descriptor
-- row per connection made the listing N+1 in both queries and payload.
-- name: CountMcpToolDescriptorsByConnection :many
SELECT d.connection_id,
       count(*)::int AS total,
       count(*) FILTER (WHERE d.enabled)::int AS enabled,
       count(*) FILTER (WHERE d.enabled AND d.expose_to_ai)::int AS shown_to_ai,
       count(*) FILTER (WHERE d.enabled AND d.write_side)::int AS write_side,
       count(*) FILTER (WHERE d.review_required)::int AS review_required
FROM mcp_tool_descriptors d
WHERE d.connection_id = ANY(sqlc.arg(connection_ids)::text[])
GROUP BY d.connection_id;

-- name: SetMcpConnectionStatus :exec
UPDATE mcp_connections
SET status = $3, status_reason = $4, last_discovery_at = $5, updated_at = now()
WHERE org_id = $1 AND id = $2;

-- name: SetMcpConnectionEnabled :one
UPDATE mcp_connections SET enabled = $3, updated_at = now()
WHERE org_id = $1 AND alias = $2
RETURNING id;

-- name: DeleteMcpToolDescriptorsForConnection :exec
DELETE FROM mcp_tool_descriptors WHERE connection_id = $1;

-- name: DeleteMcpConnection :one
DELETE FROM mcp_connections WHERE org_id = $1 AND alias = $2 RETURNING id;

-- name: ListExposedMcpToolsForAi :many
SELECT c.alias, d.name, d.description, d.input_schema, d.write_side
FROM mcp_connections c
JOIN mcp_tool_descriptors d ON d.connection_id = c.id
WHERE c.org_id = $1 AND c.enabled = true AND c.expose_to_ai = true
  AND d.enabled = true AND d.expose_to_ai = true
ORDER BY c.alias, d.name;

-- The flags apply to the definition the caller read: no row means discovery
-- replaced it meanwhile. Enabling the tool is what settles its review.
-- name: UpdateMcpToolFlags :one
UPDATE mcp_tool_descriptors
SET enabled = $3, write_side = $4, rate_limit_per_min = $5, expose_to_ai = $6,
    review_required = review_required AND NOT $3, updated_at = now()
WHERE connection_id = $1 AND name = $2
  AND definition_sha256 IS NOT DISTINCT FROM sqlc.narg(definition_sha256)::text
RETURNING *;

-- name: CountBufferedTriggerEvents :one
SELECT count(*) FROM trigger_events te
WHERE te.org_id = sqlc.arg(org_id) AND te.workflow_id = sqlc.arg(workflow_id) AND te.status = 'buffered'
  AND (te.backfill_claim_token IS NULL OR te.backfill_claimed_at < now() - interval '5 minutes');

-- name: NextCredentialSecretVersion :one
SELECT (coalesce(max(version), 0) + 1)::int AS next_version
FROM credential_secret_versions
WHERE org_id = $1 AND credential_id = $2;

-- name: InsertCredentialSecretVersion :exec
INSERT INTO credential_secret_versions (id, org_id, credential_id, version, ciphertext,
  data_nonce, data_tag, wrapped_key, wrap_nonce, wrap_tag, key_version, created_by)
VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12);

-- name: GetCredentialSecretVersion :one
SELECT id, org_id, credential_id, version, ciphertext, data_nonce, data_tag,
       wrapped_key, wrap_nonce, wrap_tag, key_version
FROM credential_secret_versions
WHERE id = $1 AND org_id = $2 AND revoked_at IS NULL;

-- name: RevokeCredentialSecretVersion :exec
UPDATE credential_secret_versions SET revoked_at = now()
WHERE id = $1 AND org_id = $2 AND revoked_at IS NULL;

-- name: GetCredentialByName :one
SELECT * FROM credentials WHERE org_id = $1 AND kind = $2 AND name = $3;

-- name: InsertCredential :exec
INSERT INTO credentials (id, org_id, name, kind, secret_ref, created_by)
VALUES ($1, $2, $3, $4, $5, $6);

-- name: UpdateCredentialSecretRef :exec
UPDATE credentials SET secret_ref = sqlc.arg(secret_ref), updated_at = now()
WHERE org_id = $1 AND id = $2;

-- name: ListCredentials :many
SELECT id, org_id, name, kind, secret_ref, metadata, created_by, created_at, updated_at, expires_at
FROM credentials WHERE org_id = $1 ORDER BY name LIMIT 500;

-- The authoring catalog is intentionally incapable of reading secret_ref or
-- arbitrary credential metadata. It exposes only exact non-secret binding
-- identifiers plus lifecycle posture.
-- name: ListAuthoringCredentialCapabilities :many
SELECT id, name, kind, (secret_ref <> '')::bool AS configured, expires_at, updated_at
FROM credentials
WHERE org_id = $1
ORDER BY name, id
LIMIT 201;

-- name: GetCredentialByOrgName :one
SELECT id, org_id, name, kind, secret_ref, updated_at, expires_at
FROM credentials WHERE org_id = $1 AND name = $2;

-- Names are unique per org but compared case-insensitively here; callers
-- treat more than one row as ambiguous.
-- name: ListTemplateSecretCredentials :many
SELECT secret_ref, expires_at FROM credentials
WHERE org_id = sqlc.arg(org_id) AND kind = sqlc.arg(kind) AND upper(name) = sqlc.arg(upper_name)::text
ORDER BY id
LIMIT 2;

-- name: LockCredentialByName :one
SELECT id, kind, secret_ref, updated_at FROM credentials
WHERE org_id = $1 AND name = $2 FOR UPDATE;

-- name: RotateCredentialSecretRefCAS :one
UPDATE credentials SET secret_ref = sqlc.arg(new_secret_ref), updated_at = now()
WHERE org_id = $1 AND name = $2 AND updated_at = sqlc.arg(if_match)
RETURNING updated_at;

-- name: DeleteCredential :execrows
DELETE FROM credentials WHERE org_id = $1 AND id = $2;

-- name: SetCredentialExpiry :one
UPDATE credentials SET expires_at = sqlc.narg(expires_at), updated_at = now()
WHERE org_id = $1 AND name = $2
  AND (sqlc.narg(if_match)::timestamptz IS NULL OR updated_at = sqlc.narg(if_match))
RETURNING updated_at;

-- name: ListCredentialUsageRows :many
SELECT metadata ->> 'credentialName' AS credential_name, created_at,
       coalesce((metadata ->> 'ok')::bool, true) AS ok, metadata ->> 'error' AS error_message
FROM usage_events
WHERE org_id = $1 AND created_at >= $2
  AND (metric LIKE 'tool.%' OR metric = 'http.auth') AND metadata ? 'credentialName'
ORDER BY created_at DESC
LIMIT 10000;

-- name: ListMcpConnectionsForHealth :many
SELECT id, alias, transport, env_refs, enabled, status FROM mcp_connections
WHERE org_id = $1 ORDER BY alias LIMIT 200;

-- name: InsertCredentialFull :exec
INSERT INTO credentials (id, org_id, name, kind, secret_ref, metadata, expires_at, created_by)
VALUES ($1, $2, $3, $4, $5, $6, $7, $8);

-- name: InsertSlackInteractionConnection :exec
INSERT INTO slack_interaction_connections (id, org_id, name, team_id, signing_credential_name,
  user_mappings, enabled, created_by)
VALUES ($1, $2, $3, $4, $5, $6, $7, $8);

-- name: ListSlackInteractionConnections :many
SELECT * FROM slack_interaction_connections WHERE org_id = $1 ORDER BY name LIMIT 100;

-- name: GetSlackInteractionConnection :one
SELECT * FROM slack_interaction_connections WHERE org_id = $1 AND id = $2;

-- A mapping outlives the membership, so only a current member is mentioned.
-- The path yields nothing for a connection saved without mappings (JSON null).
-- name: ListSlackUserIDsForMember :many
SELECT DISTINCT (m.value->>'slackUserId')::text AS slack_user_id
FROM org_members o
JOIN slack_interaction_connections c ON c.org_id = o.org_id AND c.enabled
CROSS JOIN LATERAL jsonb_path_query(c.user_mappings, '$[*]') AS m(value)
WHERE o.org_id = sqlc.arg(org_id) AND o.user_id = sqlc.arg(user_id)
  AND m.value->>'userId' = o.user_id AND m.value->>'slackUserId' IS NOT NULL;

-- name: GetSlackInteractionConnectionForCallback :one
SELECT * FROM slack_interaction_connections WHERE id = $1;

-- name: UpdateSlackInteractionConnection :execrows
UPDATE slack_interaction_connections
SET name = $3, team_id = $4, signing_credential_name = $5, user_mappings = $6,
    enabled = $7, updated_at = now()
WHERE org_id = $1 AND id = $2;

-- name: DeleteSlackInteractionConnection :execrows
DELETE FROM slack_interaction_connections WHERE org_id = $1 AND id = $2;

-- name: PurgeExpiredSlackReceipts :exec
DELETE FROM slack_interaction_receipts
WHERE org_id = $1 AND connection_id = $2 AND created_at < $3;

-- name: InsertSlackInteractionReceipt :execrows
INSERT INTO slack_interaction_receipts (id, org_id, connection_id)
VALUES ($1, $2, $3)
ON CONFLICT (id) DO NOTHING;

-- name: HasSlackInteractionReceipt :one
SELECT EXISTS (
  SELECT 1 FROM slack_interaction_receipts
  WHERE id = $1 AND org_id = $2 AND connection_id = $3
);

-- name: InsertUpstreamHealthSource :one
INSERT INTO upstream_health_sources (id, org_id, name, kind, url,
                                     expected_components, check_interval_seconds,
                                     failure_threshold, enabled, created_by)
VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
RETURNING *;

-- name: ListUpstreamHealthSources :many
SELECT * FROM upstream_health_sources
WHERE org_id = $1
ORDER BY lower(name);

-- name: GetUpstreamHealthSource :one
SELECT * FROM upstream_health_sources
WHERE org_id = $1 AND id = $2;

-- name: LockUpstreamHealthSource :one
SELECT * FROM upstream_health_sources
WHERE org_id = $1 AND id = $2
FOR UPDATE;

-- Claim-to-poll: the due check reads last_checked_at and the poller only
-- writes it AFTER fetching, so every replica polled every due source.
-- Stamping the clock inside the claim makes the sweep exclusive without a
-- lock — the loser simply sees a source that is no longer due.
-- name: ClaimDueUpstreamHealthSources :many
UPDATE upstream_health_sources SET last_checked_at = now()
FROM (
  SELECT due.id FROM upstream_health_sources AS due
  WHERE due.enabled = true
    AND (due.last_checked_at IS NULL
         OR due.last_checked_at <= now() - make_interval(secs => due.check_interval_seconds))
  ORDER BY due.last_checked_at NULLS FIRST
  LIMIT sqlc.arg(row_limit)
  FOR UPDATE SKIP LOCKED
) AS claimed
WHERE upstream_health_sources.id = claimed.id
RETURNING upstream_health_sources.*;

-- recheck (new target or enabled state) makes the source due at once and drops
-- the old answer, except that an enabled degraded source stays degraded until
-- that poll: nothing resumes on a guess.
-- name: UpdateUpstreamHealthSource :one
UPDATE upstream_health_sources
SET name = sqlc.arg(name),
    kind = sqlc.arg(kind),
    url = sqlc.arg(url),
    expected_components = sqlc.arg(expected_components),
    check_interval_seconds = sqlc.arg(check_interval_seconds),
    failure_threshold = COALESCE(sqlc.narg(failure_threshold), failure_threshold),
    enabled = sqlc.arg(enabled),
    last_degraded = last_degraded AND enabled = sqlc.arg(enabled),
    last_status = CASE WHEN enabled = sqlc.arg(enabled) AND (last_degraded OR NOT sqlc.arg(recheck)::boolean) THEN last_status END,
    last_checked_at = CASE WHEN NOT sqlc.arg(recheck)::boolean THEN last_checked_at END,
    last_error_reason = CASE WHEN NOT sqlc.arg(recheck)::boolean THEN last_error_reason END,
    consecutive_failures = CASE WHEN sqlc.arg(recheck)::boolean THEN 0 ELSE consecutive_failures END,
    updated_at = now()
WHERE org_id = sqlc.arg(org_id) AND id = sqlc.arg(id)
RETURNING *;

-- name: DeleteUpstreamHealthSource :one
DELETE FROM upstream_health_sources
WHERE org_id = $1 AND id = $2
RETURNING *;

-- name: RecordUpstreamStatus :exec
UPDATE upstream_health_sources
SET last_status = sqlc.arg(last_status),
    last_degraded = sqlc.arg(last_degraded),
    last_checked_at = now(),
    last_error_reason = NULL,
    consecutive_failures = CASE WHEN sqlc.arg(last_degraded)::boolean THEN consecutive_failures ELSE 0 END,
    updated_at = now()
WHERE org_id = sqlc.arg(org_id) AND id = sqlc.arg(id);

-- name: IncrementUpstreamProbeFailure :one
UPDATE upstream_health_sources
SET consecutive_failures = LEAST(consecutive_failures + 1, 1000000),
    last_checked_at = now(),
    last_error_reason = sqlc.arg(last_error_reason),
    updated_at = now()
WHERE org_id = sqlc.arg(org_id) AND id = sqlc.arg(id)
RETURNING consecutive_failures, failure_threshold;

-- name: RecordUpstreamPollError :exec
UPDATE upstream_health_sources
SET last_checked_at = now(), last_error_reason = $3, updated_at = now()
WHERE org_id = $1 AND id = $2;

-- name: PauseWorkflowsForUpstream :many
UPDATE workflows AS w
SET status = 'paused_upstream_degraded', paused_reason = sqlc.arg(paused_reason)
WHERE w.org_id = sqlc.arg(org_id)
  AND w.deleted_at IS NULL
  AND w.status = 'active'
  AND (
    SELECT v.upstream_health_sources FROM workflow_versions AS v
    WHERE v.org_id = w.org_id AND v.workflow_id = w.id
    ORDER BY v.version DESC LIMIT 1
  ) @> jsonb_build_array(sqlc.arg(source_name)::text)
RETURNING w.id;

-- Lifts upstream pauses whose latest version has no enabled degraded source
-- left; workflow_id and source_name optionally narrow the set.
-- name: ResumeUpstreamPausedWorkflows :many
UPDATE workflows AS w
SET status = 'active', paused_reason = NULL
WHERE w.org_id = sqlc.arg(org_id)
  AND (sqlc.narg(workflow_id)::text IS NULL OR w.id = sqlc.narg(workflow_id)::text)
  AND w.deleted_at IS NULL
  AND w.status = 'paused_upstream_degraded'
  AND (sqlc.narg(source_name)::text IS NULL OR (
    SELECT v.upstream_health_sources FROM workflow_versions AS v
    WHERE v.org_id = w.org_id AND v.workflow_id = w.id
    ORDER BY v.version DESC LIMIT 1
  ) @> jsonb_build_array(sqlc.narg(source_name)::text))
  AND NOT EXISTS (
    SELECT 1 FROM upstream_health_sources AS s
    WHERE s.org_id = w.org_id
      AND s.enabled = true
      AND s.last_degraded = true
      AND (
        SELECT v.upstream_health_sources FROM workflow_versions AS v
        WHERE v.org_id = w.org_id AND v.workflow_id = w.id
        ORDER BY v.version DESC LIMIT 1
      ) @> jsonb_build_array(s.name)
  )
RETURNING w.id;

-- Pauses every active workflow whose latest version watches a degraded source:
-- a new subscription, or a pause that raced another source's resume.
-- name: PauseUnpausedUpstreamWorkflowsGlobal :many
UPDATE workflows AS w
SET status = 'paused_upstream_degraded',
    paused_reason = 'Upstream "' || degraded.name || '" degraded (' || degraded.last_status || ')'
FROM (
  SELECT DISTINCT ON (active.id) active.id, s.org_id, s.name, s.kind, COALESCE(s.last_status, '') AS last_status
  FROM upstream_health_sources AS s
  JOIN workflows AS active
    ON active.org_id = s.org_id AND active.status = 'active' AND active.deleted_at IS NULL
  WHERE s.enabled AND s.last_degraded
    AND (
      SELECT v.upstream_health_sources FROM workflow_versions AS v
      WHERE v.org_id = active.org_id AND v.workflow_id = active.id
      ORDER BY v.version DESC LIMIT 1
    ) @> jsonb_build_array(s.name)
  ORDER BY active.id, s.name
) AS degraded
WHERE w.org_id = degraded.org_id AND w.id = degraded.id AND w.status = 'active'
RETURNING w.org_id, w.id, degraded.name AS source_name, degraded.kind AS source_kind, degraded.last_status::text AS last_status;

-- name: ResumeOrphanedUpstreamPausedWorkflowsGlobal :many
UPDATE workflows AS w
SET status = 'active', paused_reason = NULL
WHERE w.deleted_at IS NULL
  AND w.status = 'paused_upstream_degraded'
  AND NOT EXISTS (
    SELECT 1 FROM upstream_health_sources AS s
    WHERE s.org_id = w.org_id
      AND s.enabled = true
      AND s.last_degraded = true
      AND (
        SELECT v.upstream_health_sources FROM workflow_versions AS v
        WHERE v.org_id = w.org_id AND v.workflow_id = w.id
        ORDER BY v.version DESC LIMIT 1
      ) @> jsonb_build_array(s.name)
  )
RETURNING w.org_id, w.id;

-- name: ListMcpConnections :many
SELECT * FROM mcp_connections WHERE org_id = $1 ORDER BY alias ASC LIMIT 200;

-- Write-side tools a workflow step can call: the MCP client refuses a
-- disabled or inactive connection and a disabled tool.
-- name: ListCallableWriteSideMcpTools :many
SELECT c.alias, d.name
FROM mcp_tool_descriptors d
JOIN mcp_connections c ON c.id = d.connection_id
WHERE c.org_id = $1 AND c.enabled AND c.status = 'active' AND d.enabled AND d.write_side
ORDER BY c.alias, d.name
LIMIT 200;
