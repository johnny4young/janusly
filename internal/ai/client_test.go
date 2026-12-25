package ai

import (
	"context"
	"encoding/json"
	"errors"
	"math"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"unicode/utf8"

	"go.opentelemetry.io/otel"
	"go.opentelemetry.io/otel/propagation"
	sdktrace "go.opentelemetry.io/otel/sdk/trace"
	"go.opentelemetry.io/otel/sdk/trace/tracetest"

	"github.com/johnny4young/janusly/internal/ai/failcat"
	"github.com/johnny4young/janusly/internal/usage"
)

type roundTripFunc func(*http.Request) (*http.Response, error)

func (fn roundTripFunc) RoundTrip(request *http.Request) (*http.Response, error) {
	return fn(request)
}

func fakeProvider(t *testing.T, body string) *httptest.Server {
	t.Helper()
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		w.WriteHeader(http.StatusOK)
		_, _ = w.Write([]byte(body))
	}))
	t.Cleanup(server.Close)
	return server
}

const successBody = `{"id":"msg_1","type":"message","role":"assistant",
"model":"claude-haiku-4-5-20251001",
"content":[{"type":"text","text":"hola desde el simulador"}],
"stop_reason":"end_turn",
"usage":{"input_tokens":10,"output_tokens":5,"cache_read_input_tokens":2,"cache_creation_input_tokens":1}}`

func TestGenerateTextRejectsInvalidProviderUsageAccounting(t *testing.T) {
	for name, usage := range map[string]string{
		"negative":          `{"input_tokens":-1,"output_tokens":5}`,
		"quantity overflow": `{"input_tokens":2147483647,"output_tokens":1}`,
	} {
		t.Run(name, func(t *testing.T) {
			body := `{"id":"msg_bad","type":"message","role":"assistant","model":"claude-haiku-4-5-20251001",` +
				`"content":[{"type":"text","text":"bad"}],"stop_reason":"end_turn","usage":` + usage + `}`
			server := fakeProvider(t, body)
			result, aiErr := New(Config{APIKey: "test-key", BaseURL: server.URL}).GenerateText(
				context.Background(), GenerateTextInput{Prompt: "hello"},
			)
			if result != nil || aiErr == nil || aiErr.Class != "unknown" ||
				aiErr.Message != "provider returned invalid usage accounting" {
				t.Fatalf("invalid usage was accepted: result=%+v err=%+v", result, aiErr)
			}
		})
	}
}

