//go:build integration

package httpapi

import (
	"fmt"
	"net/http"
	"testing"
	"time"
)

func TestStartByWorkflowIDRunsSavedVersionsAndEnforcesIsolation(t *testing.T) {
	h := newAPIHarness(t)
	pool := testPool(t)
	ctx := t.Context()

	wfID := fmt.Sprintf("wf-start-by-id-%d", time.Now().UnixNano())
	saveVersion := func(label string) string {
		t.Helper()
		res := h.call(http.MethodPost, "/v1/workflows/save", map[string]any{
			"id":         wfID,
			"name":       "Start by ID " + label,
			"dslVersion": "1.0",
			"nodes": []any{
				map[string]any{
					"id":   "step",
					"type": "transform",
					"config": map[string]any{
						"mapping": map[string]any{
							"versionLabel": label,
							"greeting":     "{{context.input.greeting}}",
						},
					},
				},
			},
			"edges": []any{},
		}, "")
		if res.status != http.StatusOK {
			t.Fatalf("save %s: %d %+v", label, res.status, res.body)
		}
		data := res.body["data"].(map[string]any)
		return data["versionId"].(string)
	}

	v1 := saveVersion("v1")
	v2 := saveVersion("v2")

	// 1. Start by workflowId only -> runs latest (v2) and binds workflow_version_id.
	latestRes := h.call(http.MethodPost, "/v1/start", map[string]any{
		"workflowId": wfID,
		"input":      map[string]any{"greeting": "hello"},
	}, "")
	if latestRes.status != http.StatusOK {
		t.Fatalf("start by workflowId: %d %+v", latestRes.status, latestRes.body)
	}
	latestRunID := extractRunID(t, latestRes)
	h.waitRun(latestRunID, "succeeded")

	var recordedVersion string
	if err := pool.QueryRow(ctx, `SELECT coalesce(workflow_version_id, '') FROM runs WHERE org_id=$1 AND id=$2`, h.org, latestRunID).Scan(&recordedVersion); err != nil {
		t.Fatal(err)
	}
	if recordedVersion != v2 {
		t.Fatalf("expected latest version %q, got %q", v2, recordedVersion)
	}

	// 2. Start by workflowId + workflow: null + pinned workflowVersionId (v1) -> runs v1.
	pinnedRes := h.call(http.MethodPost, "/v1/start", map[string]any{
		"workflow":          nil,
		"workflowId":        wfID,
		"workflowVersionId": v1,
		"input":             map[string]any{"greeting": "pinned"},
	}, "")
	if pinnedRes.status != http.StatusOK {
		t.Fatalf("start by pinned workflowVersionId: %d %+v", pinnedRes.status, pinnedRes.body)
	}
	pinnedRunID := extractRunID(t, pinnedRes)
	h.waitRun(pinnedRunID, "succeeded")

	if err := pool.QueryRow(ctx, `SELECT coalesce(workflow_version_id, '') FROM runs WHERE org_id=$1 AND id=$2`, h.org, pinnedRunID).Scan(&recordedVersion); err != nil {
		t.Fatal(err)
	}
	if recordedVersion != v1 {
		t.Fatalf("expected pinned version %q, got %q", v1, recordedVersion)
	}

	// 2b. Pinned workflowVersionId must not be silently overridden by an active rollout.
	if _, err := pool.Exec(ctx, `
		INSERT INTO workflow_rollouts (
			id, org_id, workflow_id, baseline_version_id, canary_version_id,
			traffic_percent, minimum_sample_size, minimum_success_rate_percent, status, created_by
		)
		VALUES ($1, $2, $3, $4, $5, 100, 10, 95, 'active', 'test-user')`,
		"rollout-"+wfID, h.org, wfID, v1, v2); err != nil {
		t.Fatal(err)
	}
	pinnedDuringRollout := h.call(http.MethodPost, "/v1/start", map[string]any{
		"workflowId":        wfID,
		"workflowVersionId": v1,
		"input":             map[string]any{"greeting": "pinned-during-rollout"},
	}, "")
	if pinnedDuringRollout.status != http.StatusOK {
		t.Fatalf("start pinned during rollout: %d %+v", pinnedDuringRollout.status, pinnedDuringRollout.body)
	}
	pinnedRolloutRunID := extractRunID(t, pinnedDuringRollout)
	h.waitRun(pinnedRolloutRunID, "succeeded")
	if err := pool.QueryRow(ctx, `SELECT coalesce(workflow_version_id, '') FROM runs WHERE org_id=$1 AND id=$2`, h.org, pinnedRolloutRunID).Scan(&recordedVersion); err != nil {
		t.Fatal(err)
	}
	if recordedVersion != v1 {
		t.Fatalf("active rollout overrode pinned workflowVersionId %q with %q", v1, recordedVersion)
	}

	// 3. Unknown workflowVersionId returns 404 workflow_version_not_found.
	badVer := h.call(http.MethodPost, "/v1/start", map[string]any{
		"workflowId":        wfID,
		"workflowVersionId": "nonexistent-version",
	}, "")
	if badVer.status != http.StatusNotFound {
		t.Fatalf("expected 404 for unknown version, got %d %+v", badVer.status, badVer.body)
	}

	// 4. Unknown workflowId returns 404 workflow_not_found.
	badWf := h.call(http.MethodPost, "/v1/start", map[string]any{
		"workflowId": "nonexistent-workflow",
	}, "")
	if badWf.status != http.StatusNotFound {
		t.Fatalf("expected 404 for unknown workflow, got %d %+v", badWf.status, badWf.body)
	}

	// 5. Mismatched inline workflow + workflowId returns 400 invalid_input.
	mismatch := h.call(http.MethodPost, "/v1/start", map[string]any{
		"workflowId": wfID,
		"workflow": map[string]any{
			"id":         "different-workflow-id",
			"name":       "Different",
			"dslVersion": "1.0",
			"nodes":      []any{map[string]any{"id": "n1", "type": "noop"}},
			"edges":      []any{},
		},
	}, "")
	if mismatch.status != http.StatusBadRequest {
		t.Fatalf("expected 400 for mismatched workflowId, got %d %+v", mismatch.status, mismatch.body)
	}

	// 6. Soft-deleted workflow returns 404 workflow_not_found.
	if _, err := pool.Exec(ctx, `UPDATE workflows SET deleted_at = now() WHERE org_id = $1 AND id = $2`, h.org, wfID); err != nil {
		t.Fatal(err)
	}
	deletedRes := h.call(http.MethodPost, "/v1/start", map[string]any{
		"workflowId": wfID,
	}, "")
	if deletedRes.status != http.StatusNotFound {
		t.Fatalf("expected 404 for soft-deleted workflow, got %d %+v", deletedRes.status, deletedRes.body)
	}
}
