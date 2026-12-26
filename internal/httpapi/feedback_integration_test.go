//go:build integration

package httpapi

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/jackc/pgx/v5"
)

func seedFeedbackDeadLetter(t *testing.T, orgID, workflowID, suffix string, saved bool) string {
	t.Helper()
	pool := testPool(t)
	ctx := t.Context()
	runID := "run-feedback-" + suffix
	deadLetterID := "dlq-feedback-" + suffix
	workflowJSON := `{}`
	if saved {
		workflowJSON = fmt.Sprintf(`{"id":%q}`, workflowID)
	}
	if _, err := pool.Exec(ctx, `INSERT INTO runs
		(id, org_id, workflow_version_id, status, input_json)
		VALUES ($1, $2, $3, 'failed', '{}')`, runID, orgID, workflowID); err != nil {
		t.Fatalf("seed feedback run: %v", err)
	}
	if _, err := pool.Exec(ctx, `INSERT INTO dead_letters
		(id, org_id, run_id, node_id, workflow_json, node_json, error_json)
		VALUES ($1, $2, $3, 'request', $4::jsonb,
		        '{"type":"http","config":{"tool":"http.request"}}',
		        '{"message":"HTTP 401 with Bearer sk-aaaaaaaaaaaaaaaaaaaaaaaa"}')`,
		deadLetterID, orgID, runID, workflowJSON); err != nil {
		t.Fatalf("seed feedback DLQ: %v", err)
	}
	return deadLetterID
}

func requireFeedbackError(t *testing.T, res apiResponse, status int, code string) {
	t.Helper()
	if res.status != status || res.body["code"] != code {
		t.Fatalf("feedback error: status=%d body=%+v want=%d/%s", res.status, res.body, status, code)
	}
}