// The SDK error matrix: every failure mode classifies into the stable
// AIError vocabulary — never a raw SDK error, never a panic.
func TestGenerateTextClassifiesEveryFailure(t *testing.T) {
	// The shared failure catalog drives this suite — adding a case there
	// exercises the chokepoint here automatically.
	for _, tc := range failcat.Wire() {
		t.Run(tc.Name, func(t *testing.T) {
			var baseURL string
			if tc.Status == 0 {
				baseURL = "http://127.0.0.1:1"
			} else {
				server := httptest.NewServer(failcat.Handler(tc))
				t.Cleanup(server.Close)
				baseURL = server.URL
			}
			client := New(Config{APIKey: "test-key", BaseURL: baseURL, TimeoutMs: 300})
			result, aiErr := client.GenerateText(context.Background(), GenerateTextInput{
				Prompt: "hi", ResponseFormat: tc.ResponseFormat,
			})
			if result != nil || aiErr == nil {
				t.Fatalf("must fail classified: %+v %v", result, aiErr)
			}
			// network_dead may race the client timeout — both classes are
			// honest for a dead endpoint.
			deadRace := tc.Name == "network_dead" && aiErr.Class == "timeout"
			if aiErr.Class != tc.WantClass && !deadRace {
				t.Fatalf("class: want %s got %s (%s)", tc.WantClass, aiErr.Class, aiErr.Message)
			}
		})
	}

	// Network: a dead endpoint (nothing listening).
	client := New(Config{APIKey: "k", BaseURL: "http://127.0.0.1:1", TimeoutMs: 500})
	if _, aiErr := client.GenerateText(context.Background(), GenerateTextInput{Prompt: "x"}); aiErr == nil ||
		(aiErr.Class != "network" && aiErr.Class != "timeout") {
		t.Fatalf("dead endpoint must classify network/timeout: %+v", aiErr)
	}

	// No API key: class no_client without ever dialing.
	unconfigured := New(Config{})
	if unconfigured.Configured() {
		t.Fatal("empty key must read unconfigured")
	}
	if _, aiErr := unconfigured.GenerateText(context.Background(), GenerateTextInput{Prompt: "x"}); aiErr == nil || aiErr.Class != "no_client" {
		t.Fatalf("no key must be no_client: %+v", aiErr)
	}

	// A foreign provider hint is an invalid request, not a dial.
	hinted := New(Config{APIKey: "k", BaseURL: "http://127.0.0.1:1"})
	if _, aiErr := hinted.GenerateText(context.Background(), GenerateTextInput{
		Prompt: "x", ModelHint: "openai/gpt-4o",
	}); aiErr == nil || aiErr.Class != "invalid_request" {
		t.Fatalf("foreign provider hint: %+v", aiErr)
	}
	for _, invalid := range []string{
		"anthropic/CLAUDE-HAIKU", "anthropic/claude/haiku", "claude haiku",
		strings.Repeat("a", MaxModelIDBytes+1),
	} {
		if _, aiErr := hinted.GenerateText(context.Background(), GenerateTextInput{
			Prompt: "x", ModelHint: invalid,
		}); aiErr == nil || aiErr.Class != "invalid_request" || len(aiErr.Error()) > 200 {
			preview := invalid[:min(len(invalid), 40)]
			t.Fatalf("invalid model hint %q was not rejected with a bounded error: %+v", preview, aiErr)
		}
	}
	invalidConfigured := New(Config{
		APIKey: "k", Model: strings.Repeat("a", MaxModelIDBytes+1), BaseURL: "http://127.0.0.1:1",
	})
	if _, aiErr := invalidConfigured.GenerateText(context.Background(), GenerateTextInput{Prompt: "x"}); aiErr == nil || aiErr.Class != "invalid_request" {
		t.Fatalf("invalid configured model must fail before egress: %+v", aiErr)
	}

	// An unpriced real model is rejected before any paid/provider request.
	calls := 0
	server := httptest.NewServer(http.HandlerFunc(func(http.ResponseWriter, *http.Request) { calls++ }))
	t.Cleanup(server.Close)
	unpriced := New(Config{APIKey: "k", BaseURL: server.URL})
	if _, aiErr := unpriced.GenerateText(context.Background(), GenerateTextInput{
		Prompt: "x", ModelHint: "claude-unknown-future",
	}); aiErr == nil || aiErr.Class != "invalid_request" || calls != 0 {
		t.Fatalf("unpriced model must fail before provider: err=%+v calls=%d", aiErr, calls)
	}
}

func TestNormalizeModelID(t *testing.T) {
	if got, ok := NormalizeModelID("  claude-sonnet-5  "); !ok || got != "claude-sonnet-5" {
		t.Fatalf("valid model id: got=%q ok=%v", got, ok)
	}
	for _, value := range []string{
		"", "CLAUDE-SONNET-5", "claude/sonnet", "claude sonnet",
		"claude.sonnet-5", "claude_sonnet-5", "claude--sonnet-5", "claude-sonnet-5-",
		strings.Repeat("x", MaxModelIDBytes+1),
	} {
		if got, ok := NormalizeModelID(value); ok {
			t.Fatalf("invalid model id accepted: input=%q got=%q", value[:min(len(value), 40)], got)
		}
	}
}

