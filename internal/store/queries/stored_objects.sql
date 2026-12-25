-- The ledger of files stored for a run or an inbound event. Its rows are the
-- delete queue: one leaves only after its object is confirmed gone.

-- A run's file belongs to the highest ancestor that still exists, because
-- parents, reruns and forks copy the key. An unknown run or a parent cycle
-- resolves no owner, which the owner check refuses.
-- name: InsertStoredObject :exec
WITH RECURSIVE up AS (
  SELECT r.id, r.parent_run_id FROM runs r
  WHERE r.org_id = sqlc.arg(org_id)::text AND r.id = sqlc.narg(run_id)::text
  UNION
  SELECT r.id, r.parent_run_id FROM runs r
  JOIN up ON r.id = up.parent_run_id
  WHERE r.org_id = sqlc.arg(org_id)::text
)
INSERT INTO stored_objects (id, org_id, root_run_id, trigger_event_id, provider, location, object_key)
VALUES (
  sqlc.arg(id), sqlc.arg(org_id)::text,
  (SELECT up.id FROM up WHERE NOT EXISTS (SELECT 1 FROM up p WHERE p.id = up.parent_run_id)),
  sqlc.narg(trigger_event_id), sqlc.arg(provider), sqlc.arg(location), sqlc.arg(object_key)
);

-- Locks only. Ownership is read by the next statement: after a lock wait this
-- one would still see the owners of its old snapshot.
-- name: LockDueStoredObjects :many
SELECT id FROM stored_objects
WHERE check_after <= now()
ORDER BY check_after, id
LIMIT sqlc.arg(batch_size)
FOR UPDATE SKIP LOCKED;

-- Every locked row moves forward. The 30 minutes of a deletable row are the
-- lease under which its object is deleted after this transaction commits.
-- name: ClaimStoredObjects :many
WITH looked AS MATERIALIZED (
  SELECT so.id,
    CASE WHEN so.root_run_id IS NOT NULL
      THEN EXISTS (SELECT 1 FROM runs r WHERE r.id = so.root_run_id AND r.org_id = so.org_id)
      ELSE EXISTS (SELECT 1 FROM trigger_events te WHERE te.id = so.trigger_event_id AND te.org_id = so.org_id)
    END AS owned,
    -- What can outlive the owner: a validation replay of the event, and a child
    -- of a run that something other than the purge removed.
    CASE WHEN so.root_run_id IS NOT NULL
      THEN EXISTS (SELECT 1 FROM runs child WHERE child.parent_run_id = so.root_run_id)
      ELSE EXISTS (
        SELECT 1 FROM runs replay
        WHERE replay.org_id = so.org_id AND replay.replay_mode = 'validation'
          -- The index holds the first 200 characters, more than any event id has.
          AND left((replay.input_json -> 'input') ->> 'sourceTriggerEventId', 200) = left(so.trigger_event_id, 200))
    END AS held,
    (so.provider = sqlc.arg(provider)::text AND so.location = sqlc.arg(location)::text) AS reachable
  FROM stored_objects so
  WHERE so.id = ANY(sqlc.arg(ids)::text[])
)
UPDATE stored_objects so
SET check_after = now() + CASE
  WHEN looked.owned THEN interval '7 days'
  WHEN looked.held OR NOT looked.reachable THEN interval '1 day'
  ELSE interval '30 minutes' END
FROM looked
WHERE so.id = looked.id
RETURNING so.id, so.org_id, so.root_run_id, so.object_key,
  so.location, (NOT looked.owned AND NOT looked.held)::boolean AS orphaned,
  looked.reachable::boolean AS reachable;

-- name: DeleteStoredObjects :exec
DELETE FROM stored_objects WHERE id = ANY(sqlc.arg(ids)::text[]);