func TestRecoveryFeedbackDerivesSavedWorkflowAndRecordsDurableProjection(t *testing.T) {
	t.Setenv("JANUSLY_MEMORY_ENABLED", "false")
	h := newAPIHarness(t)
	pool := testPool(t)
	ctx := t.Context()
	suffix := fmt.Sprint(time.Now().UnixNano())
	workflowID := "wf-feedback-" + suffix
	deadLetterID := seedFeedbackDeadLetter(t, h.org, workflowID, suffix, true)

	var memoryUsageBefore int
	_ = pool.QueryRow(ctx, `SELECT count(*) FROM usage_events
		WHERE org_id = $1 AND metric = 'memory.commit'`, h.org).Scan(&memoryUsageBefore)
	secretComment := "operator pasted sk-" + strings.Repeat("a", 24)
	hostile := h.call("POST", "/recovery/feedback", map[string]any{
		"deadLetterId":   deadLetterID,
		"workflowId":     "wf-client-must-not-control",
		"suggestionMode": "ai",
		"approachLabel":  "add_retry",
		"accepted":       true,
	}, "")
	if hostile.status != http.StatusBadRequest {
		t.Fatalf("unknown workflowId must be refused, got %d %+v", hostile.status, hostile.body)
	}

	res := h.call("POST", "/recovery/feedback", map[string]any{
		"deadLetterId":   deadLetterID,
		"suggestionMode": "ai",
		"approachLabel":  "add_retry",
		"accepted":       true,
		"comment":        secretComment,
		"rationale":      "Retrying the bounded upstream call is safe.",
		"evalConsent":    true,
		"rawConfidence":  87,
	}, "")
	if res.status != 200 || res.body["ok"] != true {
		t.Fatalf("record feedback: %d %+v", res.status, res.body)
	}

	var storedWorkflow, mode, approach, comment string
	var accepted, evalConsent bool
	var rawConfidence int
	if err := pool.QueryRow(ctx, `SELECT workflow_id, suggestion_mode, approach_label,
		accepted, raw_confidence, comment, eval_consent
		FROM recovery_feedback WHERE org_id = $1 AND dead_letter_id = $2
		ORDER BY created_at DESC LIMIT 1`, h.org, deadLetterID).Scan(
		&storedWorkflow, &mode, &approach, &accepted, &rawConfidence, &comment, &evalConsent,
	); err != nil {
		t.Fatalf("read feedback row: %v", err)
	}
	if storedWorkflow != workflowID || mode != "ai" || approach != "add_retry" ||
		!accepted || rawConfidence != 87 || !evalConsent {
		t.Fatalf("feedback row mismatch: workflow=%s mode=%s approach=%s accepted=%v confidence=%d consent=%v",
			storedWorkflow, mode, approach, accepted, rawConfidence, evalConsent)
	}
	if strings.Contains(comment, "sk-") || !strings.Contains(comment, "[redacted]") {
		t.Fatalf("comment secret must be scrubbed before persistence: %q", comment)
	}

	var feedbackSeen, acceptedSeen time.Time
	if err := pool.QueryRow(ctx, `SELECT feedback_last_seen, accepted_fix_last_seen
		FROM recovery_feedback_health
		WHERE org_id = $1 AND workflow_id = $2 AND approach_label = 'add_retry'`,
		h.org, workflowID).Scan(&feedbackSeen, &acceptedSeen); err != nil {
		t.Fatalf("read feedback-health projection: %v", err)
	}
	if feedbackSeen.IsZero() || acceptedSeen.IsZero() {
		t.Fatalf("accepted feedback must set both freshness clocks: feedback=%s accepted=%s",
			feedbackSeen, acceptedSeen)
	}

	var targetType, targetID string
	var metadataJSON []byte
	if err := pool.QueryRow(ctx, `SELECT target_type, target_id, metadata
		FROM audit_logs WHERE org_id = $1 AND action = 'recovery.feedback' AND target_id = $2
		ORDER BY created_at DESC, id DESC LIMIT 1`, h.org, deadLetterID).Scan(
		&targetType, &targetID, &metadataJSON,
	); err != nil {
		t.Fatalf("read feedback audit: %v", err)
	}
	var metadata map[string]any
	_ = json.Unmarshal(metadataJSON, &metadata)
	if targetType != "dead_letter" || targetID != deadLetterID || metadata["suggestionMode"] != "ai" ||
		metadata["approachLabel"] != "add_retry" || metadata["accepted"] != true ||
		metadata["evalConsent"] != true {
		t.Fatalf("feedback audit mismatch: target=%s/%s metadata=%+v", targetType, targetID, metadata)
	}

	// A later rejection advances feedback freshness without erasing the
	// last accepted-fix clock.
	time.Sleep(time.Millisecond)
	res = h.call("POST", "/recovery/feedback", map[string]any{
		"deadLetterId": deadLetterID, "suggestionMode": "fallback",
		"approachLabel": "add_retry", "accepted": false,
	}, "")
	if res.status != 200 {
		t.Fatalf("record rejection: %d %+v", res.status, res.body)
	}
	var feedbackSeenAfter, acceptedSeenAfter time.Time
	_ = pool.QueryRow(ctx, `SELECT feedback_last_seen, accepted_fix_last_seen
		FROM recovery_feedback_health
		WHERE org_id = $1 AND workflow_id = $2 AND approach_label = 'add_retry'`,
		h.org, workflowID).Scan(&feedbackSeenAfter, &acceptedSeenAfter)
	if feedbackSeenAfter.Before(feedbackSeen) || !acceptedSeenAfter.Equal(acceptedSeen) {
		t.Fatalf("freshness clocks regressed: before=%s/%s after=%s/%s",
			feedbackSeen, acceptedSeen, feedbackSeenAfter, acceptedSeenAfter)
	}

	var memoryUsageAfter int
	_ = pool.QueryRow(ctx, `SELECT count(*) FROM usage_events
		WHERE org_id = $1 AND metric = 'memory.commit'`, h.org).Scan(&memoryUsageAfter)
	if memoryUsageAfter != memoryUsageBefore {
		t.Fatalf("memory-disabled feedback must have zero memory side effects: before=%d after=%d",
			memoryUsageBefore, memoryUsageAfter)
	}
}

