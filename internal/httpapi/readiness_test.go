package httpapi

import (
	"encoding/json"
	"net/http"
	"strings"
	"testing"
)

func TestReadinessPreviewRejectsReminderIntervalBelowFloor(t *testing.T) {
	server := &V1Server{}
	readiness := func(r *http.Request) opResult { return server.readinessCore(r, v1Request{}) }
	data := postToCore(t, readiness, "/v1/workflows/readiness",
		`{"workflow":{"nodes":[{"id":"gate","type":"approval","config":{"nudgeEveryMs":5000}}],"edges":[]}}`)
	raw, _ := json.Marshal(data)
	if !strings.Contains(string(raw), "invalid_workflow_approval_nudge_interval_too_short") {
		t.Fatalf("readiness must preview the save-time floor: %s", raw)
	}
}
