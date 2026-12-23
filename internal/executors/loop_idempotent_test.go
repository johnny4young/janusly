package executors

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"sync/atomic"
	"testing"

	"github.com/johnny4young/janusly/internal/grammar"
	"github.com/johnny4young/janusly/internal/tools"
)

type memoryLoopItemStore struct {
	mu                   sync.Mutex
	items                map[int]LoopItemCheckpoint
	executionID          string
	confirmChangedInputs bool
	confirmUnknownItems  bool
	configDigest         string
	startCalls           int
	markInFlightCalls    int
	saveWriteCalls       int
	failStart            error
	failMarkAt           int
	loseFenceAtMark      int
	failSaveAt           int
	loseFenceAtSave      int
}

func newMemoryLoopItemStore() *memoryLoopItemStore {
	return &memoryLoopItemStore{items: map[int]LoopItemCheckpoint{}}
}

func (m *memoryLoopItemStore) store() *LoopItemStore {
	return &LoopItemStore{
		StartExecution: func(_ context.Context, _ int, digest string) (LoopExecutionState, error) {
			m.mu.Lock()
			defer m.mu.Unlock()
			if m.failStart != nil {
				return LoopExecutionState{}, m.failStart
			}
			m.startCalls++
			m.executionID = fmt.Sprintf("exec-%d", m.startCalls)
			if m.configDigest == "" {
				m.configDigest = digest
			}
			for idx, cp := range m.items {
				if cp.Status == "in_flight" {
					cp.Status = "unknown"
					m.items[idx] = cp
				}
			}
			snapshot := make([]LoopItemCheckpoint, 0, len(m.items))
			for _, cp := range m.items {
				snapshot = append(snapshot, cp)
			}
			state := LoopExecutionState{
				ExecutionID:          m.executionID,
				ConfirmChangedInputs: m.confirmChangedInputs,
				ConfirmUnknownItems:  m.confirmUnknownItems,
				Items:                snapshot,
			}
			m.confirmChangedInputs = false
			m.confirmUnknownItems = false
			return state, nil
		},
		MarkInFlight: func(_ context.Context, execID string, item LoopItemCheckpoint) (bool, error) {
			m.mu.Lock()
			defer m.mu.Unlock()
			m.markInFlightCalls++
			if m.failMarkAt > 0 && m.markInFlightCalls == m.failMarkAt {
				return false, errors.New("db unavailable")
			}
			if m.loseFenceAtMark > 0 && m.markInFlightCalls == m.loseFenceAtMark {
				return false, nil
			}
			if execID != m.executionID {
				return false, nil
			}
			m.items[item.Index] = item
			return true, nil
		},
		SaveOutcome: func(_ context.Context, execID string, item LoopItemCheckpoint) (bool, error) {
			m.mu.Lock()
			defer m.mu.Unlock()
			m.saveWriteCalls++
			if m.failSaveAt > 0 && m.saveWriteCalls == m.failSaveAt {
				return false, errors.New("save failed")
			}
			if m.loseFenceAtSave > 0 && m.saveWriteCalls == m.loseFenceAtSave {
				return false, nil
			}
			if execID != m.executionID {
				return false, nil
			}
			prev, ok := m.items[item.Index]
			if !ok || prev.Status != "in_flight" {
				return false, nil
			}
			m.items[item.Index] = item
			return true, nil
		},
		SettleReplay: func(_ context.Context, _ string, digest string) error {
			m.mu.Lock()
			defer m.mu.Unlock()
			m.configDigest = digest
			return nil
		},
	}
}