func TestRecoveryFeedbackRejectsInvalidOrUntrustedInputs(t *testing.T) {
	t.Setenv("JANUSLY_MEMORY_ENABLED", "false")
	h := newAPIHarness(t)
	suffix := fmt.Sprint(time.Now().UnixNano())
	workflowID := "wf-feedback-validation-" + suffix
	deadLetterID := seedFeedbackDeadLetter(t, h.org, workflowID, suffix, true)
	valid := map[string]any{
		"deadLetterId": deadLetterID, "suggestionMode": "ai",
		"approachLabel": "other", "accepted": true,
	}

	cases := []struct {
		name string
		edit func(map[string]any)
	}{
		{name: "missing dead letter", edit: func(body map[string]any) { delete(body, "deadLetterId") }},
		{name: "long dead letter", edit: func(body map[string]any) { body["deadLetterId"] = strings.Repeat("x", 257) }},
		{name: "missing mode", edit: func(body map[string]any) { delete(body, "suggestionMode") }},
		{name: "unknown mode", edit: func(body map[string]any) { body["suggestionMode"] = "telepathy" }},
		{name: "unknown approach", edit: func(body map[string]any) { body["approachLabel"] = "guess" }},
		{name: "missing accepted", edit: func(body map[string]any) { delete(body, "accepted") }},
		{name: "null accepted", edit: func(body map[string]any) { body["accepted"] = nil }},
		{name: "long comment", edit: func(body map[string]any) { body["comment"] = strings.Repeat("x", 2001) }},
		{name: "null comment", edit: func(body map[string]any) { body["comment"] = nil }},
		{name: "long rationale", edit: func(body map[string]any) { body["rationale"] = strings.Repeat("x", 2001) }},
		{name: "null consent", edit: func(body map[string]any) { body["evalConsent"] = nil }},
		{name: "fractional confidence", edit: func(body map[string]any) { body["rawConfidence"] = 12.5 }},
		{name: "high confidence", edit: func(body map[string]any) { body["rawConfidence"] = 101 }},
		{name: "null confidence", edit: func(body map[string]any) { body["rawConfidence"] = nil }},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			body := make(map[string]any, len(valid)+1)
			for key, value := range valid {
				body[key] = value
			}
			tc.edit(body)
			requireFeedbackError(t, h.call("POST", "/recovery/feedback", body, ""),
				400, "recovery_invalid_feedback_body")
		})
	}

	requireFeedbackError(t, h.call("POST", "/recovery/feedback", map[string]any{
		"deadLetterId": "missing", "suggestionMode": "ai",
		"approachLabel": "other", "accepted": true,
	}, ""), 404, "dlq_not_found")
	requireFeedbackError(t, h.call("POST", "/recovery/feedback", valid, "other-org-"+suffix),
		404, "dlq_not_found")

	adhocID := seedFeedbackDeadLetter(t, h.org, "adhoc", suffix+"-adhoc", false)
	requireFeedbackError(t, h.call("POST", "/recovery/feedback", map[string]any{
		"deadLetterId": adhocID, "suggestionMode": "playbook",
		"approachLabel": "other", "accepted": true,
	}, ""), 422, "recovery_feedback_saved_only")
}

func TestAcceptedRecoveryFeedbackSchedulesConsentedMemory(t *testing.T) {
	var embeddingCalls atomic.Int32
	embedding := make([]float64, 1024)
	embedding[0] = 1
	embeddingServer := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/api/embeddings" {
			http.NotFound(w, r)
			return
		}
		embeddingCalls.Add(1)
		w.Header().Set("content-type", "application/json")
		_ = json.NewEncoder(w).Encode(map[string]any{"embedding": embedding})
	}))
	defer embeddingServer.Close()
	t.Setenv("JANUSLY_MEMORY_ENABLED", "true")
	t.Setenv("OLLAMA_BASE_URL", embeddingServer.URL)

	h := newAPIHarness(t)
	pool := testPool(t)
	ctx := t.Context()
	suffix := fmt.Sprint(time.Now().UnixNano())
	workflowID := "wf-feedback-memory-" + suffix
	deadLetterID := seedFeedbackDeadLetter(t, h.org, workflowID, suffix, true)
	if _, err := pool.Exec(ctx, `INSERT INTO org_configs
		(id, org_id, key, value_json, category, description, value_type)
		VALUES
		($1, $2, 'memory.enabled', 'true', 'memory', 'test', 'boolean'),
		($3, $2, 'memory.allowedKinds', to_jsonb($4::text), 'memory', 'test', 'string')`,
		"cfg-memory-on-"+suffix, h.org, "cfg-memory-kinds-"+suffix,
		"recovery_rationale,patch_rationale"); err != nil {
		t.Fatalf("enable memory: %v", err)
	}

	res := h.call("POST", "/recovery/feedback", map[string]any{
		"deadLetterId": deadLetterID, "suggestionMode": "ai",
		"approachLabel": "add_retry", "accepted": true,
		"comment":   "works with sk-" + strings.Repeat("a", 24),
		"rationale": "Bearer " + strings.Repeat("b", 20) + " should never persist",
	}, "")
	if res.status != 200 {
		t.Fatalf("accepted feedback: %d %+v", res.status, res.body)
	}

	deadline := time.Now().Add(5 * time.Second)
	for {
		var count int
		_ = pool.QueryRow(ctx, `SELECT count(*) FROM memory_entries
			WHERE org_id = $1 AND workflow_id = $2 AND run_id IS NOT NULL`,
			h.org, workflowID).Scan(&count)
		if count == 2 {
			break
		}
		if time.Now().After(deadline) {
			t.Fatalf("background memory commits did not converge: count=%d calls=%d",
				count, embeddingCalls.Load())
		}
		time.Sleep(20 * time.Millisecond)
	}
	if embeddingCalls.Load() != 2 {
		t.Fatalf("one embedding per consented memory kind: %d", embeddingCalls.Load())
	}

	rows, err := pool.Query(ctx, `SELECT kind, content, metadata FROM memory_entries
		WHERE org_id = $1 AND workflow_id = $2 ORDER BY kind`, h.org, workflowID)
	if err != nil {
		t.Fatalf("read memories: %v", err)
	}
	defer rows.Close()
	seen := map[string]bool{}
	for rows.Next() {
		var kind, content string
		var metadata []byte
		if err := rows.Scan(&kind, &content, &metadata); err != nil {
			t.Fatalf("scan memory: %v", err)
		}
		if strings.Contains(content, "sk-") || strings.Contains(content, "Bearer ") ||
			!strings.Contains(content, "[redacted]") {
			t.Fatalf("memory content was not scrubbed: kind=%s content=%q", kind, content)
		}
		var projected map[string]any
		_ = json.Unmarshal(metadata, &projected)
		if projected["deadLetterId"] != deadLetterID || projected["approachLabel"] != "add_retry" {
			t.Fatalf("memory metadata: kind=%s metadata=%+v", kind, projected)
		}
		seen[kind] = true
	}
	if !seen["recovery_rationale"] || !seen["patch_rationale"] {
		t.Fatalf("both accepted-feedback memories required: %+v", seen)
	}
}

