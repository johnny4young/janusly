package httpapi

import (
	"bytes"
	"encoding/json"
	"io"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/johnny4young/janusly/internal/webhookproviders"
)

func pagerDutySigHeaders(vals ...string) http.Header {
	h := http.Header{}
	for _, v := range vals {
		h.Add("X-PagerDuty-Signature", v)
	}
	return h
}

func TestPrecheckPagerDutySignatureHeader(t *testing.T) {
	validHex := strings.Repeat("a", 64)
	validUpperHex := strings.Repeat("A", 64)

	cases := []struct {
		name    string
		headers http.Header
		wantErr bool
	}{
		{name: "missing", headers: http.Header{}, wantErr: true},
		{name: "empty", headers: pagerDutySigHeaders(""), wantErr: true},
		{name: "duplicate", headers: pagerDutySigHeaders("v1="+validHex, "v1="+validHex), wantErr: true},
		{name: "wrong_prefix", headers: pagerDutySigHeaders("v2=" + validHex), wantErr: true},
		{name: "short_hex", headers: pagerDutySigHeaders("v1=abcdef"), wantErr: true},
		{name: "non_hex", headers: pagerDutySigHeaders("v1=" + strings.Repeat("z", 64)), wantErr: true},
		{name: "single_v1_lower", headers: pagerDutySigHeaders("v1=" + validHex), wantErr: false},
		{name: "single_v1_upper", headers: pagerDutySigHeaders("v1=" + validUpperHex), wantErr: false},
		{name: "multi_v1_rotation", headers: pagerDutySigHeaders("v1=bad,v1=" + validHex), wantErr: false},
		{name: "multi_version_with_valid_v1", headers: pagerDutySigHeaders("v2=future-token,v1=" + validHex), wantErr: false},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			err := precheckPagerDutySignatureHeader(tc.headers)
			if (err != nil) != tc.wantErr {
				t.Fatalf("precheckPagerDutySignatureHeader(%v) err=%v wantErr=%v", tc.headers, err, tc.wantErr)
			}
		})
	}
}

// captureWebhookRejectionLogs routes slog to a buffer and returns a reader of
// what was logged since the last call.
func captureWebhookRejectionLogs(t *testing.T) func() string {
	t.Helper()
	var mu sync.Mutex
	var buf bytes.Buffer
	prev := slog.Default()
	slog.SetDefault(slog.New(slog.NewJSONHandler(lockedWriter{mu: &mu, w: &buf}, &slog.HandlerOptions{Level: slog.LevelDebug})))
	t.Cleanup(func() { slog.SetDefault(prev) })
	return func() string {
		mu.Lock()
		defer mu.Unlock()
		out := buf.String()
		buf.Reset()
		return out
	}
}

// rejectionLogLevel returns the level of the logged rejection with reason, or ""
// when none was logged.
func rejectionLogLevel(logged, reason string) string {
	for line := range strings.Lines(logged) {
		var entry struct {
			Level  string `json:"level"`
			Reason string `json:"reason"`
		}
		if json.Unmarshal([]byte(line), &entry) == nil && entry.Reason == reason {
			return entry.Level
		}
	}
	return ""
}

type lockedWriter struct {
	mu *sync.Mutex
	w  io.Writer
}

func (l lockedWriter) Write(p []byte) (int, error) {
	l.mu.Lock()
	defer l.mu.Unlock()
	return l.w.Write(p)
}

func TestPagerDutyPrecheckRejectsBeforeBodyOrDB(t *testing.T) {
	// Nil pool proves precheck rejects before touching PostgreSQL; countingReader
	// proves zero bytes are read from r.Body on missing/malformed headers.
	logs := captureWebhookRejectionLogs(t)
	server := &V1Server{}
	for _, headerVal := range []string{"", "v1=short", "v2=" + strings.Repeat("a", 64)} {
		var readBytes int
		body := io.NopCloser(countingReader{r: bytes.NewReader(bytes.Repeat([]byte("x"), 4096)), count: &readBytes})
		req := httptest.NewRequest(http.MethodPost, "/webhooks/pagerduty/wf-1/on_pd", body)
		req.SetPathValue("workflowId", "wf-1")
		req.SetPathValue("nodeId", "on_pd")
		if headerVal != "" {
			req.Header.Set("X-PagerDuty-Signature", headerVal)
		}
		rec := httptest.NewRecorder()
		server.pagerDutyCallbackHandler(rec, req)
		if rec.Code != http.StatusForbidden {
			t.Fatalf("header %q: status=%d want 403", headerVal, rec.Code)
		}
		if readBytes != 0 {
			t.Fatalf("header %q: read %d bytes before precheck rejected", headerVal, readBytes)
		}
		logged := logs()
		if level := rejectionLogLevel(logged, "precheck_failed"); level != "DEBUG" {
			t.Fatalf("header %q: precheck rejection level=%q want DEBUG: %s", headerVal, level, logged)
		}
		if headerVal != "" && strings.Contains(logged, headerVal) {
			t.Fatalf("header %q: signature header leaked into logs: %s", headerVal, logged)
		}
	}
}

func TestWebhookRejectionLogBoundsCallerValues(t *testing.T) {
	logs := captureWebhookRejectionLogs(t)
	long := strings.Repeat("w", 64*1024)
	req := httptest.NewRequest(http.MethodPost, "/webhooks/inbound/x/y/z", strings.NewReader("{}"))
	req.SetPathValue("provider", long)
	req.SetPathValue("workflowId", long)
	req.SetPathValue("nodeId", long)
	(&V1Server{}).inboundWebhookCallbackHandler(httptest.NewRecorder(), req)
	logged := logs()
	if level := rejectionLogLevel(logged, "unknown_provider"); level != "DEBUG" {
		t.Fatalf("unknown provider rejection level=%q want DEBUG: %.200s", level, logged)
	}
	if limit := 2048; len(logged) > limit {
		t.Fatalf("rejection log line is %d bytes, want <= %d", len(logged), limit)
	}
}