func TestForEachClassifyFailedVsUnknownMatrix(t *testing.T) {
	t.Parallel()
	cases := []struct {
		name    string
		isWrite bool
		result  map[string]any
		want    string
	}{
		{"http 4xx write", true, map[string]any{"ok": false, "statusCode": 422, "error": "bad"}, "failed"},
		{"http 500 write", true, map[string]any{"ok": false, "statusCode": 500, "error": "server"}, "unknown"},
		{"http 504 read", false, map[string]any{"ok": false, "statusCode": 504, "error": "gateway"}, "failed"},
		{"http 404 after a redirected write", true, map[string]any{"ok": false, "statusCode": 404, "details": map[string]any{"effectOutcome": "unknown"}}, "unknown"},
		{"pre-dispatch refusal write", true, map[string]any{"ok": false, "dispatched": false, "error": "mailer not configured"}, "failed"},
		{"timeout write", true, map[string]any{"ok": false, "code": "ETIMEDOUT", "writeSide": true, "error": "timeout"}, "unknown"},
		{"transport write", true, map[string]any{"ok": false, "writeSide": true, "error": "connection reset"}, "unknown"},
		{"unverifiable 2xx write", true, map[string]any{"ok": false, "statusCode": 200, "error": "bad receipt"}, "unknown"},
		{"email in-flight failure", true, map[string]any{"ok": false, "provider": "resend", "error": "timed out"}, "unknown"},
		{"read-side transport error", false, map[string]any{"ok": false, "error": "connection reset"}, "failed"},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			outcome := classifyLoopItemResult(tc.result, tc.isWrite, 0, nil)
			if outcome.status != tc.want {
				t.Fatalf("status = %q, want %q (outcome=%+v)", outcome.status, tc.want, outcome)
			}
		})
	}
}

func TestForEachUnknownCountsTowardFailureBudgetAndBlocksSilentRetry(t *testing.T) {
	t.Parallel()
	mem := newMemoryLoopItemStore()
	reg := tools.NewRegistry()
	var calls atomic.Int32
	reg.Register(tools.Definition{
		Name:      "test.write",
		WriteSide: true,
		Fields:    []tools.Field{{Name: "id", Type: "string", Required: true}},
		Execute: func(_ context.Context, input map[string]any) (map[string]any, error) {
			calls.Add(1)
			if input["id"] == "b" {
				// No statusCode and no dispatched:false -> ambiguous write outcome.
				return map[string]any{"ok": false, "error": "socket closed"}, nil
			}
			return map[string]any{"ok": true, "id": input["id"]}, nil
		},
	})
	exec := NewLoopExecutor(reg)
	in := Input{
		RunID: "run-1", NodeID: "loop-1",
		Config: map[string]any{
			"mode": "for_each", "tool": "test.write", "concurrency": float64(1),
			"items": []any{map[string]any{"id": "a"}, map[string]any{"id": "b"}},
			"input": map[string]any{"id": "{{item.id}}"},
		},
		LoopItems: mem.store(),
	}

	_, err := exec(context.Background(), in)
	shape, ok := errors.AsType[*ExecErrorShape](err)
	if !ok || shape.Code != "LOOP_FAILURE_BUDGET_EXCEEDED" || !shape.WriteSide {
		t.Fatalf("attempt 1 err = %v, want LOOP_FAILURE_BUDGET_EXCEEDED WriteSide=true", err)
	}
	if mem.items[0].Status != "succeeded" || mem.items[1].Status != "unknown" {
		t.Fatalf("checkpoints = %+v, want [0]=succeeded [1]=unknown", mem.items)
	}

	// Second run without ConfirmUnknownItems must fail closed without invoking any tool.
	callsBefore := calls.Load()
	_, err = exec(context.Background(), in)
	shape, ok = errors.AsType[*ExecErrorShape](err)
	if !ok || shape.Code != "LOOP_AMBIGUOUS_ITEMS" {
		t.Fatalf("attempt 2 err = %v, want LOOP_AMBIGUOUS_ITEMS", err)
	}
	if calls.Load() != callsBefore {
		t.Fatalf("tool invoked %d extra times on unconfirmed unknown item", calls.Load()-callsBefore)
	}
}