func TestFeedbackMemorySaturationKeepsPrimaryFeedbackAccepted(t *testing.T) {
	var embeddingCalls atomic.Int32
	started := make(chan struct{})
	release := make(chan struct{})
	var startedOnce sync.Once
	var releaseOnce sync.Once
	defer releaseOnce.Do(func() { close(release) })
	embedding := make([]float64, 1024)
	embedding[0] = 1
	embeddingServer := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/api/embeddings" {
			http.NotFound(w, r)
			return
		}
		embeddingCalls.Add(1)
		startedOnce.Do(func() { close(started) })
		select {
		case <-release:
			w.Header().Set("content-type", "application/json")
			_ = json.NewEncoder(w).Encode(map[string]any{"embedding": embedding})
		case <-r.Context().Done():
		}
	}))
	defer embeddingServer.Close()
	t.Setenv("JANUSLY_MEMORY_ENABLED", "true")
	t.Setenv("OLLAMA_BASE_URL", embeddingServer.URL)

	options := defaultV1ServerOptionsForTest()
	options.FeedbackMemoryWorkers = 1
	options.FeedbackMemoryQueueCapacity = 1
	options.FeedbackMemoryTaskTimeout = 30 * time.Second
	options.Logger = quietTestLogger()
	h := newAPIHarnessWithOptions(t, true, options)
	pool := testPool(t)
	ctx := t.Context()
	suffix := fmt.Sprint(time.Now().UnixNano())
	if _, err := pool.Exec(ctx, `INSERT INTO org_configs
		(id, org_id, key, value_json, category, description, value_type)
		VALUES
		($1, $2, 'memory.enabled', 'true', 'memory', 'test', 'boolean'),
		($3, $2, 'memory.allowedKinds', to_jsonb('recovery_rationale'::text), 'memory', 'test', 'string')`,
		"cfg-memory-saturation-on-"+suffix, h.org, "cfg-memory-saturation-kinds-"+suffix); err != nil {
		t.Fatalf("enable memory: %v", err)
	}

	workflowPrefix := "wf-feedback-saturation-" + suffix + "-"
	deadLetters := make([]string, 3)
	for index := range deadLetters {
		deadLetters[index] = seedFeedbackDeadLetter(t, h.org, workflowPrefix+fmt.Sprint(index),
			suffix+"-"+fmt.Sprint(index), true)
	}
	first := h.call("POST", "/recovery/feedback", map[string]any{
		"deadLetterId": deadLetters[0], "suggestionMode": "ai",
		"approachLabel": "add_retry", "accepted": true,
	}, "")
	if first.status != http.StatusOK {
		t.Fatalf("first feedback: %d %+v", first.status, first.body)
	}
	select {
	case <-started:
	case <-time.After(5 * time.Second):
		t.Fatal("first feedback memory task did not start")
	}
	for index := 1; index < 3; index++ {
		response := h.call("POST", "/recovery/feedback", map[string]any{
			"deadLetterId": deadLetters[index], "suggestionMode": "ai",
			"approachLabel": "add_retry", "accepted": true,
		}, "")
		if response.status != http.StatusOK || response.body["ok"] != true {
			t.Fatalf("feedback %d must survive optional-memory saturation: %d %+v",
				index, response.status, response.body)
		}
	}
	var feedbackRows int
	if err := pool.QueryRow(ctx, `SELECT count(*) FROM recovery_feedback
		WHERE org_id = $1 AND workflow_id LIKE $2`, h.org, workflowPrefix+"%").Scan(&feedbackRows); err != nil {
		t.Fatalf("count durable feedback: %v", err)
	}
	if feedbackRows != 3 {
		t.Fatalf("primary feedback was lost under saturation: %d", feedbackRows)
	}

	releaseOnce.Do(func() { close(release) })
	deadline := time.Now().Add(5 * time.Second)
	for {
		var memoryRows int
		_ = pool.QueryRow(ctx, `SELECT count(*) FROM memory_entries
			WHERE org_id = $1 AND workflow_id LIKE $2`, h.org, workflowPrefix+"%").Scan(&memoryRows)
		if memoryRows == 2 && embeddingCalls.Load() == 2 {
			break
		}
		if time.Now().After(deadline) {
			t.Fatalf("bounded optional memory did not converge: rows=%d calls=%d",
				memoryRows, embeddingCalls.Load())
		}
		time.Sleep(20 * time.Millisecond)
	}
}

