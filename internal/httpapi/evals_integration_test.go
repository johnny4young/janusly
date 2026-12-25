//go:build integration

package httpapi

import (
	"encoding/json"
	"fmt"
	"maps"
	"net/http"
	"net/http/httptest"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/jackc/pgx/v5/pgxpool"
)

// The regression-bed loop: only accepted + opted-in feedback becomes an
// example (consent gate), the snapshot is immutable, exports re-scrub,
// and an experiment runs recommendation-only over the dataset even with
// no LLM configured ($0 deterministic completion).
func TestEvalDatasetsAndExperiments(t *testing.T) {
	h := newAPIHarness(t)
	pool := testPool(t)
	ctx := t.Context()
	suffix := fmt.Sprint(time.Now().UnixNano())

	seedFeedback := func(id string, accepted, consent bool, comment string) {
		if _, err := pool.Exec(ctx,
			`INSERT INTO recovery_feedback (id, org_id, user_id, dead_letter_id, workflow_id,
			   suggestion_mode, approach_label, accepted, eval_consent, comment)
			 VALUES ($1, $2, 'u1', 'dl-'||$1, 'wf-evals-`+suffix+`', 'ai', 'harden_retries', $3, $4, $5)`,
			id, h.org, accepted, consent, comment); err != nil {
			t.Fatalf("seed feedback: %v", err)
		}
	}
	seedFeedback("fb-1-"+suffix, true, true, "timeout con la pasarela; token sk-abcdefghijklmnopqrstuvwxyz0123456789")
	seedFeedback("fb-2-"+suffix, true, false, "aceptado pero SIN consent")
	seedFeedback("fb-3-"+suffix, false, true, "consent pero rechazado")

	// Create: only the consented + accepted row lands.
	res := h.call("POST", "/eval/datasets", map[string]any{"name": "bed-" + suffix}, "")
	if res.status != 201 {
		t.Fatalf("create dataset: %d %+v", res.status, res.body)
	}
	dataset := res.body["dataset"].(map[string]any)
	datasetID := dataset["id"].(string)
	if dataset["exampleCount"] != float64(1) {
		t.Fatalf("consent gate: %+v", dataset)
	}
	// Duplicate name → 409.
	if res = h.call("POST", "/eval/datasets", map[string]any{"name": "bed-" + suffix}, ""); res.status != 409 {
		t.Fatalf("duplicate name must 409: %d", res.status)
	}

	// The example's input context is scrubbed at write AND read.
	res = h.call("GET", "/eval/datasets/"+datasetID, nil, "")
	examples := res.body["examples"].([]any)
	if len(examples) != 1 {
		t.Fatalf("examples: %+v", res.body)
	}
	inputContext := examples[0].(map[string]any)["inputContext"].(string)
	if strings.Contains(inputContext, "sk-abcdefghijklmnop") || !strings.Contains(inputContext, "[redacted]") {
		t.Fatalf("input context must be scrubbed: %s", inputContext)
	}

	// Export in both formats.
	if res = h.call("GET", "/eval/datasets/"+datasetID+"/export?format=jsonl", nil, ""); res.status != 200 {
		t.Fatalf("jsonl export: %d", res.status)
	}
	if res = h.call("GET", "/eval/datasets/"+datasetID+"/export?format=yaml", nil, ""); res.status != 400 {
		t.Fatalf("unknown format must 400: %d", res.status)
	}

	// Experiment over the dataset: no LLM configured → deterministic $0
	// completion, recommendation-only, summary persisted.
	res = h.call("POST", "/experiments/run", map[string]any{
		"name": "exp-" + suffix, "kind": "model",
		"controlRef": "claude-haiku-4-5", "candidateRef": "claude-sonnet-5",
		"evalDatasetId": datasetID, "scorerKind": "string_equality",
	}, "")
	if res.status != 200 {
		t.Fatalf("run experiment: %d %+v", res.status, res.body)
	}
	if _, ok := res.body["experiment"].(map[string]any); !ok {
		t.Fatalf("run response must return the completed experiment: %+v", res.body)
	}
	plan, _ := res.body["plan"].(map[string]any)
	if plan["providerCallEstimate"] != float64(2) || plan["maxProviderCalls"] != float64(20) {
		t.Fatalf("run response must expose its admitted call plan: %+v", plan)
	}
	summary := res.body["summary"].(map[string]any)
	if summary["exampleCount"] != float64(1) || summary["recommendation"] != "inconclusive" {
		t.Fatalf("no-client experiment: %+v", summary)
	}
	experimentID := res.body["experimentId"].(string)
	res = h.call("GET", "/experiments/"+experimentID, nil, "")
	if res.status != 200 || res.body["experiment"].(map[string]any)["status"] != "completed" {
		t.Fatalf("experiment persisted: %d %+v", res.status, res.body)
	}
	var audits int
	_ = pool.QueryRow(ctx,
		`SELECT count(*) FROM audit_logs WHERE org_id = $1 AND action IN ('experiment.run.started','experiment.run.completed')`,
		h.org).Scan(&audits)
	if audits != 2 {
		t.Fatalf("experiment audits: %d", audits)
	}

	// Prompt experiments resolve real PromptOps references instead of
	// sending names such as triage@1 as literal system instructions. The
	// tenant cap is measured in Unicode characters rather than UTF-8 bytes.
	if configured := h.call("POST", "/org/config", map[string]any{
		"key": "ai.promptMaxChars", "value": float64(64),
	}, ""); configured.status != 200 {
		t.Fatalf("configure prompt cap: %d %+v", configured.status, configured.body)
	}
	for _, name := range []string{"eval-control-" + suffix, "eval-candidate-" + suffix} {
		if created := h.call("POST", "/prompts", map[string]any{"name": name}, ""); created.status != 201 {
			t.Fatalf("create prompt %s: %d %+v", name, created.status, created.body)
		}
		if version := h.call("POST", "/prompts/"+name+"/versions", map[string]any{
			"templateText": strings.Repeat("á", 40), // 40 characters, 80 UTF-8 bytes.
		}, ""); version.status != 201 {
			t.Fatalf("create prompt version %s: %d %+v", name, version.status, version.body)
		}
	}
	res = h.call("POST", "/experiments/run", map[string]any{
		"name": "prompt-exp-" + suffix, "kind": "prompt",
		"controlRef":    "eval-control-" + suffix + "@1",
		"candidateRef":  "eval-candidate-" + suffix + "@1",
		"evalDatasetId": datasetID, "scorerKind": "string_equality",
	}, "")
	if res.status != 200 {
		t.Fatalf("prompt refs must resolve: %d %+v", res.status, res.body)
	}
	res = h.call("POST", "/experiments/run", map[string]any{
		"name": "bad-prompt-exp-" + suffix, "kind": "prompt",
		"controlRef": "missing@1", "candidateRef": "also-missing@1",
		"evalDatasetId": datasetID, "scorerKind": "string_equality",
	}, "")
	if res.status != 422 || res.body["code"] != "experiment_prompt_ref_invalid" {
		t.Fatalf("unknown prompt refs must fail before provider work: %d %+v", res.status, res.body)
	}

	// Hard delete removes dataset + examples.
	if res = h.call("DELETE", "/eval/datasets/"+datasetID, nil, ""); res.status != 200 {
		t.Fatalf("delete dataset: %d", res.status)
	}
	var remaining int
	_ = pool.QueryRow(ctx, `SELECT count(*) FROM eval_examples WHERE dataset_id = $1`, datasetID).Scan(&remaining)
	if remaining != 0 {
		t.Fatalf("examples must delete with the dataset: %d", remaining)
	}
}