func TestForEachEmailPreDispatchVsTimeoutClassification(t *testing.T) {
	mem := newMemoryLoopItemStore()
	reg := tools.NewRegistry()
	exec := NewLoopExecutor(reg)

	// Unconfigured mailer -> dispatched:false -> failed (not unknown).
	in := Input{
		RunID: "run-email-1", NodeID: "loop-email",
		Config: map[string]any{
			"mode": "for_each", "tool": "email.send", "concurrency": float64(1),
			"items": []any{"a@example.com"},
			"input": map[string]any{"to": "{{item}}", "subject": "Hi", "text": "Body"},
		},
		Integrations: &tools.IntegrationDeps{
			Gate: func(context.Context, string, string, string, int) (string, string) { return "", "" },
			Post: func(context.Context, string, map[string]string, []byte) (int, string, string) {
				return 0, "", "timeout"
			},
			Email: func() tools.EmailSettings { return tools.EmailSettings{Provider: "noop"} },
		},
		LoopItems: mem.store(),
	}
	if _, err := exec(context.Background(), in); err == nil {
		t.Fatal("expected email.send noop failure")
	}
	if mem.items[0].Status != "failed" {
		t.Fatalf("unconfigured mailer status = %q, want failed", mem.items[0].Status)
	}

	// Configured provider whose POST times out -> unknown.
	t.Setenv("RESEND_API_KEY", "re_test_key")
	mem2 := newMemoryLoopItemStore()
	in.Integrations.Email = func() tools.EmailSettings { return tools.EmailSettings{Provider: "resend", From: "ops@example.com"} }
	in.LoopItems = mem2.store()
	if _, err := exec(context.Background(), in); err == nil {
		t.Fatal("expected email.send timeout failure")
	}
	if mem2.items[0].Status != "unknown" {
		t.Fatalf("email timeout status = %q, want unknown", mem2.items[0].Status)
	}
}

func TestForEachFencingAbortsBeforeDispatchAndProtectsOutcome(t *testing.T) {
	t.Parallel()
	var dispatched atomic.Int32
	reg := tools.NewRegistry()
	reg.Register(tools.Definition{
		Name: "test.write", WriteSide: true,
		Execute: func(_ context.Context, _ map[string]any) (map[string]any, error) {
			dispatched.Add(1)
			return map[string]any{"ok": true}, nil
		},
	})
	exec := NewLoopExecutor(reg)

	// MarkInFlight returns acquired=false -> must NOT invoke tool.
	mem := newMemoryLoopItemStore()
	mem.loseFenceAtMark = 1
	_, err := exec(context.Background(), Input{
		RunID: "r", NodeID: "n",
		Config:    map[string]any{"mode": "for_each", "tool": "test.write", "concurrency": float64(1), "items": []any{"x"}, "input": map[string]any{}},
		LoopItems: mem.store(),
	})
	shape, ok := errors.AsType[*ExecErrorShape](err)
	if !ok || shape.Code != "LOOP_EXECUTION_SUPERSEDED" {
		t.Fatalf("err = %v, want LOOP_EXECUTION_SUPERSEDED", err)
	}
	if dispatched.Load() != 0 {
		t.Fatalf("tool dispatched %d times after lost MarkInFlight fence, want 0", dispatched.Load())
	}

	// MarkInFlight DB error -> must NOT invoke tool.
	memErr := newMemoryLoopItemStore()
	memErr.failMarkAt = 1
	_, err = exec(context.Background(), Input{
		RunID: "r", NodeID: "n",
		Config:    map[string]any{"mode": "for_each", "tool": "test.write", "concurrency": float64(1), "items": []any{"x"}, "input": map[string]any{}},
		LoopItems: memErr.store(),
	})
	shape, ok = errors.AsType[*ExecErrorShape](err)
	if !ok || shape.Code != "LOOP_CHECKPOINT_FAILED" || dispatched.Load() != 0 {
		t.Fatalf("err=%v dispatched=%d, want LOOP_CHECKPOINT_FAILED with 0 dispatches", err, dispatched.Load())
	}

	// SaveOutcome loses fence -> returns LOOP_EXECUTION_SUPERSEDED and does not overwrite.
	memSave := newMemoryLoopItemStore()
	memSave.loseFenceAtSave = 1
	_, err = exec(context.Background(), Input{
		RunID: "r", NodeID: "n",
		Config:    map[string]any{"mode": "for_each", "tool": "test.write", "concurrency": float64(1), "items": []any{"x"}, "input": map[string]any{}},
		LoopItems: memSave.store(),
	})
	shape, ok = errors.AsType[*ExecErrorShape](err)
	if !ok || shape.Code != "LOOP_EXECUTION_SUPERSEDED" {
		t.Fatalf("err = %v, want LOOP_EXECUTION_SUPERSEDED", err)
	}
	if memSave.items[0].Status != "in_flight" {
		t.Fatalf("status = %q, want in_flight preserved", memSave.items[0].Status)
	}
}