// A client that leaves early must not cost the decision its memory: a retry
// finds the stored row and skips it. Shutdown waits for that work.
func TestFeedbackOutlivesItsClient(t *testing.T) {
	embedding := make([]float64, 1024)
	embedding[0] = 1
	embeddingServer := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		_ = json.NewEncoder(w).Encode(map[string]any{"embedding": embedding})
	}))
	defer embeddingServer.Close()
	t.Setenv("JANUSLY_MEMORY_ENABLED", "true")
	t.Setenv("OLLAMA_BASE_URL", embeddingServer.URL)
	pool := testPool(t)
	ctx := t.Context()
	// Each lock holds the request at one step: storing the decision, then its audit.
	for _, table := range []string{"recovery_feedback_health", "audit_logs"} {
		t.Run(table, func(t *testing.T) {
			h := newAPIHarnessWithoutWorkers(t)
			suffix := fmt.Sprint(time.Now().UnixNano())
			workflowID := "wf-feedback-left-" + suffix
			deadLetterID := seedFeedbackDeadLetter(t, h.org, workflowID, suffix, true)
			if _, err := pool.Exec(ctx, `INSERT INTO org_configs
				(id, org_id, key, value_json, category, description, value_type)
				VALUES
				($1, $2, 'memory.enabled', 'true', 'memory', 'test', 'boolean'),
				($3, $2, 'memory.allowedKinds', to_jsonb('recovery_rationale'::text), 'memory', 'test', 'string')`,
				"cfg-left-on-"+suffix, h.org, "cfg-left-kinds-"+suffix); err != nil {
				t.Fatal(err)
			}
			lock, err := pool.Begin(ctx)
			if err != nil {
				t.Fatal(err)
			}
			defer func() { _ = lock.Rollback(context.WithoutCancel(ctx)) }()
			if _, err := lock.Exec(ctx, "LOCK TABLE "+table+" IN SHARE MODE"); err != nil {
				t.Fatal(err)
			}
			clientCtx, leave := context.WithCancel(ctx)
			defer leave()
			req, _ := http.NewRequestWithContext(clientCtx, http.MethodPost, h.server.URL+"/recovery/feedback", strings.NewReader(
				`{"deadLetterId":"`+deadLetterID+`","suggestionMode":"ai","approachLabel":"add_retry","accepted":true}`))
			req.Header.Set("content-type", "application/json")
			req.Header.Set("x-org-id", h.org)
			req.Header.Set("x-user-id", "api-tester")
			left := make(chan error, 1)
			go func() {
				res, err := http.DefaultClient.Do(req)
				if err == nil {
					_ = res.Body.Close()
				}
				left <- err
			}()
			waiting := false
			for deadline := time.Now().Add(4 * time.Second); !waiting && time.Now().Before(deadline); time.Sleep(10 * time.Millisecond) {
				if err := pool.QueryRow(ctx, `SELECT EXISTS (SELECT 1 FROM pg_locks WHERE NOT granted AND relation = $1::regclass)`,
					table).Scan(&waiting); err != nil {
					t.Fatal(err)
				}
			}
			if !waiting {
				t.Fatal("the request never reached the locked table")
			}
			leave()
			if err := <-left; err == nil {
				t.Fatal("the client must lose the response")
			}
			stopped := make(chan error, 1)
			go func() { stopped <- h.server.Config.Shutdown(ctx) }()
			select {
			case err := <-stopped:
				t.Errorf("shutdown did not wait for the stored decision: %v", err)
			case <-time.After(300 * time.Millisecond):
				defer func() {
					if err := <-stopped; err != nil {
						t.Errorf("shutdown: %v", err)
					}
				}()
			}
			if err := lock.Rollback(ctx); err != nil {
				t.Fatal(err)
			}
			var decisions, audits, memories int
			for deadline := time.Now().Add(5 * time.Second); memories == 0 && time.Now().Before(deadline); time.Sleep(20 * time.Millisecond) {
				if err := pool.QueryRow(ctx, `SELECT
					(SELECT count(*) FROM recovery_feedback WHERE dead_letter_id = $1),
					(SELECT count(*) FROM audit_logs WHERE target_id = $1 AND action = 'recovery.feedback'),
					(SELECT count(*) FROM memory_entries WHERE workflow_id = $2)`,
					deadLetterID, workflowID).Scan(&decisions, &audits, &memories); err != nil {
					t.Fatal(err)
				}
			}
			if decisions != 1 || audits != 1 || memories != 1 {
				t.Fatalf("decisions=%d audits=%d memories=%d, want one of each", decisions, audits, memories)
			}
		})
	}
}