func TestGenerateTextSendsLowEffortOnlyToModelsThatAcceptIt(t *testing.T) {
	const thinkingFirstBody = `{"id":"msg_t","type":"message","role":"assistant","model":"claude-haiku-5-5",` +
		`"content":[{"type":"thinking","thinking":"","signature":"sig"},{"type":"text","text":"0.8"}],` +
		`"stop_reason":"end_turn","usage":{"input_tokens":3,"output_tokens":9}}`
	for _, tc := range []struct {
		hint       string
		wantEffort string
	}{
		{hint: "", wantEffort: "low"},
		{hint: "claude-opus-5-5", wantEffort: "low"},
		{hint: "claude-haiku-4-5-20251001"},
		{hint: "claude-sonnet-4-5"},
	} {
		t.Run(tc.hint, func(t *testing.T) {
			var sent struct {
				OutputConfig *struct {
					Effort string `json:"effort"`
				} `json:"output_config"`
			}
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				if err := json.NewDecoder(r.Body).Decode(&sent); err != nil {
					t.Errorf("decode request: %v", err)
				}
				w.Header().Set("Content-Type", "application/json")
				_, _ = w.Write([]byte(thinkingFirstBody))
			}))
			t.Cleanup(server.Close)
			result, aiErr := New(Config{APIKey: "k", BaseURL: server.URL}).GenerateText(
				context.Background(), GenerateTextInput{Prompt: "score", ModelHint: tc.hint},
			)
			if aiErr != nil || result.Text != "0.8" {
				t.Fatalf("thinking-first reply: result=%+v err=%+v", result, aiErr)
			}
			got := ""
			if sent.OutputConfig != nil {
				got = sent.OutputConfig.Effort
			}
			if got != tc.wantEffort {
				t.Fatalf("effort = %q, want %q", got, tc.wantEffort)
			}
		})
	}
}

// The success path surfaces text, usage (cache counts included), latency,
// and the resolved provider/model — with model hints honored.
func TestGenerateTextSuccessShape(t *testing.T) {
	server := fakeProvider(t, successBody)
	client := New(Config{APIKey: "test-key", BaseURL: server.URL, ProviderSimulated: true})
	result, aiErr := client.GenerateText(context.Background(), GenerateTextInput{
		System: "eres breve", Prompt: "saluda", ModelHint: "anthropic/claude-haiku-4-5-20251001",
		CacheSystemPrompt: true,
	})
	if aiErr != nil {
		t.Fatalf("success path: %v", aiErr)
	}
	if result.Text != "hola desde el simulador" || result.Provider != "anthropic" ||
		result.Model != "claude-haiku-4-5-20251001" || result.FinishReason != "end_turn" {
		t.Fatalf("result shape: %+v", result)
	}
	if result.Usage.InputTokens != 10 || result.Usage.OutputTokens != 5 ||
		result.Usage.TotalTokens != 18 || result.Usage.CachedInputTokens != 2 ||
		result.Usage.CacheCreationInputTokens != 1 {
		t.Fatalf("usage passthrough: %+v", result.Usage)
	}
	if !result.ProviderSimulated {
		t.Fatal("declared simulator must mark providerSimulated")
	}
	if result.LatencyMs < 0 {
		t.Fatalf("latency: %d", result.LatencyMs)
	}
}

