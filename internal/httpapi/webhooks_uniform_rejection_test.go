package httpapi

import (
	"bytes"
	"io"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"strings"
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

func TestPagerDutyPrecheckRejectsBeforeBodyOrDB(t *testing.T) {
	// Nil pool proves precheck rejects before touching PostgreSQL; trackingReader
	// proves zero bytes are read from r.Body on missing/malformed headers.
	var logs bytes.Buffer
	prev := slog.Default()
	slog.SetDefault(slog.New(slog.NewJSONHandler(&logs, nil)))
	t.Cleanup(func() { slog.SetDefault(prev) })

	server := &V1Server{}
	for _, headerVal := range []string{"", "v1=short", "v2=" + strings.Repeat("a", 64)} {
		logs.Reset()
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
		if !strings.Contains(logs.String(), `"reason":"precheck_failed"`) {
			t.Fatalf("header %q: rejection reason not logged: %s", headerVal, logs.String())
		}
		if headerVal != "" && strings.Contains(logs.String(), headerVal) {
			t.Fatalf("header %q: signature header leaked into logs: %s", headerVal, logs.String())
		}
	}
}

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