// A slow step must not spend the time of the next one: a retry finds the stored
// row, so a memory skipped here never comes back.
func TestSlowFeedbackKeepsItsAuditAndMemory(t *testing.T) {
	embedding := make([]float64, 1024)
	embedding[0] = 1
	embeddingServer := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		_ = json.NewEncoder(w).Encode(map[string]any{"embedding": embedding})
	}))
	defer embeddingServer.Close()
	t.Setenv("JANUSLY_MEMORY_ENABLED", "true")
	t.Setenv("OLLAMA_BASE_URL", embeddingServer.URL)
	pool := testPool(t)
	ctx := t.Context()
	for name, tc := range map[string]struct {
		storeHeld, auditHeld time.Duration
		audits               int
	}{
		"slow store and audit": {4 * time.Second, 5500 * time.Millisecond, 1},
		"audit never answers":  {0, 20 * time.Second, 0},
	} {
		t.Run(name, func(t *testing.T) {
			h := newAPIHarnessWithoutWorkers(t)
			suffix := fmt.Sprint(time.Now().UnixNano())
			workflowID := "wf-feedback-slow-" + suffix
			deadLetterID := seedFeedbackDeadLetter(t, h.org, workflowID, suffix, true)
			if _, err := pool.Exec(ctx, `INSERT INTO org_configs
				(id, org_id, key, value_json, category, description, value_type)
				VALUES
				($1, $2, 'memory.enabled', 'true', 'memory', 'test', 'boolean'),
				($3, $2, 'memory.allowedKinds', to_jsonb('recovery_rationale'::text), 'memory', 'test', 'string')`,
				"cfg-slow-on-"+suffix, h.org, "cfg-slow-kinds-"+suffix); err != nil {
				t.Fatal(err)
			}
			for table, held := range map[string]time.Duration{"recovery_feedback_health": tc.storeHeld, "audit_logs": tc.auditHeld} {
				if held == 0 {
					continue
				}
				lock, err := pool.Begin(ctx)
				if err != nil {
					t.Fatal(err)
				}
				if _, err := lock.Exec(ctx, "LOCK TABLE "+table+" IN SHARE MODE"); err != nil {
					t.Fatal(err)
				}
				release := sync.OnceFunc(func() { _ = lock.Rollback(context.WithoutCancel(ctx)) })
				timer := time.AfterFunc(held, release)
				defer func() { timer.Stop(); release() }()
			}
			started := time.Now()
			res := h.call("POST", "/recovery/feedback", map[string]any{
				"deadLetterId": deadLetterID, "suggestionMode": "ai", "approachLabel": "add_retry", "accepted": true,
			}, "")
			if res.status != http.StatusOK || time.Since(started) > 10*time.Second {
				t.Fatalf("feedback: %d %+v after %s", res.status, res.body, time.Since(started))
			}
			var decisions, audits, memories int
			for deadline := time.Now().Add(5 * time.Second); memories == 0 && time.Now().Before(deadline); time.Sleep(20 * time.Millisecond) {
				if err := pool.QueryRow(ctx, `SELECT
					(SELECT count(*) FROM recovery_feedback WHERE dead_letter_id = $1),
					(SELECT count(*) FROM audit_logs WHERE target_id = $1 AND action = 'recovery.feedback'),
					(SELECT count(*) FROM memory_entries WHERE workflow_id = $2)`,
					deadLetterID, workflowID).Scan(&decisions, &audits, &memories); err != nil {
					t.Fatal(err)
				}
			}
			if decisions != 1 || audits != tc.audits || memories != 1 {
				t.Fatalf("decisions=%d audits=%d memories=%d, want 1, %d and 1", decisions, audits, memories, tc.audits)
			}
		})
	}
}

