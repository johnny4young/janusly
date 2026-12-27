package httpkit

import (
	"encoding/json"
	"net/http"
	"testing"
	"time"

	"github.com/jackc/pgx/v5/pgtype"
)

func TestNullProjectorsAndStrings(t *testing.T) {
	if got := TextOrNull(pgtype.Text{}); got != nil {
		t.Fatalf("TextOrNull(invalid) = %v, want nil", got)
	}
	if got := TextOrNull(pgtype.Text{String: "", Valid: true}); got != "" {
		t.Fatalf("TextOrNull(valid empty) = %v, want empty string", got)
	}
	if got := NonEmptyTextOrNull(pgtype.Text{String: "", Valid: true}); got != nil {
		t.Fatalf("NonEmptyTextOrNull(valid empty) = %v, want nil", got)
	}
	if got := NonEmptyTextOrNull(pgtype.Text{String: "parent-1", Valid: true}); got != "parent-1" {
		t.Fatalf("NonEmptyTextOrNull(valid) = %v, want parent-1", got)
	}

	instant := time.Date(2026, 9, 15, 10, 20, 30, 123456000, time.FixedZone("UTC+2", 2*3600))
	if got := TimeOrNull(nil); got != nil {
		t.Fatalf("TimeOrNull(nil) = %v, want nil", got)
	}
	if got := TimeOrNull(&instant); got != "2026-09-15T08:20:30.123Z" {
		t.Fatalf("TimeOrNull = %v, want 2026-09-15T08:20:30.123Z", got)
	}
	if got := FormatTimeOrNull(nil, time.RFC3339); got != nil {
		t.Fatalf("FormatTimeOrNull(nil) = %v, want nil", got)
	}
	if got := FormatTimeOrNull(&instant, time.RFC3339); got != "2026-09-15T08:20:30Z" {
		t.Fatalf("FormatTimeOrNull(RFC3339) = %v, want 2026-09-15T08:20:30Z", got)
	}
	if got := FormatTimeOrNull(&instant, time.RFC3339Nano); got != "2026-09-15T08:20:30.123456Z" {
		t.Fatalf("FormatTimeOrNull(RFC3339Nano) = %v, want 2026-09-15T08:20:30.123456Z", got)
	}

	if got := string(NormalizedRaw(nil)); got != "null" {
		t.Fatalf("NormalizedRaw(nil) = %q, want null", got)
	}
	if got := string(NormalizedRaw(json.RawMessage(`{"ok":true}`))); got != `{"ok":true}` {
		t.Fatalf("NormalizedRaw(object) = %q", got)
	}

	empty := NonNilStrings(nil)
	if empty == nil || len(empty) != 0 {
		t.Fatalf("NonNilStrings(nil) = %#v, want non-nil empty slice", empty)
	}
	values := []string{"a", "b"}
	if got := NonNilStrings(values); len(got) != 2 || got[0] != "a" || got[1] != "b" {
		t.Fatalf("NonNilStrings(values) = %#v", got)
	}

	res := InternalError()
	if res.Status != http.StatusInternalServerError || res.Code != "internal_error" || res.Message != "Internal error" || res.Params != nil {
		t.Fatalf("InternalError() = %+v", res)
	}
}
