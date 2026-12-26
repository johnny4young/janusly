package httpkit

import (
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"testing"
)

func TestInternalErrorRedactionIsEnforcedAcrossEncoders(t *testing.T) {
	leaked := Result{
		Status:            http.StatusBadRequest,
		Code:              "internal_error",
		Message:           "pq: password authentication failed for user postgres",
		Params:            map[string]any{"sql": "SELECT secret FROM credentials"},
		Data:              map[string]any{"leak": true},
		UnversionedExtras: map[string]any{"secret": "sk-live-123"},
	}

	t.Run("unversioned", func(t *testing.T) {
		rec := httptest.NewRecorder()
		WriteUnversioned(rec, leaked)
		if rec.Code != http.StatusInternalServerError {
			t.Fatalf("status = %d, want 500", rec.Code)
		}
		var body map[string]any
		if err := json.Unmarshal(rec.Body.Bytes(), &body); err != nil {
			t.Fatal(err)
		}
		if body["error"] != "Internal error" || body["code"] != "internal_error" {
			t.Fatalf("unexpected error envelope: %+v", body)
		}
		if _, hasParams := body["params"]; hasParams {
			t.Fatalf("internal_error must strip params: %+v", body)
		}
		if _, hasSecret := body["secret"]; hasSecret {
			t.Fatalf("internal_error must strip UnversionedExtras: %+v", body)
		}
		if _, hasLeak := body["leak"]; hasLeak {
			t.Fatalf("internal_error must strip Data: %+v", body)
		}
	})

	t.Run("versioned", func(t *testing.T) {
		rec := httptest.NewRecorder()
		WriteVersioned(rec, "req-123", leaked)
		if rec.Code != http.StatusInternalServerError {
			t.Fatalf("status = %d, want 500", rec.Code)
		}
		if rec.Header().Get("X-Request-Id") != "req-123" {
			t.Fatalf("X-Request-Id = %q, want req-123", rec.Header().Get("X-Request-Id"))
		}
		var body map[string]any
		if err := json.Unmarshal(rec.Body.Bytes(), &body); err != nil {
			t.Fatal(err)
		}
		errObj, _ := body["error"].(map[string]any)
		if body["apiVersion"] != "v1" || body["requestId"] != "req-123" ||
			errObj["code"] != "internal_error" || errObj["message"] != "Internal error" {
			t.Fatalf("unexpected v1 error envelope: %+v", body)
		}
		if _, hasParams := errObj["params"]; hasParams {
			t.Fatalf("v1 internal_error must strip params: %+v", errObj)
		}
	})
}

func TestWriteEncodersPreserveStatusRetryAfterAndExtras(t *testing.T) {
	t.Run("retry-after and extras unversioned", func(t *testing.T) {
		rec := httptest.NewRecorder()
		res := Error(http.StatusTooManyRequests, "rate_limited", "slow down", map[string]any{"retryAfterSec": 12})
		res.RetryAfterSec = 12
		res.UnversionedExtras = map[string]any{"retryAfterSec": 12}
		WriteUnversioned(rec, res)
		if rec.Code != http.StatusTooManyRequests || rec.Header().Get("Retry-After") != "12" {
			t.Fatalf("status=%d retry-after=%q", rec.Code, rec.Header().Get("Retry-After"))
		}
		var body map[string]any
		if err := json.Unmarshal(rec.Body.Bytes(), &body); err != nil {
			t.Fatal(err)
		}
		if body["retryAfterSec"] != float64(12) {
			t.Fatalf("expected UnversionedExtras merged: %+v", body)
		}
	})

	t.Run("versioned 202 accepted", func(t *testing.T) {
		rec := httptest.NewRecorder()
		WriteVersioned(rec, "req-202", Result{Status: http.StatusAccepted, Data: map[string]any{"runId": "r-1"}})
		if rec.Code != http.StatusAccepted {
			t.Fatalf("status = %d, want 202", rec.Code)
		}
		var body map[string]any
		if err := json.Unmarshal(rec.Body.Bytes(), &body); err != nil {
			t.Fatal(err)
		}
		data, _ := body["data"].(map[string]any)
		if data["runId"] != "r-1" {
			t.Fatalf("unexpected v1 accepted body: %+v", body)
		}
	})
}