func TestGenerateTextAppliesLongContextTierToRecordedBudgetCost(t *testing.T) {
	const longPromptBody = `{"id":"msg_long","type":"message","role":"assistant",` +
		`"model":"claude-haiku-5-5","content":[{"type":"text","text":"ok"}],` +
		`"stop_reason":"end_turn",` +
		`"usage":{"input_tokens":50000,"output_tokens":2000,"cache_read_input_tokens":40000,"cache_creation_input_tokens":20000}}`

	var records []usage.Record
	usage.SetRecorder(func(_ context.Context, record usage.Record) error {
		records = append(records, record)
		return nil
	})
	t.Cleanup(func() { usage.SetRecorder(nil) })

	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(longPromptBody))
	}))
	t.Cleanup(server.Close)
	client := New(Config{APIKey: "test-key", BaseURL: server.URL})
	result, aiErr := client.GenerateText(t.Context(), GenerateTextInput{
		Prompt:  "long",
		Context: CallContext{OrgID: "org-budget", WorkflowID: "wf-long"},
	})
	if aiErr != nil {
		t.Fatalf("long prompt call failed: %v", aiErr)
	}
	// Prompt tokens = 50,000 + 20,000 + 40,000 = 110,000 (> 100,000): all token
	// classes bill at Haiku 5.5's long-context rates ($0.50/$2.50/$0.625/$0.05).
	wantCost := (50_000*0.50 + 20_000*0.625 + 40_000*0.05 + 2_000*2.50) / 1_000_000
	if result.CostUsd == nil || math.Abs(*result.CostUsd-wantCost) > 1e-12 {
		t.Fatalf("result cost = %v, want %.12f", result.CostUsd, wantCost)
	}
	if len(records) != 1 || records[0].CostUsd == nil || math.Abs(*records[0].CostUsd-wantCost) > 1e-12 {
		t.Fatalf("recorded budget usage cost = %+v, want %.12f", records, wantCost)
	}
}

func TestGenerateTextBillsSonnet55WithConfiguredPrice(t *testing.T) {
	const sonnetBody = `{"id":"msg_s55","type":"message","role":"assistant",` +
		`"model":"claude-sonnet-5-5",` +
		`"content":[{"type":"text","text":"ok"}],` +
		`"stop_reason":"end_turn",` +
		`"usage":{"input_tokens":1000,"output_tokens":500,"cache_creation_input_tokens":2000,"cache_read_input_tokens":4000}}`
	server := fakeProvider(t, sonnetBody)
	client := New(Config{APIKey: "test-key", Model: "claude-sonnet-5-5", BaseURL: server.URL})

	result, aiErr := client.GenerateText(t.Context(), GenerateTextInput{Prompt: "hello"})
	if aiErr != nil || result == nil {
		t.Fatalf("sonnet 5.5 call failed: result=%+v err=%+v", result, aiErr)
	}
	if result.Model != "claude-sonnet-5-5" || result.CostUsd == nil {
		t.Fatalf("expected priced sonnet 5.5 result, got %+v", result)
	}
	// 1000×$2 + 2000×$2.50 + 4000×$0.10 + 500×$10, per million = $0.0124.
	if math.Abs(*result.CostUsd-0.0124) > 1e-12 {
		t.Fatalf("sonnet 5.5 CostUsd = %v, want 0.0124", *result.CostUsd)
	}
}

func TestGenerateTextCallOutputLimitCanOnlyNarrowTenantCeiling(t *testing.T) {
	seen := make(chan int, 2)
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var body struct {
			MaxTokens int `json:"max_tokens"`
		}
		if err := json.NewDecoder(r.Body).Decode(&body); err != nil {
			t.Errorf("decode provider request: %v", err)
		}
		seen <- body.MaxTokens
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(successBody))
	}))
	t.Cleanup(server.Close)
	client := New(Config{
		APIKey: "test-key", BaseURL: server.URL, ProviderSimulated: true,
		MaxOutputTokens: 300,
	})

	if _, aiErr := client.GenerateText(t.Context(), GenerateTextInput{
		Prompt: "wide", MaxOutputUnits: 1_000,
	}); aiErr != nil {
		t.Fatalf("wide call: %v", aiErr)
	}
	if _, aiErr := client.GenerateText(t.Context(), GenerateTextInput{
		Prompt: "narrow", MaxOutputUnits: 64,
	}); aiErr != nil {
		t.Fatalf("narrow call: %v", aiErr)
	}
	if got := <-seen; got != 300 {
		t.Fatalf("call hint expanded tenant ceiling: max_tokens=%d", got)
	}
	if got := <-seen; got != 64 {
		t.Fatalf("narrower call limit was not honored: max_tokens=%d", got)
	}
}