func TestExperimentAdmissionRejectsEmptyAndTrimsOversizedPlans(t *testing.T) {
	h := newAPIHarness(t)
	pool := testPool(t)
	ctx := t.Context()
	suffix := fmt.Sprint(time.Now().UnixNano())

	empty := h.call("POST", "/eval/datasets", map[string]any{"name": "empty-" + suffix}, "")
	if empty.status != 201 {
		t.Fatalf("create empty dataset: %d %+v", empty.status, empty.body)
	}
	emptyID := empty.body["dataset"].(map[string]any)["id"].(string)
	res := h.call("POST", "/experiments/run", map[string]any{
		"name": "empty", "kind": "model", "controlRef": "a", "candidateRef": "b",
		"evalDatasetId": emptyID, "scorerKind": "string_equality",
	}, "")
	if res.status != 422 || res.body["code"] != "experiment_dataset_empty" {
		t.Fatalf("empty dataset must be rejected: %d %+v", res.status, res.body)
	}

	workflowID := "wf-eval-limit-" + suffix
	for index := range 6 {
		id := fmt.Sprintf("fb-limit-%s-%d", suffix, index)
		if _, err := pool.Exec(ctx, `INSERT INTO recovery_feedback
			(id, org_id, user_id, dead_letter_id, workflow_id, suggestion_mode,
			 approach_label, accepted, eval_consent, comment)
			VALUES ($1, $2, 'u1', 'dl-'||$1, $3, 'fallback', 'other', true, true, $4)`,
			id, h.org, workflowID, fmt.Sprintf("timeout %d", index)); err != nil {
			t.Fatalf("seed capped feedback: %v", err)
		}
	}
	large := h.call("POST", "/eval/datasets", map[string]any{
		"name": "large-" + suffix, "workflowId": workflowID,
	}, "")
	if large.status != 201 {
		t.Fatalf("create large dataset: %d %+v", large.status, large.body)
	}
	largeID := large.body["dataset"].(map[string]any)["id"].(string)
	res = h.call("POST", "/experiments/run", map[string]any{
		"name": "too-many-calls", "kind": "model",
		"controlRef": "claude-haiku-4-5", "candidateRef": "claude-sonnet-5",
		"evalDatasetId": largeID, "scorerKind": "llm_judge",
	}, "")
	if res.status != 200 {
		t.Fatalf("an oversized dataset must run on the examples that fit: %d %+v", res.status, res.body)
	}
	plan, _ := res.body["plan"].(map[string]any)
	if plan["exampleCount"] != float64(5) || plan["datasetExampleCount"] != float64(6) || plan["providerCallEstimate"] != float64(20) {
		t.Fatalf("trimmed plan: %+v", plan)
	}
	res = h.call("POST", "/experiments/run", map[string]any{
		"name": "foreign-provider", "kind": "model",
		"controlRef": "openai/gpt-5", "candidateRef": "claude-haiku-4-5-20251001",
		"evalDatasetId": largeID, "scorerKind": "string_equality",
	}, "")
	if res.status != 422 || res.body["code"] != "experiment_model_ref_invalid" {
		t.Fatalf("foreign model provider must fail before admission: %d %+v", res.status, res.body)
	}

	// Once real provider egress is configured, an otherwise well-shaped but
	// unpriced model also fails once at plan admission rather than once per
	// example. No provider endpoint is contacted by this request.
	t.Setenv("ANTHROPIC_API_KEY", "test-key")
	res = h.call("POST", "/experiments/run", map[string]any{
		"name": "unpriced-model", "kind": "model",
		"controlRef": "claude-future-99", "candidateRef": "claude-haiku-4-5-20251001",
		"evalDatasetId": largeID, "scorerKind": "string_equality",
	}, "")
	if res.status != 422 || res.body["code"] != "experiment_model_ref_invalid" {
		t.Fatalf("unpriced real model must fail before admission: %d %+v", res.status, res.body)
	}

	// A monthly block policy is enforced before an experiment row or provider
	// call is started.
	budgetWorkflowID := "wf-eval-budget-" + suffix
	budgetFeedbackID := "fb-budget-" + suffix
	if _, err := pool.Exec(ctx, `INSERT INTO recovery_feedback
		(id, org_id, user_id, dead_letter_id, workflow_id, suggestion_mode,
		 approach_label, accepted, eval_consent, comment)
		VALUES ($1, $2, 'u1', 'dl-'||$1, $3, 'fallback', 'retry', true, true, 'timeout')`,
		budgetFeedbackID, h.org, budgetWorkflowID); err != nil {
		t.Fatalf("seed budget feedback: %v", err)
	}
	budgetDataset := h.call("POST", "/eval/datasets", map[string]any{
		"name": "budget-" + suffix, "workflowId": budgetWorkflowID,
	}, "")
	budgetDatasetID := budgetDataset.body["dataset"].(map[string]any)["id"].(string)
	for key, value := range map[string]string{
		"ai.budgetMonthlyUsd":     "1",
		"ai.budgetExceededPolicy": `"block"`,
	} {
		if _, err := pool.Exec(ctx, `INSERT INTO org_configs
			(id, org_id, key, value_json, category, description, value_type)
			VALUES ($1, $2, $3, $4, 'ai', 'test', CASE WHEN $3 = 'ai.budgetMonthlyUsd' THEN 'number' ELSE 'string' END)
			ON CONFLICT (org_id, key) DO UPDATE SET value_json = EXCLUDED.value_json`,
			h.org+"-"+key, h.org, key, value); err != nil {
			t.Fatalf("seed budget config %s: %v", key, err)
		}
	}
	if _, err := pool.Exec(ctx, `INSERT INTO usage_events (id, org_id, metric, quantity, metadata)
		VALUES ($1, $2, 'llm.completion', 1, '{"costUsd":1}')`, "usage-budget-"+suffix, h.org); err != nil {
		t.Fatalf("seed budget spend: %v", err)
	}
	res = h.call("POST", "/experiments/run", map[string]any{
		"name": "budget-blocked", "kind": "model",
		"controlRef": "claude-haiku-4-5-20251001", "candidateRef": "claude-sonnet-5",
		"evalDatasetId": budgetDatasetID, "scorerKind": "string_equality",
	}, "")
	if res.status != 402 || res.body["code"] != "budget_exceeded" {
		t.Fatalf("blocked AI budget must reject the run: %d %+v", res.status, res.body)
	}
}