// The memory check may be slow; the answer does not wait for it and the memory
// is still kept.
func TestSlowMemoryCheckKeepsTheFeedbackMemory(t *testing.T) {
	embedding := make([]float64, 1024)
	embedding[0] = 1
	embeddingServer := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		_ = json.NewEncoder(w).Encode(map[string]any{"embedding": embedding})
	}))
	defer embeddingServer.Close()
	t.Setenv("JANUSLY_MEMORY_ENABLED", "true")
	t.Setenv("OLLAMA_BASE_URL", embeddingServer.URL)
	pool := testPool(t)
	ctx := t.Context()
	h := newAPIHarnessWithoutWorkers(t)
	suffix := fmt.Sprint(time.Now().UnixNano())
	workflowID := "wf-feedback-check-" + suffix
	deadLetterID := seedFeedbackDeadLetter(t, h.org, workflowID, suffix, true)
	if _, err := pool.Exec(ctx, `INSERT INTO org_configs
		(id, org_id, key, value_json, category, description, value_type)
		VALUES
		($1, $2, 'memory.enabled', 'true', 'memory', 'test', 'boolean'),
		($3, $2, 'memory.allowedKinds', to_jsonb('recovery_rationale'::text), 'memory', 'test', 'string')`,
		"cfg-check-on-"+suffix, h.org, "cfg-check-kinds-"+suffix); err != nil {
		t.Fatal(err)
	}
	lock := func(table, mode string) func() {
		tx, err := pool.Begin(ctx)
		if err != nil {
			t.Fatal(err)
		}
		release := sync.OnceFunc(func() { _ = tx.Rollback(context.WithoutCancel(ctx)) })
		t.Cleanup(release)
		if _, err := tx.Exec(ctx, "LOCK TABLE "+table+" IN "+mode+" MODE"); err != nil {
			t.Fatal(err)
		}
		return release
	}
	// The request reads its settings first, so the store holds it until they are locked.
	storeDecision := lock("recovery_feedback_health", "SHARE")
	answered := make(chan time.Time, 1)
	go func() {
		res := h.call("POST", "/recovery/feedback", map[string]any{
			"deadLetterId": deadLetterID, "suggestionMode": "ai", "approachLabel": "add_retry", "accepted": true,
		}, "")
		if res.status != http.StatusOK {
			t.Errorf("feedback: %d %+v", res.status, res.body)
		}
		answered <- time.Now()
	}()
	waiting := false
	for deadline := time.Now().Add(4 * time.Second); !waiting && time.Now().Before(deadline); time.Sleep(10 * time.Millisecond) {
		if err := pool.QueryRow(ctx, `SELECT EXISTS (SELECT 1 FROM pg_locks WHERE NOT granted AND relation = 'recovery_feedback_health'::regclass)`).Scan(&waiting); err != nil {
			t.Fatal(err)
		}
	}
	if !waiting {
		t.Fatal("the request never reached the store")
	}
	readSettings := lock("org_configs", "ACCESS EXCLUSIVE")
	storeDecision()
	select {
	case at := <-answered:
		released := time.Now()
		readSettings()
		if at.After(released) {
			t.Errorf("the answer waited for the memory check")
		}
	case <-time.After(3 * time.Second):
		readSettings()
		t.Fatal("the answer waited for the memory check")
	}
	memories := 0
	for deadline := time.Now().Add(5 * time.Second); memories == 0 && time.Now().Before(deadline); time.Sleep(20 * time.Millisecond) {
		if err := pool.QueryRow(ctx, `SELECT count(*) FROM memory_entries WHERE workflow_id = $1`, workflowID).Scan(&memories); err != nil {
			t.Fatal(err)
		}
	}
	if memories != 1 {
		t.Fatalf("memories=%d, want 1", memories)
	}
}

