-- name: InsertHandoff :one
-- One open question per requester and draft context: asking again returns it.
INSERT INTO handoffs (id, org_id, kind, from_actor, requested_by, question, context, context_digest, workflow_id, draft_name)
VALUES (sqlc.arg(id), sqlc.arg(org_id), sqlc.arg(kind), sqlc.arg(from_actor), sqlc.arg(requested_by), sqlc.arg(question),
        sqlc.arg(context), sqlc.arg(context_digest), sqlc.narg(workflow_id), sqlc.narg(draft_name))
ON CONFLICT (org_id, requested_by, context_digest) WHERE status = 'open' DO NOTHING
RETURNING *;

-- name: GetOpenHandoffByContext :one
SELECT * FROM handoffs
WHERE org_id = sqlc.arg(org_id) AND requested_by = sqlc.arg(requested_by)
  AND context_digest = sqlc.arg(context_digest) AND status = 'open';

-- name: CountOpenHandoffsByRequester :one
SELECT count(*)::int FROM handoffs
WHERE org_id = sqlc.arg(org_id) AND requested_by = sqlc.arg(requested_by) AND status = 'open';

-- name: GetHandoff :one
SELECT * FROM handoffs WHERE org_id = sqlc.arg(org_id) AND id = sqlc.arg(id);

-- name: AnswerHandoff :one
-- The first answer wins.
UPDATE handoffs
SET status = 'answered', answered_by = sqlc.arg(answered_by), answer = sqlc.arg(answer),
    answered_at = now(), outcome = sqlc.arg(outcome)
WHERE org_id = sqlc.arg(org_id) AND id = sqlc.arg(id) AND status = 'open'
RETURNING *;

-- name: ListOpenHandoffsForOrg :many
SELECT id, kind, from_actor, requested_by, question, workflow_id, draft_name, created_at FROM handoffs
WHERE org_id = sqlc.arg(org_id) AND status = 'open'
ORDER BY created_at, id
LIMIT 200;