// evalBed drives the console's path: real dead letters, the feedback route,
// a dataset, then a run against a stub provider that records every request.
type evalBed struct {
	t        *testing.T
	h        *apiHarness
	pool     *pgxpool.Pool
	workflow string

	mu       sync.Mutex
	requests []string
}

func newEvalBed(t *testing.T) *evalBed {
	t.Helper()
	bed := &evalBed{t: t, h: newAPIHarnessWithoutWorkers(t), pool: testPool(t)}
	bed.workflow = "wf-" + bed.h.org
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var body struct {
			Messages []struct {
				Content []struct {
					Text string `json:"text"`
				} `json:"content"`
			} `json:"messages"`
		}
		if err := json.NewDecoder(r.Body).Decode(&body); err != nil || len(body.Messages) != 1 || len(body.Messages[0].Content) != 1 {
			t.Errorf("unexpected provider request: %v %+v", err, body)
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		prompt := body.Messages[0].Content[0].Text
		reply := "add_retry"
		if strings.Contains(prompt, "expectedOutcomeData") {
			reply = "1"
		} else {
			bed.mu.Lock()
			bed.requests = append(bed.requests, prompt)
			bed.mu.Unlock()
		}
		w.Header().Set("Content-Type", "application/json")
		_, _ = fmt.Fprint(w, anthropicReply(reply))
	}))
	t.Cleanup(server.Close)
	t.Setenv("ANTHROPIC_API_KEY", "test-key")
	t.Setenv("JANUSLY_LOCAL_STACK", "true")
	t.Setenv("JANUSLY_LOCAL_INTEGRATION_SIMULATOR", "true")
	t.Setenv("JANUSLY_LLM_SIMULATED_PROVIDERS", "anthropic")
	t.Setenv("JANUSLY_LLM_SIMULATOR_BASE_URL", server.URL)
	// Feedback and model calls share this limit.
	if res := bed.h.call("POST", "/org/config", map[string]any{"key": "ai.rateLimitPerMin", "value": float64(1000)}, ""); res.status != 200 {
		t.Fatalf("raise rate limit: %d %+v", res.status, res.body)
	}
	return bed
}