func TestPagerDutyBodyReadFailureIsNotLoggedAsTooLarge(t *testing.T) {
	logs := captureWebhookRejectionLogs(t)
	req := httptest.NewRequest(http.MethodPost, "/webhooks/pagerduty/wf-1/on_pd", io.NopCloser(failingReader{}))
	req.SetPathValue("workflowId", "wf-1")
	req.SetPathValue("nodeId", "on_pd")
	req.Header.Set("X-PagerDuty-Signature", "v1="+strings.Repeat("a", 64))
	rec := httptest.NewRecorder()
	(&V1Server{}).pagerDutyCallbackHandler(rec, req)
	if rec.Code != http.StatusInternalServerError {
		t.Fatalf("status=%d want 500", rec.Code)
	}
	if logged := logs(); rejectionLogLevel(logged, "body_read_failed") != "DEBUG" {
		t.Fatalf("read failure must log reason body_read_failed at DEBUG: %s", logged)
	}
}

type failingReader struct{}

func (failingReader) Read([]byte) (int, error) { return 0, io.ErrUnexpectedEOF }

type countingReader struct {
	r     io.Reader
	count *int
}

func (c countingReader) Read(p []byte) (int, error) {
	n, err := c.r.Read(p)
	*c.count += n
	return n, err
}

// Benchmark 1: Missing or malformed X-PagerDuty-Signature header is rejected by
// precheck before reading a 2 MiB body or touching PostgreSQL.
func BenchmarkWebhookPagerDutyMissingOrMalformedHeader(b *testing.B) {
	prev := slog.Default()
	slog.SetDefault(slog.New(slog.DiscardHandler))
	b.Cleanup(func() { slog.SetDefault(prev) })

	server := &V1Server{}
	largePayload := bytes.Repeat([]byte("a"), pagerDutyWebhookBodyMaxBytes)
	b.ReportAllocs()
	b.ResetTimer()
	for b.Loop() {
		req := httptest.NewRequest(http.MethodPost, "/webhooks/pagerduty/wf-bench/on_pd", bytes.NewReader(largePayload))
		req.SetPathValue("workflowId", "wf-bench")
		req.SetPathValue("nodeId", "on_pd")
		req.Header.Set("X-PagerDuty-Signature", "v1=malformed")
		rec := httptest.NewRecorder()
		server.pagerDutyCallbackHandler(rec, req)
		if rec.Code != http.StatusForbidden {
			b.Fatalf("unexpected status %d", rec.Code)
		}
	}
}

// Benchmark 2: Baseline per-request cost for well-formed but invalid signatures
// across both inbound (GitHub) and PagerDuty verification paths.
func BenchmarkWebhookBadWellFormedSignature(b *testing.B) {
	payload := []byte(`{"event":{"id":"evt-1","event_type":"incident.triggered","data":{"id":"PINC1"}}}`)
	secret := "bench-webhook-signing-secret"
	badHex := strings.Repeat("a", 64)

	b.Run("pagerduty", func(b *testing.B) {
		h := pagerDutySigHeaders("v1=" + badHex)
		raw := string(payload)
		b.ReportAllocs()
		b.ResetTimer()
		for b.Loop() {
			if precheckPagerDutySignatureHeader(h) != nil {
				b.Fatal("precheck failed")
			}
			if verifyPagerDutySignature(raw, h.Get("X-PagerDuty-Signature"), secret) {
				b.Fatal("bad signature verified")
			}
		}
	})

	b.Run("inbound_github", func(b *testing.B) {
		adapter, ok := webhookproviders.Get("github")
		if !ok {
			b.Fatal("github adapter missing")
		}
		h := http.Header{}
		h.Set("X-Hub-Signature-256", "sha256="+badHex)
		h.Set("X-GitHub-Event", "push")
		now := time.Now().UTC()
		b.ReportAllocs()
		b.ResetTimer()
		for b.Loop() {
			if adapter.Precheck(h) != nil {
				b.Fatal("precheck failed")
			}
			if adapter.Verify(h, payload, secret, now) == nil {
				b.Fatal("bad signature verified")
			}
		}
	})
}

// Benchmark 3: Quantifies the explicit trade-off of reading the bounded 2 MiB
// body after a syntactically valid precheck and before database lookup so 413
// cannot act as a workflow-existence oracle (edge rate limiting bounds floods).
func BenchmarkWebhookNonexistentWorkflowLargeBody(b *testing.B) {
	largePayload := bytes.Repeat([]byte("b"), pagerDutyWebhookBodyMaxBytes)
	validHeader := "v1=" + strings.Repeat("a", 64)
	b.ReportAllocs()
	b.ResetTimer()
	for b.Loop() {
		req := httptest.NewRequest(http.MethodPost, "/webhooks/pagerduty/wf-nonexistent/on_pd", bytes.NewReader(largePayload))
		req.Header.Set("X-PagerDuty-Signature", validHeader)
		rec := httptest.NewRecorder()
		if precheckPagerDutySignatureHeader(req.Header) != nil {
			b.Fatal("precheck failed")
		}
		raw, ok := readRawBody(rec, req, pagerDutyWebhookBodyMaxBytes)
		if !ok || len(raw) != len(largePayload) {
			b.Fatalf("readRawBody ok=%v len=%d", ok, len(raw))
		}
	}
}