func TestForEachSecretRotationRedactionAndSingleCatalogPassWithIdempotencyKey(t *testing.T) {
	t.Parallel()
	mem := newMemoryLoopItemStore()
	var catalogCalls atomic.Int32
	var seenKeys []string
	var failSecond atomic.Bool
	failSecond.Store(true)

	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		seenKeys = append(seenKeys, r.Header.Get("Idempotency-Key"))
		if r.URL.Path == "/fail" && failSecond.Load() {
			w.WriteHeader(http.StatusUnprocessableEntity)
			_, _ = w.Write([]byte(`{"error":"boom"}`))
			return
		}
		w.Header().Set("Content-Type", "application/json")
		// Echo the Authorization header so we can verify redaction in persisted result_json.
		_, _ = w.Write([]byte(`{"echo":"` + r.Header.Get("Authorization") + `"}`))
	}))
	defer srv.Close()

	httpExec := NewHTTPExecutor(HTTPOptions{AllowPrivate: func() bool { return true }})
	exec := NewLoopExecutor(NewToolRegistry(), httpExec)
	lookupCatalog := func(typeSlug, key, path string) (any, bool, error) {
		catalogCalls.Add(1)
		return "rate-42", true, nil
	}

	makeInput := func(secret string) Input {
		cfg := map[string]any{
			"mode": "for_each", "tool": "http.request", "concurrency": float64(1),
			"items": []any{
				map[string]any{"path": "/ok", "note": "literal {{untouched}}"},
				map[string]any{"path": "/fail", "note": "retry-me"},
			},
			"input": map[string]any{
				"url":    srv.URL + "{{item.path}}",
				"method": "POST",
				"headers": map[string]any{
					"Authorization":   "Bearer " + secret,
					"Idempotency-Key": "{{idempotencyKey}}",
				},
				"body": map[string]any{
					"rate": `{{catalog("rates", item.path, "v")}}`,
					"note": "{{item.note}}",
				},
			},
		}
		rendered, err := grammar.RenderTemplateWithRedactions(cfg, map[string]any{
			"context": map[string]any{}, "inputs": cfg,
		}, grammar.RenderOptions{
			LookupCatalog: lookupCatalog,
			DeferredRoots: []string{"item", "index", "idempotencyKey"},
		})
		if err != nil {
			t.Fatalf("dispatcher pass failed: %v", err)
		}
		return Input{
			RunID: "run-idem", NodeID: "loop-post",
			Config:         rendered.Rendered.(map[string]any),
			RedactedValues: []string{secret},
			LookupCatalog:  lookupCatalog,
			DeferredCalls:  rendered.DeferredCalls,
			LoopItems:      mem.store(),
		}
	}

	if _, err := exec(context.Background(), makeInput("secret-v1")); err == nil {
		t.Fatal("expected attempt 1 failure on /fail")
	}
	if mem.items[0].Status != "succeeded" || mem.items[1].Status != "failed" {
		t.Fatalf("attempt 1 checkpoints = %+v, want [0]=succeeded [1]=failed", mem.items)
	}
	if catalogCalls.Load() != 2 {
		t.Fatalf("catalogCalls = %d after attempt 1, want 2 (1 per item, never re-evaluated)", catalogCalls.Load())
	}
	rawResult, _ := json.Marshal(mem.items[0].Result)
	if strings.Contains(string(rawResult), "secret-v1") {
		t.Fatalf("persisted result_json leaked secret: %s", string(rawResult))
	}

	// Rotate the secret and heal /fail: item 0 must STILL be skipped and item 1 must reuse its key.
	failSecond.Store(false)
	out, err := exec(context.Background(), makeInput("secret-v2"))
	if err != nil {
		t.Fatalf("attempt 2 after secret rotation failed: %v", err)
	}
	outMap := out.(map[string]any)
	if outMap["reusedCount"] != 1 || outMap["succeededCount"] != 2 {
		t.Fatalf("attempt 2 summary = %+v, want reusedCount=1 succeededCount=2", outMap)
	}
	if len(seenKeys) != 3 {
		t.Fatalf("HTTP hits = %d, want 3 (item 0 once, item 1 twice)", len(seenKeys))
	}
	if seenKeys[0] == "" || seenKeys[1] == "" || seenKeys[0] == seenKeys[1] {
		t.Fatalf("keys across items must be non-empty and distinct: %v", seenKeys)
	}
	if seenKeys[1] != seenKeys[2] {
		t.Fatalf("retry key drifted for item 1: %q != %q", seenKeys[1], seenKeys[2])
	}
}