func (b *evalBed) exec(sql string, args ...any) {
	b.t.Helper()
	if _, err := b.pool.Exec(b.t.Context(), sql, args...); err != nil {
		b.t.Fatalf("exec: %v", err)
	}
}

func (b *evalBed) deadLetter(name, org, message string) string {
	b.t.Helper()
	id := name + "-" + b.h.org
	b.exec(`INSERT INTO runs (id, org_id, workflow_version_id, status, input_json)
		VALUES ($1, $2, 'wf-eval', 'failed', '{}')`, "run-"+id, org)
	b.exec(`INSERT INTO dead_letters (id, org_id, run_id, node_id, workflow_json, node_json, error_json)
		VALUES ($1, $2, $3, 'call', jsonb_build_object('id', $4::text),
		        '{"id":"call","type":"http","config":{}}', jsonb_build_object('message', $5::text))`,
		id, org, "run-"+id, b.workflow, message)
	return id
}

// accept posts what the recovery dialog posts, plus any extra field.
func (b *evalBed) accept(deadLetterID string, extra map[string]any) {
	b.t.Helper()
	body := map[string]any{
		"deadLetterId": deadLetterID, "suggestionMode": "ai", "approachLabel": "add_retry",
		"accepted": true, "rationale": "Retry the call.", "rawConfidence": 80,
	}
	for key, value := range extra {
		body[key] = value
	}
	if res := b.h.call("POST", "/recovery/feedback", body, ""); res.status != 200 {
		b.t.Fatalf("feedback: %d %+v", res.status, res.body)
	}
}

