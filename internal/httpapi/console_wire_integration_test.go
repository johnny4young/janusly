//go:build integration

package httpapi

import (
	"encoding/json"
	"fmt"
	"os"
	"reflect"
	"sort"
	"strings"
	"testing"
	"time"
)

// normalizeWire replaces what differs per run: the organization and the times.
func normalizeWire(value any, org string) any {
	switch typed := value.(type) {
	case map[string]any:
		for key, item := range typed {
			typed[key] = normalizeWire(item, org)
		}
		// BuildHeatmap returns cells in map order.
		if cells, ok := typed["cells"].([]any); ok {
			slot := func(i int) float64 {
				cell := cells[i].(map[string]any)
				return cell["dayOfWeek"].(float64)*24 + cell["hour"].(float64)
			}
			sort.Slice(cells, func(i, j int) bool { return slot(i) < slot(j) })
		}
	case []any:
		for i, item := range typed {
			typed[i] = normalizeWire(item, org)
		}
	case string:
		if _, err := time.Parse(time.RFC3339, typed); err == nil {
			return "TIME"
		}
		return strings.ReplaceAll(typed, org, "ORG")
	}
	return value
}

func TestConsoleWireMatchesFixture(t *testing.T) {
	h := newAPIHarnessWithoutWorkers(t)
	// The console tests render this file, so both sides fail when an answer changes.
	raw, err := os.ReadFile("testdata/console-wire.json")
	if err != nil {
		t.Fatal(err)
	}
	var fixture map[string]map[string]any
	if err := json.Unmarshal(raw, &fixture); err != nil {
		t.Fatal(err)
	}
	workflowID := h.org + "-wf"
	expect := func(state, org string) {
		t.Helper()
		for name, path := range map[string]string{
			"directories": "/org/scim/directories",
			"groups":      "/org/scim/groups?limit=200",
			"mappings":    "/org/scim/group-role-mappings",
			"schedule":    "/workflows/" + workflowID + "/schedule-history",
		} {
			res := h.call("GET", path, nil, org)
			got, want := normalizeWire(res.body, org), normalizeWire(fixture[state][name], "ORG")
			if res.status != 200 || !reflect.DeepEqual(got, want) {
				gotJSON, _ := json.Marshal(got)
				wantJSON, _ := json.Marshal(want)
				t.Errorf("%s %s: status %d\n got %s\nwant %s", state, name, res.status, gotJSON, wantJSON)
			}
		}
	}
	expect("empty", h.org)

	pool := testPool(t)
	exec := func(statement string, args ...any) {
		t.Helper()
		if _, err := pool.Exec(t.Context(), statement, args...); err != nil {
			t.Fatalf("seed: %v", err)
		}
	}
	exec(`INSERT INTO scim_directories (id, org_id, provider_directory_id, directory_type, default_role)
		VALUES ($1 || '-dir', $1, $1 || '-directory', 'okta_scim', 'editor')`, h.org)
	exec(`INSERT INTO scim_group_state (id, org_id, scim_directory_id, provider_group_id, name) VALUES
		($1 || '-g1', $1, $1 || '-dir', $1 || '-dg1', 'Engineering'), ($1 || '-g2', $1, $1 || '-dir', $1 || '-dg2', 'Sales')`, h.org)
	exec(`INSERT INTO scim_group_role_mappings (id, org_id, scim_directory_id, provider_group_id, role, created_by)
		VALUES ($1 || '-m1', $1, $1 || '-dir', $1 || '-dg1', 'editor', 'api-tester')`, h.org)
	exec(`INSERT INTO workflows (id, org_id, name) VALUES ($2, $1, 'Nightly')`, h.org, workflowID)
	exec(`INSERT INTO schedule_entries (id, org_id, workflow_id, workflow_version_id, node_id, cron_expression, enabled) VALUES
		($1 || '-s1', $1, $2, 'v', 'cron-daily', '0 9 * * *', true), ($1 || '-s2', $1, $2, 'v', 'cron-paused', '0 12 * * 1', false)`,
		h.org, workflowID)

	// A finished UTC week, so each fire keeps its weekday and hour.
	today := time.Now().UTC().Truncate(24 * time.Hour)
	sunday := today.AddDate(0, 0, -int(today.Weekday())-14)
	run := 0
	for _, slot := range []struct {
		day, hour int
		statuses  []string
	}{
		{1, 9, []string{"succeeded", "succeeded", "succeeded", "succeeded"}},
		{2, 8, []string{"succeeded", "succeeded", "failed"}},
		{3, 2, []string{"failed", "failed", "failed"}},
		{4, 14, []string{"timed_out", "running"}},
		{5, 20, []string{"succeeded", "created"}},
		{6, 6, []string{"waiting"}},
	} {
		for _, status := range slot.statuses {
			run++
			exec(`INSERT INTO runs (id, org_id, workflow_version_id, workflow_id, status, input_json, trigger_kind, created_at)
				VALUES ($1, $2, 'v', $3, $4, '{}', 'schedule', $5)`, fmt.Sprintf("%s-run-%d", h.org, run), h.org, workflowID, status,
				sunday.AddDate(0, 0, slot.day).Add(time.Duration(slot.hour)*time.Hour+time.Duration(run)*time.Minute))
		}
	}
	expect("populated", h.org)
	expect("empty", h.org+"-other")

	exec(`UPDATE workflows SET status = 'paused_manual' WHERE id = $1`, workflowID)
	if paused := h.call("GET", "/workflows/"+workflowID+"/schedule-history", nil, "").body; paused["workflowStatus"] != "paused_manual" {
		t.Fatalf("paused workflow: workflowStatus=%v", paused["workflowStatus"])
	}

	// 198 more groups fill the page exactly; one more is left out, but its mapping keeps its name.
	addGroups := func(from, to int) {
		exec(`INSERT INTO scim_group_state (id, org_id, scim_directory_id, provider_group_id, name)
			SELECT $1 || '-z' || n, $1, $1 || '-dir', $1 || '-dz' || n, 'Z ' || lpad(n::text, 3, '0') FROM generate_series($2::int, $3::int) n`, h.org, from, to)
	}
	addGroups(1, 198)
	page := h.call("GET", "/org/scim/groups?limit=200", nil, "").body
	if len(page["groups"].([]any)) != 200 || page["capped"] != false {
		t.Fatalf("full page: groups=%d capped=%v", len(page["groups"].([]any)), page["capped"])
	}
	addGroups(199, 199)
	exec(`UPDATE scim_group_role_mappings SET provider_group_id = $1 || '-dz199' WHERE org_id = $1`, h.org)
	page = h.call("GET", "/org/scim/groups?limit=200", nil, "").body
	mapping := h.call("GET", "/org/scim/group-role-mappings", nil, "").body["mappings"].([]any)[0].(map[string]any)
	if len(page["groups"].([]any)) != 200 || page["capped"] != true || mapping["groupName"] != "Z 199" {
		t.Fatalf("cut page: groups=%d capped=%v mapping name=%v", len(page["groups"].([]any)), page["capped"], mapping["groupName"])
	}

	exec(`INSERT INTO runs (id, org_id, workflow_version_id, workflow_id, status, input_json, trigger_kind, created_at)
		SELECT $1 || '-cap-' || n, $1, 'v', $1 || '-capped', 'succeeded', '{}', 'schedule', now() - n * interval '1 minute'
		FROM generate_series(1, 5001) n`, h.org)
	capped := h.call("GET", "/workflows/"+h.org+"-capped/schedule-history", nil, "").body
	if capped["capped"] != true || capped["rowCap"] != 5000.0 || capped["totalFires"] != 5000.0 {
		t.Fatalf("capped history: capped=%v rowCap=%v totalFires=%v", capped["capped"], capped["rowCap"], capped["totalFires"])
	}
}