func TestForEachReadOnlyLoopKeepsNoCheckpoints(t *testing.T) {
	t.Parallel()
	mem := newMemoryLoopItemStore()
	reg := tools.NewRegistry()
	reg.Register(tools.Definition{
		Name:   "test.read",
		Fields: []tools.Field{{Name: "id", Type: "string", Required: true}},
		Execute: func(_ context.Context, input map[string]any) (map[string]any, error) {
			return map[string]any{"ok": true, "id": input["id"]}, nil
		},
	})
	if _, err := NewLoopExecutor(reg)(context.Background(), Input{
		RunID: "run-1", NodeID: "loop-1",
		Config: map[string]any{
			"mode": "for_each", "tool": "test.read", "items": []any{"a", "b"},
			"input": map[string]any{"id": "{{item}}"},
		},
		LoopItems: mem.store(),
	}); err != nil {
		t.Fatalf("read-only loop: %v", err)
	}
	if mem.startCalls != 0 || len(mem.items) != 0 {
		t.Fatalf("read-only loop started %d executions and stored %+v, want nothing persisted", mem.startCalls, mem.items)
	}
}

func TestForEachCheckpointsNeverCarrySecrets(t *testing.T) {
	t.Parallel()
	const secret = "s3cr3t-token-value"
	mem := newMemoryLoopItemStore()
	reg := tools.NewRegistry()
	reg.Register(tools.Definition{
		Name:      "test.write",
		WriteSide: true,
		Fields:    []tools.Field{{Name: "id", Type: "string", Required: true}},
		Execute: func(_ context.Context, input map[string]any) (map[string]any, error) {
			if input["id"] == "b" {
				return map[string]any{"ok": false, "error": "Post https://api.test/?token=" + secret + ": refused"}, nil
			}
			return map[string]any{"ok": true, "echo": secret}, nil
		},
	})
	_, _ = NewLoopExecutor(reg)(context.Background(), Input{
		RunID: "run-1", NodeID: "loop-1",
		Config: map[string]any{
			"mode": "for_each", "tool": "test.write", "items": []any{"a", "b"},
			"input": map[string]any{"id": "{{item}}"},
		},
		RedactedValues: []string{secret},
		LoopItems:      mem.store(),
	})
	raw, err := json.Marshal(mem.items)
	if err != nil || len(mem.items) != 2 {
		t.Fatalf("checkpoints = %s (err=%v), want two items", raw, err)
	}
	if strings.Contains(string(raw), secret) {
		t.Fatalf("checkpoint carries a resolved secret: %s", raw)
	}
}