// acceptedAt moves the feedback of one dead letter into the past.
func (b *evalBed) acceptedAt(deadLetterID string, minutesAgo int) {
	b.exec(`UPDATE recovery_feedback SET created_at = now() - make_interval(mins => $2) WHERE dead_letter_id = $1`,
		deadLetterID, minutesAgo)
}

func (b *evalBed) dataset(name string) (id string, exampleCount int) {
	b.t.Helper()
	res := b.h.call("POST", "/eval/datasets", map[string]any{"name": name}, "")
	if res.status != 201 {
		b.t.Fatalf("create dataset: %d %+v", res.status, res.body)
	}
	dataset := res.body["dataset"].(map[string]any)
	return dataset["id"].(string), int(dataset["exampleCount"].(float64))
}

// run returns the response and the distinct arm prompts, in call order.
func (b *evalBed) run(datasetID, scorer string) (apiResponse, []string) {
	b.t.Helper()
	b.requests = nil
	res := b.h.call("POST", "/experiments/run", map[string]any{
		"name": "run-" + scorer, "kind": "model",
		"controlRef": "claude-haiku-4-5", "candidateRef": "claude-sonnet-5",
		"evalDatasetId": datasetID, "scorerKind": scorer,
	}, "")
	return res, slices.Compact(slices.Clone(b.requests))
}

func TestConsoleFeedbackReachesTheExperimentPrompt(t *testing.T) {
	bed := newEvalBed(t)
	bed.accept(bed.deadLetter("silent", bed.h.org, "HTTP 500"), nil)
	bed.accept(bed.deadLetter("unticked", bed.h.org, "HTTP 502"), map[string]any{"evalConsent": false})
	if _, count := bed.dataset("no consent"); count != 0 {
		t.Fatalf("feedback without consent must not be eligible: %d", count)
	}

	bed.accept(bed.deadLetter("ticked", bed.h.org, "HTTP 401"), map[string]any{"evalConsent": true})
	id, count := bed.dataset("consent")
	if count != 1 {
		t.Fatalf("consented feedback must be eligible: %d", count)
	}
	res, prompts := bed.run(id, "string_equality")
	if res.status != 200 || len(prompts) != 1 {
		t.Fatalf("run: %d %+v prompts=%v", res.status, res.body, prompts)
	}
	var envelope struct {
		OperatorInput  string   `json:"operatorInput"`
		AllowedAnswers []string `json:"allowedAnswers"`
	}
	if err := json.Unmarshal([]byte(prompts[0]), &envelope); err != nil {
		t.Fatalf("prompt envelope: %v %s", err, prompts[0])
	}
	if envelope.OperatorInput != "Failure: HTTP 401 on http node" ||
		!slices.Contains(envelope.AllowedAnswers, "add_retry") || len(envelope.AllowedAnswers) != 6 {
		t.Fatalf("the model must see the failure and the valid labels: %+v", envelope)
	}
}