func TestGenerateTextRejectsProviderBodyBeforeUnboundedSDKDecode(t *testing.T) {
	server := fakeProvider(t, strings.Repeat(" ", int(providerResponseMaxBytes)+1))
	result, aiErr := New(Config{
		APIKey: "test-key", BaseURL: server.URL, ProviderSimulated: true,
	}).GenerateText(t.Context(), GenerateTextInput{Prompt: "bounded"})
	if result != nil || aiErr == nil || aiErr.Class != "unknown" || aiErr.Message != errProviderResponseTooLarge.Error() {
		t.Fatalf("oversized provider body was not rejected deterministically: result=%+v err=%+v", result, aiErr)
	}
}

func TestGenerateTextRecordsRecoveredProviderPanicOnce(t *testing.T) {
	var records []usage.Record
	usage.SetRecorder(func(_ context.Context, record usage.Record) error {
		records = append(records, record)
		return nil
	})
	t.Cleanup(func() { usage.SetRecorder(nil) })
	client := New(Config{
		APIKey: "test-key", BaseURL: "https://simulator.invalid", ProviderSimulated: true,
		HTTPClient: &http.Client{Transport: roundTripFunc(func(*http.Request) (*http.Response, error) {
			panic("transport exploded")
		})},
	})

	result, aiErr := client.GenerateText(t.Context(), GenerateTextInput{
		Prompt: "trigger", Context: CallContext{OrgID: "org-panic", WorkflowID: "wf-panic"},
	})
	if result != nil || aiErr == nil || aiErr.Class != "unknown" || !strings.Contains(aiErr.Message, "transport exploded") {
		t.Fatalf("provider panic must be classified: result=%+v err=%+v", result, aiErr)
	}
	if len(records) != 1 {
		t.Fatalf("provider panic must emit exactly one usage record: %+v", records)
	}
	record := records[0]
	if record.Mode != "fallback" || record.Provider != "anthropic" || record.Model != DefaultModel ||
		record.WorkflowID != "wf-panic" || !strings.Contains(record.AiError, "transport exploded") {
		t.Fatalf("panic usage record lost attribution: %+v", record)
	}
}

func TestGenerateTextStopReasonRefusal(t *testing.T) {
	for _, tc := range []struct {
		name        string
		category    string
		wantMessage string
	}{
		{name: "with stop_details category", category: "cyber", wantMessage: "provider refused the request (category: cyber)"},
		{name: "without stop_details", category: "", wantMessage: "provider refused the request"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			var records []usage.Record
			usage.SetRecorder(func(_ context.Context, record usage.Record) error {
				records = append(records, record)
				return nil
			})
			t.Cleanup(func() { usage.SetRecorder(nil) })

			requests := 0
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
				requests++
				w.Header().Set("Content-Type", "application/json")
				_, _ = w.Write([]byte(failcat.RefusalEnvelope(tc.category)))
			}))
			t.Cleanup(server.Close)

			client := New(Config{APIKey: "test-key", BaseURL: server.URL, MaxRetries: 2})
			result, aiErr := client.GenerateText(t.Context(), GenerateTextInput{
				Prompt:  "trigger",
				Context: CallContext{OrgID: "org-refusal"},
			})
			if result != nil || aiErr == nil || aiErr.Class != "refusal" || aiErr.Message != tc.wantMessage {
				t.Fatalf("refusal classification: result=%+v err=%+v", result, aiErr)
			}
			if requests != 1 {
				t.Fatalf("refusal must not be retried: requests=%d", requests)
			}
			if len(records) != 1 {
				t.Fatalf("expected one usage record, got %d", len(records))
			}
			rec := records[0]
			if rec.Mode != "fallback" || !strings.HasPrefix(rec.AiError, "refusal: ") ||
				rec.InputTokens == nil || *rec.InputTokens != 12 ||
				rec.OutputTokens == nil || *rec.OutputTokens != 3 ||
				rec.CostUsd == nil || *rec.CostUsd <= 0 {
				t.Fatalf("refusal usage must record fallback with tokens and cost: %+v", rec)
			}
		})
	}
}