// A 5xx, or a 4xx that answers the page a redirect led to, does not prove the
// provider refused the write.
func TestForEachHTTPWriteOutcomeFollowsTheProviderAnswer(t *testing.T) {
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")
	mux := http.NewServeMux()
	mux.HandleFunc("POST /gateway", func(w http.ResponseWriter, _ *http.Request) { w.WriteHeader(http.StatusGatewayTimeout) })
	mux.HandleFunc("POST /moved", func(w http.ResponseWriter, r *http.Request) {
		http.Redirect(w, r, "/gone", http.StatusSeeOther)
	})
	mux.HandleFunc("POST /rejected", func(w http.ResponseWriter, _ *http.Request) {
		w.WriteHeader(http.StatusUnprocessableEntity)
	})
	srv := httptest.NewServer(mux)
	defer srv.Close()

	mem := newMemoryLoopItemStore()
	out, err := NewLoopExecutor(NewToolRegistry(), testHTTPExecutor())(t.Context(), Input{
		RunID: "run-1", NodeID: "loop-1",
		Config: map[string]any{
			"mode": "for_each", "tool": "http.request", "toleratedFailureCount": float64(3),
			"items": []any{"gateway", "moved", "rejected"},
			"input": map[string]any{"method": "POST", "url": srv.URL + "/{{item}}"},
		},
		LoopItems: mem.store(),
	})
	if err != nil {
		t.Fatalf("tolerated loop: %v", err)
	}
	for index, want := range []string{"unknown", "unknown", "failed"} {
		if got := mem.items[index].Status; got != want {
			t.Errorf("item %d checkpoint = %q, want %q", index, got, want)
		}
	}
	// Unknown items stay inside the failed counts that conditions already read.
	result := out.(map[string]any)
	if result["failedCount"] != 3 || len(result["failedIndices"].([]any)) != 3 ||
		result["unknownCount"] != 2 || len(result["unknownIndices"].([]any)) != 2 {
		t.Fatalf("counts = %+v, want 3 failed of which 2 unknown", result)
	}
	first := result["items"].([]any)[0].(map[string]any)
	if first["status"] != "failed" || first["effectOutcome"] != "unknown" {
		t.Fatalf("item entry = %+v, want failed with an unknown effect", first)
	}
}

func TestForEachStartFailureIsRetryableUnlessSuperseded(t *testing.T) {
	t.Parallel()
	for _, tc := range []struct {
		err       error
		code      string
		writeSide bool
	}{
		{errors.New("db unavailable"), "LOOP_CHECKPOINT_FAILED", false},
		{ErrLoopSuperseded, LoopSupersededCode, true},
	} {
		mem := newMemoryLoopItemStore()
		mem.failStart = tc.err
		_, err := NewLoopExecutor(NewToolRegistry(), testHTTPExecutor())(t.Context(), Input{
			RunID: "run-1", NodeID: "loop-1",
			Config: map[string]any{
				"mode": "for_each", "tool": "http.request", "items": []any{"a"},
				"input": map[string]any{"method": "POST", "url": "https://api.test"},
			},
			LoopItems: mem.store(),
		})
		shape, ok := errors.AsType[*ExecErrorShape](err)
		if !ok || shape.Code != tc.code || shape.WriteSide != tc.writeSide {
			t.Errorf("start error %v became %+v, want %s writeSide=%t", tc.err, shape, tc.code, tc.writeSide)
		}
	}
}