func TestRepeatedFeedbackDecisionIsStoredOnce(t *testing.T) {
	bed := newEvalBed(t)
	id := bed.deadLetter("retried", bed.h.org, "HTTP 401")
	stored := func() (rows int) {
		if err := bed.pool.QueryRow(t.Context(),
			`SELECT count(*) FROM recovery_feedback WHERE dead_letter_id = $1`, id).Scan(&rows); err != nil {
			t.Fatal(err)
		}
		return rows
	}
	bed.accept(id, map[string]any{"evalConsent": true})
	bed.acceptedAt(id, 60)
	bed.accept(id, map[string]any{"evalConsent": true})
	var renewed bool
	if err := bed.pool.QueryRow(t.Context(), `SELECT created_at > now() - interval '1 minute' FROM recovery_feedback
		WHERE dead_letter_id = $1`, id).Scan(&renewed); err != nil || !renewed || stored() != 1 {
		t.Fatalf("a retried decision must stay one row: rows=%d renewed=%v err=%v", stored(), renewed, err)
	}
	for index, changed := range []map[string]any{
		{"evalConsent": true, "accepted": false}, {"evalConsent": true, "comment": "Rotated the key"},
		{"evalConsent": true, "approachLabel": "fix_url"}, {"evalConsent": true, "rationale": "Another patch"}, nil,
	} {
		bed.accept(id, changed)
		if rows := stored(); rows != index+2 {
			t.Errorf("%v is another decision: rows=%d", changed, rows)
		}
	}
}

func TestFailuresWithoutAMessageStayApartByComment(t *testing.T) {
	bed := newEvalBed(t)
	for name, comment := range map[string]string{"disk": "disk full", "tenant": "wrong tenant", "none": "", "nothing": ""} {
		id := bed.deadLetter(name, bed.h.org, "")
		bed.exec(`UPDATE dead_letters SET error_json = '{"code":"E_X"}' WHERE id = $1`, id)
		bed.accept(id, map[string]any{"evalConsent": true, "comment": comment})
	}
	if _, count := bed.dataset("no message"); count != 3 {
		t.Fatalf("two comments and one failure without any cause: %d", count)
	}
}

func TestExperimentRunsOnTheNewestExamples(t *testing.T) {
	bed := newEvalBed(t)
	for index := range 30 {
		id := bed.deadLetter(fmt.Sprintf("dl%d", index), bed.h.org, fmt.Sprintf("custom failure %02d", index))
		bed.accept(id, map[string]any{"evalConsent": true})
		// Spread the ages so neither insertion nor id order gives the answer.
		bed.acceptedAt(id, (index*7)%30)
	}
	dataset, count := bed.dataset("thirty")
	if count != 30 {
		t.Fatalf("dataset examples: %d", count)
	}
	for scorer, want := range map[string]int{"string_equality": 10, "llm_judge": 5} {
		res, prompts := bed.run(dataset, scorer)
		if res.status != 200 || len(prompts) != want {
			t.Fatalf("%s: %d %+v prompts=%d", scorer, res.status, res.body, len(prompts))
		}
		for age, prompt := range prompts {
			index := (age * 13) % 30 // inverse of index*7 mod 30
			if !strings.Contains(prompt, fmt.Sprintf("custom failure %02d", index)) {
				t.Fatalf("%s: example %d must be failure %02d: %s", scorer, age, index, prompt)
			}
		}
		plan := res.body["plan"].(map[string]any)
		if plan["exampleCount"] != float64(want) || plan["datasetExampleCount"] != float64(30) || plan["providerCallEstimate"] != float64(20) {
			t.Fatalf("%s plan: %+v", scorer, plan)
		}
	}
}

func TestEvalDatasetSkipsEmptyAndRepeatedFailures(t *testing.T) {
	bed := newEvalBed(t)
	for index := range 12 {
		id := bed.deadLetter(fmt.Sprintf("same%d", index), bed.h.org, "HTTP 401")
		label := "add_retry"
		if index == 11 {
			label = "swap_secret_ref"
		}
		bed.accept(id, map[string]any{"evalConsent": true, "approachLabel": label, "comment": fmt.Sprintf("try %d", index)})
		bed.acceptedAt(id, 12-index)
	}
	// Consent given without a signature and a comment leaves nothing to compare.
	bed.exec(`INSERT INTO recovery_feedback (id, org_id, dead_letter_id, workflow_id, suggestion_mode, approach_label, accepted, eval_consent, comment)
		VALUES ($1, $2, 'none', $3, 'ai', 'add_retry', true, true, ' ')`, "fb-"+bed.h.org, bed.h.org, bed.workflow)

	dataset, count := bed.dataset("repeated")
	var label string
	if err := bed.pool.QueryRow(t.Context(), `SELECT string_agg(expected_approach_label, ',') FROM eval_examples WHERE dataset_id = $1`,
		dataset).Scan(&label); err != nil {
		t.Fatalf("read examples: %v", err)
	}
	if count != 1 || label != "swap_secret_ref" {
		t.Fatalf("repeats count once with the newest decision: count=%d labels=%s", count, label)
	}
	res, _ := bed.run(dataset, "string_equality")
	if summary, _ := res.body["summary"].(map[string]any); res.status != 200 || summary["exampleCount"] != float64(1) ||
		summary["recommendationReasonCode"] != "insufficient_sample" {
		t.Fatalf("one repeated failure proves nothing: %d %+v", res.status, res.body)
	}
}