func TestGenerateTextStopReasonMaxTokens(t *testing.T) {
	t.Run("free-form marks Truncated without retrying", func(t *testing.T) {
		var records []usage.Record
		usage.SetRecorder(func(_ context.Context, record usage.Record) error {
			records = append(records, record)
			return nil
		})
		t.Cleanup(func() { usage.SetRecorder(nil) })

		requests := 0
		server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
			requests++
			w.Header().Set("Content-Type", "application/json")
			_, _ = w.Write([]byte(failcat.TruncatedEnvelope("partial prose")))
		}))
		t.Cleanup(server.Close)

		client := New(Config{APIKey: "test-key", BaseURL: server.URL, MaxRetries: 2, MaxOutputTokens: 256})
		result, aiErr := client.GenerateText(t.Context(), GenerateTextInput{
			Prompt:  "explain",
			Context: CallContext{OrgID: "org-trunc-text"},
		})
		if aiErr != nil || result == nil || !result.Truncated || result.FinishReason != "max_tokens" ||
			result.AppliedMaxOutputUnits != 256 || result.Text != "partial prose" {
			t.Fatalf("free-form max_tokens result: result=%+v err=%+v", result, aiErr)
		}
		if requests != 1 {
			t.Fatalf("max_tokens must not be retried: requests=%d", requests)
		}
		if len(records) != 1 || records[0].Mode != "ai" {
			t.Fatalf("free-form max_tokens usage: %+v", records)
		}
	})

	t.Run("json response returns classified truncated error and records fallback usage", func(t *testing.T) {
		var records []usage.Record
		usage.SetRecorder(func(_ context.Context, record usage.Record) error {
			records = append(records, record)
			return nil
		})
		t.Cleanup(func() { usage.SetRecorder(nil) })

		requests := 0
		server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
			requests++
			w.Header().Set("Content-Type", "application/json")
			_, _ = w.Write([]byte(failcat.TruncatedEnvelope(`{"name":"cut`)))
		}))
		t.Cleanup(server.Close)

		client := New(Config{APIKey: "test-key", BaseURL: server.URL, MaxRetries: 2, MaxOutputTokens: 512})
		result, aiErr := client.GenerateText(t.Context(), GenerateTextInput{
			Prompt:         "generate",
			ResponseFormat: "json",
			MaxOutputUnits: 256,
			Context:        CallContext{OrgID: "org-trunc-json"},
		})
		if result != nil || aiErr == nil || aiErr.Class != "truncated" ||
			!strings.Contains(aiErr.Message, "256") || strings.Contains(aiErr.Message, "ai.maxOutputUnits") {
			t.Fatalf("json max_tokens classification: result=%+v err=%+v", result, aiErr)
		}
		if requests != 1 {
			t.Fatalf("max_tokens must not be retried: requests=%d", requests)
		}
		if len(records) != 1 {
			t.Fatalf("expected one usage record, got %d", len(records))
		}
		rec := records[0]
		if rec.Mode != "fallback" || !strings.HasPrefix(rec.AiError, "truncated: ") ||
			rec.InputTokens == nil || *rec.InputTokens != 12 ||
			rec.OutputTokens == nil || *rec.OutputTokens != 256 ||
			rec.CostUsd == nil || *rec.CostUsd <= 0 {
			t.Fatalf("truncated json usage must record fallback with tokens and cost: %+v", rec)
		}
	})
}

func TestCompactScrubsAndRuneBoundsProviderErrors(t *testing.T) {
	secret := "sk-ant-abcdefghijklmnopqrstuvwxyz123456"
	got := compact("provider echoed " + secret + " " + strings.Repeat("界", 600))
	if strings.Contains(got, secret) || utf8.RuneCountInString(got) > 500 || !utf8.ValidString(got) {
		t.Fatalf("provider error must be scrubbed and rune-bounded: runes=%d valid=%v value=%q",
			utf8.RuneCountInString(got), utf8.ValidString(got), got)
	}
}