func TestAcceptedRecoveryFeedbackMemoryHidesNamedCredentials(t *testing.T) {
	var mu sync.Mutex
	var embedded []string
	embedding := make([]float64, 1024)
	embedding[0] = 1
	embeddingServer := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		body, _ := io.ReadAll(r.Body)
		mu.Lock()
		embedded = append(embedded, string(body))
		mu.Unlock()
		w.Header().Set("content-type", "application/json")
		_ = json.NewEncoder(w).Encode(map[string]any{"embedding": embedding})
	}))
	defer embeddingServer.Close()
	t.Setenv("JANUSLY_MEMORY_ENABLED", "true")
	t.Setenv("OLLAMA_BASE_URL", embeddingServer.URL)

	h := newAPIHarness(t)
	pool := testPool(t)
	ctx := t.Context()
	suffix := fmt.Sprint(time.Now().UnixNano())
	workflowID := "wf-feedback-scrub-" + suffix
	if _, err := pool.Exec(ctx, `INSERT INTO org_configs
		(id, org_id, key, value_json, category, description, value_type)
		VALUES
		($1, $2, 'memory.enabled', 'true', 'memory', 'test', 'boolean'),
		($3, $2, 'memory.allowedKinds', to_jsonb($4::text), 'memory', 'test', 'string')`,
		"cfg-scrub-on-"+suffix, h.org, "cfg-scrub-kinds-"+suffix,
		"recovery_rationale,patch_rationale"); err != nil {
		t.Fatalf("enable memory: %v", err)
	}

	for index, failure := range []struct{ message, comment string }{
		{"login rejected for password=dummy-signature-value", "set api_key=dummy-comment-value"},
		// The signature is cut inside the password, before the closing "@". The
		// credential name in the comment has the shape of a bearer token.
		{"the receiver rejected the signed delivery at https://deploy:dummy-userinfo-value-that-runs-long@example.test/hook",
			"header Bearer production_access_token=dummy-header-value"},
	} {
		deadLetterID := seedFeedbackDeadLetter(t, h.org, workflowID, fmt.Sprintf("%s-%d", suffix, index), true)
		errorJSON, _ := json.Marshal(map[string]any{"message": failure.message})
		if _, err := pool.Exec(ctx, `UPDATE dead_letters SET error_json = $2::jsonb WHERE id = $1`,
			deadLetterID, string(errorJSON)); err != nil {
			t.Fatalf("set feedback error: %v", err)
		}
		res := h.call("POST", "/recovery/feedback", map[string]any{
			"deadLetterId": deadLetterID, "suggestionMode": "ai",
			"approachLabel": "add_retry", "accepted": true,
			"comment":   failure.comment,
			"rationale": "post to https://example.test/hook?token=dummy-rationale-value",
		}, "")
		if res.status != http.StatusOK {
			t.Fatalf("accepted feedback: %d %+v", res.status, res.body)
		}
	}

	var contents []string
	deadline := time.Now().Add(5 * time.Second)
	for len(contents) < 4 {
		if time.Now().After(deadline) {
			t.Fatalf("background memory commits did not converge: %q", contents)
		}
		time.Sleep(20 * time.Millisecond)
		rows, err := pool.Query(ctx, `SELECT content FROM memory_entries
			WHERE org_id = $1 AND workflow_id = $2`, h.org, workflowID)
		if err != nil {
			t.Fatalf("read memories: %v", err)
		}
		if contents, err = pgx.CollectRows(rows, pgx.RowTo[string]); err != nil {
			t.Fatalf("scan memories: %v", err)
		}
	}
	mu.Lock()
	defer mu.Unlock()
	for _, text := range append(contents, embedded...) {
		if strings.Contains(text, "dummy-") || !strings.Contains(text, "[redacted]") {
			t.Errorf("credential reached the memory or the embedding provider: %q", text)
		}
	}
}