func TestConsentedSignatureOutlivesItsDeadLetter(t *testing.T) {
	bed := newEvalBed(t)
	ticked := bed.deadLetter("ticked", bed.h.org, "HTTP 503")
	bed.accept(ticked, map[string]any{"evalConsent": true})
	for name, extra := range map[string]map[string]any{
		"unticked": {"evalConsent": false}, "silent": nil, "rejected": {"evalConsent": true, "accepted": false},
	} {
		bed.accept(bed.deadLetter(name, bed.h.org, "HTTP 500"), extra)
	}
	var stored string
	if err := bed.pool.QueryRow(t.Context(), `SELECT string_agg(dead_letter_id || '=' || failure_signature, ',') FROM recovery_feedback WHERE org_id = $1`,
		bed.h.org).Scan(&stored); err != nil {
		t.Fatalf("read feedback: %v", err)
	}
	if stored != ticked+"=HTTP 503 on http node" {
		t.Fatalf("only an accepted fix with consent stores its signature: %s", stored)
	}

	bed.exec(`DELETE FROM dead_letters WHERE org_id = $1`, bed.h.org)
	id, count := bed.dataset("after retention")
	if res, prompts := bed.run(id, "string_equality"); count != 1 || res.status != 200 || len(prompts) != 1 ||
		!strings.Contains(prompts[0], "Failure: HTTP 503 on http node") {
		t.Fatalf("the consented example must survive: count=%d prompts=%v", count, prompts)
	}
}

func TestEvalExamplesNeverKeepPartOfASecret(t *testing.T) {
	bed := newEvalBed(t)
	// Sixty characters of text put the signature's length cut inside the secret.
	for name, secret := range map[string]string{
		"alpha": "https://svc:hunter2SuperSecretValue@db.example.com/path",
		"bravo": "ya29.a0AfH6SMBhunter2hunter2hunter2hunter2",
		"delta": "password=hunter2SuperSecretValue",
	} {
		bed.accept(bed.deadLetter(name, bed.h.org, strings.Repeat(name+" ", 10)+secret), map[string]any{"evalConsent": true})
	}
	for name, secret := range map[string]string{
		"header": `{"name":"Authorization","value":"ApiKey hunter2"}`, "list": `["x-api-key","hunter2"]`,
	} {
		bed.accept(bed.deadLetter(name, bed.h.org, name+" rejected "+secret), map[string]any{"evalConsent": true})
	}
	const link = "https://api.example.com/v1?api_key=hunter2"
	bed.accept(bed.deadLetter("charlie", bed.h.org, "refused "+link), map[string]any{"evalConsent": true, "comment": "see " + link})
	dataset, count := bed.dataset("secrets")
	if count != 6 {
		t.Fatalf("the readable part must remain usable: %d", count)
	}
	assertClean := func(label, text string) {
		t.Helper()
		if !strings.Contains(text, "alpha alpha") {
			t.Errorf("%s lost the readable signature: %s", label, text)
		}
		for _, part := range []string{"hunter", "svc:", "ya29"} {
			if strings.Contains(text, part) {
				t.Errorf("%s holds part of a secret (%q): %s", label, part, text)
			}
		}
	}
	var stored string
	if err := bed.pool.QueryRow(t.Context(), `SELECT string_agg(failure_signature || '|' || input_context, '|') FROM eval_examples WHERE dataset_id = $1`,
		dataset).Scan(&stored); err != nil {
		t.Fatalf("read examples: %v", err)
	}
	assertClean("stored row", stored)

	// Rows stored before the write-time scrub are cleaned on the way out.
	bed.exec(`INSERT INTO eval_examples (id, org_id, dataset_id, source_feedback_id, failure_signature, expected_approach_label, suggestion_mode)
		VALUES ($1, $2, $3, 'old', 'older failure password=hunter2', 'add_retry', 'ai')`, "old-"+dataset, bed.h.org, dataset)
	detail, _ := json.Marshal(bed.h.call("GET", "/eval/datasets/"+dataset, nil, "").body)
	assertClean("dataset", string(detail))
	export, _ := json.Marshal(bed.h.call("GET", "/eval/datasets/"+dataset+"/export?format=json", nil, "").body)
	assertClean("export", string(export))
	res, prompts := bed.run(dataset, "string_equality")
	if res.status != 200 || len(prompts) != 7 {
		t.Fatalf("run: %d %+v prompts=%v", res.status, res.body, prompts)
	}
	assertClean("prompt", strings.Join(prompts, "|"))
}