// Nothing outside internal/ai may import the provider SDK — the
// chokepoint rule, enforced by walking every Go source in the module.
func TestOnlyThisPackageImportsTheProviderSDK(t *testing.T) {
	root := filepath.Join("..", "..")
	var offenders []string
	err := filepath.WalkDir(root, func(path string, entry os.DirEntry, err error) error {
		if err != nil {
			return err
		}
		if entry.IsDir() {
			name := entry.Name()
			// `output/` and `artifacts/` are gitignored scratch trees that
			// can hold entire nested checkouts; scanning them would judge
			// another worktree's source as this module's.
			if name == "vendor" || name == ".git" || name == "node_modules" ||
				name == "output" || name == "artifacts" {
				return filepath.SkipDir
			}
			return nil
		}
		if !strings.HasSuffix(path, ".go") {
			return nil
		}
		raw, err := os.ReadFile(path)
		if err != nil {
			return err
		}
		if !strings.Contains(string(raw), `"github.com/anthropics/anthropic-sdk-go`) {
			return nil
		}
		rel, _ := filepath.Rel(root, path)
		if !strings.HasPrefix(filepath.ToSlash(rel), "internal/ai/") {
			offenders = append(offenders, rel)
		}
		return nil
	})
	if err != nil {
		t.Fatalf("walk: %v", err)
	}
	if len(offenders) > 0 {
		t.Fatalf("the provider SDK may only be imported by internal/ai: %v", offenders)
	}
}

func TestTruncatedErrorSuggestsOnlyTheLimitThatApplied(t *testing.T) {
	contextWindow := strings.Replace(failcat.TruncatedEnvelope("cut"), `"max_tokens"`, `"model_context_window_exceeded"`, 1)
	for name, tc := range map[string]struct {
		body              string
		setting, callCap  int
		wants, mustNotSay string
	}{
		"setting below the call cap": {failcat.TruncatedEnvelope("cut"), 256, 2048, "raise ai.maxOutputUnits", "context window"},
		"no call cap":                {failcat.TruncatedEnvelope("cut"), 256, 0, "raise ai.maxOutputUnits", "context window"},
		"call cap below the setting": {failcat.TruncatedEnvelope("cut"), 4096, 2048, "2048-token output limit", "ai.maxOutputUnits"},
		"call cap equal to setting":  {failcat.TruncatedEnvelope("cut"), 4096, 4096, "4096-token output limit", "ai.maxOutputUnits"},
		"context window":             {contextWindow, 256, 0, "context window", "output limit"},
	} {
		t.Run(name, func(t *testing.T) {
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
				w.Header().Set("Content-Type", "application/json")
				_, _ = w.Write([]byte(tc.body))
			}))
			t.Cleanup(server.Close)
			client := New(Config{APIKey: "test-key", BaseURL: server.URL, MaxOutputTokens: tc.setting})
			input := GenerateTextInput{Prompt: "hi", MaxOutputUnits: tc.callCap}
			result, aiErr := client.GenerateText(t.Context(), input)
			if aiErr != nil {
				t.Fatalf("free-form call: %v", aiErr)
			}
			input.ResponseFormat = "json"
			_, jsonErr := client.GenerateText(t.Context(), input)
			for _, got := range []*AIError{result.TruncatedError(0), jsonErr} {
				if got == nil || got.Class != "truncated" || !strings.Contains(got.Message, tc.wants) ||
					strings.Contains(got.Message, tc.mustNotSay) {
					t.Fatalf("message = %+v, want %q without %q", got, tc.wants, tc.mustNotSay)
				}
			}
		})
	}
}

