package failcat

import (
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"testing"
)

func TestWireIncludesRefusalAndTruncated(t *testing.T) {
	byClass := map[string]WireCase{}
	for _, tc := range Wire() {
		byClass[tc.WantClass] = tc
	}
	refusal, ok := byClass["refusal"]
	if !ok || refusal.Status != http.StatusOK || !json.Valid([]byte(refusal.Body)) {
		t.Fatalf("wire catalog missing valid refusal case: %+v", refusal)
	}
	truncated, ok := byClass["truncated"]
	if !ok || truncated.Status != http.StatusOK || truncated.ResponseFormat != "json" || !json.Valid([]byte(truncated.Body)) {
		t.Fatalf("wire catalog missing valid truncated case: %+v", truncated)
	}

	if !json.Valid([]byte(RefusalEnvelope(""))) || !json.Valid([]byte(RefusalEnvelope("cyber"))) {
		t.Fatal("RefusalEnvelope must always emit valid JSON")
	}
	if !json.Valid([]byte(TruncatedEnvelope(`{"a":"b"`))) {
		t.Fatal("TruncatedEnvelope must emit valid JSON")
	}

	rec := httptest.NewRecorder()
	Handler(refusal)(rec, httptest.NewRequest(http.MethodPost, "/v1/messages", nil))
	if rec.Code != http.StatusOK || rec.Body.String() != refusal.Body {
		t.Fatalf("handler mismatch: code=%d body=%q", rec.Code, rec.Body.String())
	}
}