// Each cause needs its own fix, so none may hide another on a token URL.
func TestNetworkFailuresOnATokenURLStayApart(t *testing.T) {
	bed := newEvalBed(t)
	for name, failure := range map[string]struct{ cause, fix string }{
		"refused": {"dial tcp 10.0.0.1:443: connect: connection refused", "add_retry"},
		"dns":     {"dial tcp: lookup auth.example.com: no such host", "fix_url"},
		"tls":     {"tls: failed to verify certificate: x509: certificate has expired", "other"},
	} {
		message := `Post "https://auth.example.com/oauth/token": ` + failure.cause
		bed.accept(bed.deadLetter(name, bed.h.org, message), map[string]any{"evalConsent": true, "approachLabel": failure.fix})
	}
	// The length cut falls inside these two causes.
	for name, cause := range map[string]string{"lost": "http2: client connection lost", "idle": "http: server closed idle connection"} {
		message := `Post "https://login.example.com/common/tenant/oauth2/v2.0/token": ` + cause
		bed.accept(bed.deadLetter(name, bed.h.org, message), map[string]any{"evalConsent": true, "approachLabel": "add_retry"})
	}
	dataset, count := bed.dataset("token-url")
	if count != 5 {
		t.Fatalf("five different failures must give five examples: %d", count)
	}
	fixes := map[string]string{}
	for _, item := range bed.h.call("GET", "/eval/datasets/"+dataset, nil, "").body["examples"].([]any) {
		example := item.(map[string]any)
		fixes[example["failureSignature"].(string)] = example["expectedApproachLabel"].(string)
	}
	want := map[string]string{
		"Network timeout on http node": "add_retry", "DNS lookup failed on http node": "fix_url",
		`Post "https://auth.example.com/oauth/token": tls: failed to verify certificate:`: "other",
		`Post "https://login.example.com/common/tenant/oauth2/v2.0/token": http2: client`: "add_retry",
		`Post "https://login.example.com/common/tenant/oauth2/v2.0/token": http: server`:  "add_retry",
	}
	if !maps.Equal(fixes, want) {
		t.Fatalf("examples = %v, want %v", fixes, want)
	}
	if _, prompts := bed.run(dataset, "string_equality"); len(prompts) != 5 {
		t.Fatalf("each cause must reach the provider: %v", prompts)
	}
}

// Messages that list field names must not merge because one of them is a password.
func TestFailuresThatListNamesStayApart(t *testing.T) {
	bed := newEvalBed(t)
	want := map[string]bool{}
	for index, failure := range []struct{ message, signature string }{
		{`required properties 'password', 'username' are missing`, `required properties 'password', 'username' are missing`},
		{`required properties 'password', 'region' are missing`, `required properties 'password', 'region' are missing`},
		{`Unsupported auth type, expected "api_key", "oauth" or "basic": field is empty`, `Unsupported auth type, expected "api_key", "oauth" or "basic": field is empty`},
		{`Unsupported auth type, expected "api_key", "oauth" or "basic": got "saml"`, `Unsupported auth type, expected "api_key", "oauth" or "basic"[redacted]`},
	} {
		want[failure.signature] = true
		bed.accept(bed.deadLetter(fmt.Sprint("list", index), bed.h.org, failure.message), map[string]any{"evalConsent": true})
	}
	dataset, _ := bed.dataset("lists")
	got := map[string]bool{}
	for _, item := range bed.h.call("GET", "/eval/datasets/"+dataset, nil, "").body["examples"].([]any) {
		got[item.(map[string]any)["failureSignature"].(string)] = true
	}
	if !maps.Equal(got, want) {
		t.Fatalf("examples = %v, want %v", got, want)
	}
}