func TestGenerateTextDisablesAnthropicOpenTelemetryAndPropagation(t *testing.T) {
	recorder := tracetest.NewSpanRecorder()
	prevProvider := otel.GetTracerProvider()
	prevPropagator := otel.GetTextMapPropagator()
	provider := sdktrace.NewTracerProvider(sdktrace.WithSpanProcessor(recorder))
	otel.SetTracerProvider(provider)
	otel.SetTextMapPropagator(propagation.TraceContext{})
	t.Cleanup(func() {
		otel.SetTracerProvider(prevProvider)
		otel.SetTextMapPropagator(prevPropagator)
		_ = provider.Shutdown(context.Background())
	})

	var gotTraceparent string
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		gotTraceparent = r.Header.Get("Traceparent")
		w.Header().Set("Content-Type", "application/json")
		w.WriteHeader(http.StatusOK)
		_, _ = w.Write([]byte(successBody))
	}))
	t.Cleanup(server.Close)

	ctx, parent := provider.Tracer("janusly.test").Start(t.Context(), "parent")
	result, aiErr := New(Config{APIKey: "test-key", BaseURL: server.URL}).GenerateText(
		ctx, GenerateTextInput{Prompt: "secret prompt content"},
	)
	parent.End()
	if aiErr != nil || result == nil {
		t.Fatalf("GenerateText failed: result=%+v err=%+v", result, aiErr)
	}

	if gotTraceparent != "" {
		t.Errorf("provider request carried traceparent %q", gotTraceparent)
	}
	// Counting every span also catches an SDK instrumentation scope that gets renamed.
	if spans := recorder.Ended(); len(spans) != 1 {
		t.Errorf("recorded %d spans, want only the parent: %v", len(spans), spans)
	}
}

func TestProviderRequestsIgnoreAnthropicEnvironmentDefaults(t *testing.T) {
	for name, tc := range map[string]struct {
		env, value        string
		baseURL, wantHost string
	}{
		"operator token stays off the simulator": {
			env: "ANTHROPIC_AUTH_TOKEN", value: "dummy-operator-token",
			baseURL: "http://simulator.test", wantHost: "simulator.test",
		},
		"custom headers stay off the simulator": {
			env: "ANTHROPIC_CUSTOM_HEADERS", value: "Authorization: Bearer dummy-header-token",
			baseURL: "http://simulator.test", wantHost: "simulator.test",
		},
		"base URL does not redirect real calls": {
			env: "ANTHROPIC_BASE_URL", value: "http://elsewhere.test", wantHost: "api.anthropic.com",
		},
	} {
		t.Run(name, func(t *testing.T) {
			// Unset, not empty: the SDK treats an empty base URL as a value.
			for _, key := range []string{"ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_BASE_URL",
				"ANTHROPIC_CUSTOM_HEADERS", "ANTHROPIC_PROFILE"} {
				t.Setenv(key, "")
				if err := os.Unsetenv(key); err != nil {
					t.Fatalf("unset %s: %v", key, err)
				}
			}
			t.Setenv("ANTHROPIC_CONFIG_DIR", t.TempDir())
			t.Setenv(tc.env, tc.value)

			var sent *http.Request
			client := New(Config{
				APIKey: "dummy-configured-key", BaseURL: tc.baseURL,
				HTTPClient: &http.Client{Transport: roundTripFunc(func(request *http.Request) (*http.Response, error) {
					sent = request
					return nil, errors.New("stop before the network")
				})},
			})
			_, _ = client.GenerateText(t.Context(), GenerateTextInput{Prompt: "hello"})
			if sent == nil {
				t.Fatal("no provider request was sent")
			}
			if sent.URL.Host != tc.wantHost {
				t.Errorf("request host = %q, want %q", sent.URL.Host, tc.wantHost)
			}
			if got := sent.Header.Get("Authorization"); got != "" {
				t.Errorf("request carried an environment credential: %q", got)
			}
			if got := sent.Header.Get("X-Api-Key"); got != "dummy-configured-key" {
				t.Errorf("X-Api-Key = %q, want the configured key", got)
			}
		})
	}
}
