package executors

import (
	"context"
	"fmt"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

func csvFetch(t *testing.T, input map[string]any) map[string]any {
	t.Helper()
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")
	out, err := NewToolRegistry().Execute(context.Background(), "csv.fetch", input)
	if err != nil {
		t.Fatalf("csv.fetch: %v", err)
	}
	return out
}

func TestCsvFetchBoundedSummary(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		_, _ = fmt.Fprint(w, "id,status\n")
		for i := range 1000 {
			status := "open"
			if i%4 == 0 {
				status = "done"
			}
			_, _ = fmt.Fprintf(w, "%d,%s\n", i, status)
		}
		_, _ = fmt.Fprint(w, "malformed-row-with-one-column\n")
	}))
	defer server.Close()

	out := csvFetch(t, map[string]any{
		"url": server.URL, "sampleRows": float64(5),
		"filter": map[string]any{"status": "open"},
	})
	if out["ok"] != true || out["statusCode"] != 200 {
		t.Fatalf("envelope: %+v", out)
	}
	if out["totalRows"] != 1001 || out["matchedRows"] != 750 || out["malformedRows"] != 1 {
		t.Fatalf("counts: total=%v matched=%v malformed=%v", out["totalRows"], out["matchedRows"], out["malformedRows"])
	}
	sample := out["sampleRows"].([]any)
	if len(sample) != 5 || sample[0].(map[string]any)["status"] != "open" {
		t.Fatalf("sample: %+v", sample)
	}
	headers := out["headers"].([]any)
	if len(headers) != 2 || headers[0] != "id" {
		t.Fatalf("headers: %+v", headers)
	}
}

func TestCsvFetchFailurePaths(t *testing.T) {
	big := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.Header().Set("Transfer-Encoding", "chunked") // no Content-Length pre-check
		for i := range 100_000 {
			_, _ = fmt.Fprintf(w, "%d,x\n", i)
		}
	}))
	defer big.Close()

	// Mid-stream byte-cap abort: partial counts + truncated marker.
	capped := csvFetch(t, map[string]any{"url": big.URL, "maxBytes": float64(16384)})
	if capped["ok"] != false || capped["streamTruncated"] != true {
		t.Fatalf("cap envelope: %+v", capped)
	}
	if capped["totalRows"].(int) == 0 || !strings.Contains(capped["error"].(string), "exceeds maxResponseBytes") {
		t.Fatalf("partial accounting: %+v", capped)
	}

	// Non-2xx still streams the (CSV-shaped) error body.
	failing := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.WriteHeader(http.StatusBadGateway)
		_, _ = fmt.Fprint(w, "error,detail\nupstream,down\n")
	}))
	defer failing.Close()
	bad := csvFetch(t, map[string]any{"url": failing.URL})
	if bad["ok"] != false || bad["statusCode"] != 502 || bad["totalRows"] != 1 || bad["error"] != "HTTP 502" {
		t.Fatalf("non-2xx envelope: %+v", bad)
	}

	// A literal unsupported scheme is rejected by the shared authoring/runtime
	// contract before a network envelope can be mistaken for a provider call.
	_, preErr := NewToolRegistry().Execute(context.Background(), "csv.fetch", map[string]any{
		"url": "ftp://example.com/x.csv",
	})
	if preErr == nil || !strings.Contains(preErr.Error(), "absolute HTTP(S)") {
		t.Fatalf("unsupported scheme validation: %v", preErr)
	}

	// Out-of-range bounds are validation errors, not envelopes.
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")
	_, err := NewToolRegistry().Execute(context.Background(), "csv.fetch",
		map[string]any{"url": big.URL, "sampleRows": float64(501)})
	if err == nil || !strings.Contains(err.Error(), "sampleRows") {
		t.Fatalf("bounds validation: %v", err)
	}

	malformed := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.Header().Set("Transfer-Encoding", "chunked")
		_, _ = fmt.Fprint(w, "id,status\n1,open\n2,\"unterminated")
	}))
	t.Cleanup(malformed.Close)
	decoded := csvFetch(t, map[string]any{"url": malformed.URL})
	if decoded["ok"] != false || decoded["streamTruncated"] != true ||
		!strings.Contains(decoded["error"].(string), "unterminated quoted field") || decoded["totalRows"] != 1 {
		t.Fatalf("stream grammar failure must retain bounded partial evidence: %+v", decoded)
	}
}

func TestCsvFetchDefinitionValidatesPersistedAndResolvedInputs(t *testing.T) {
	registry := NewToolRegistry()
	for _, test := range []struct {
		name  string
		input map[string]any
		want  string
	}{
		{
			name:  "blank URL",
			input: map[string]any{"url": "   "},
			want:  "url must be a non-empty string",
		},
		{
			name:  "fractional sample",
			input: map[string]any{"url": "https://example.com/data.csv", "sampleRows": 1.5},
			want:  "sampleRows must be an integer",
		},
		{
			name:  "non-string header",
			input: map[string]any{"url": "https://example.com/data.csv", "headers": map[string]any{"X-Count": true}},
			want:  `http.headers["X-Count"] must be a string`,
		},
		{
			name:  "header injection",
			input: map[string]any{"url": "https://example.com/data.csv", "headers": map[string]any{"X-Trace": "ok\r\nevil"}},
			want:  "valid bounded HTTP names and values",
		},
		{
			name:  "non-string filter",
			input: map[string]any{"url": "https://example.com/data.csv", "filter": map[string]any{"status": true}},
			want:  "string values",
		},
	} {
		t.Run(test.name, func(t *testing.T) {
			if err := registry.ValidateInput("csv.fetch", test.input); err == nil || !strings.Contains(err.Error(), test.want) {
				t.Fatalf("validation = %v, want %q", err, test.want)
			}
		})
	}

	templated := map[string]any{
		"url": "{{context.input.url}}", "sampleRows": "{{context.policy.output.sampleRows}}",
	}
	if err := registry.ValidateInput("csv.fetch", templated); err != nil {
		t.Fatalf("save-time template references rejected: %v", err)
	}
	if err := registry.ValidateResolvedInput("csv.fetch", templated); err == nil || !strings.Contains(err.Error(), "sampleRows: Expected number") {
		t.Fatalf("unresolved runtime input accepted: %v", err)
	}
}

func TestCsvFetchAcceptsSafeInternalIntegerBounds(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		_, _ = fmt.Fprint(w, "id,status\n1,open\n2,closed\n")
	}))
	t.Cleanup(server.Close)

	out := csvFetch(t, map[string]any{
		"url": server.URL, "sampleRows": 1, "maxBytes": int64(4096),
		"timeoutMs": uint32(2_000), "maxRedirects": 0,
	})
	if out["ok"] != true || len(out["sampleRows"].([]any)) != 1 {
		t.Fatalf("safe integer representations drifted: %+v", out)
	}
}

func TestCsvStreamRejectsAmbiguousHeader(t *testing.T) {
	summary := streamCsvSummary(strings.NewReader("id,id\n1,2\n"), 10, 1024, nil, ',', true)
	if summary.ok || !summary.truncated || !strings.Contains(summary.err, "unique") || summary.totalRows != 0 {
		t.Fatalf("duplicate headers must fail before row projection: %+v", summary)
	}
}

func TestCsvFetchSeparator(t *testing.T) {
	const misfit = "No CSV data row matches the header's columns; check the delimiter"
	for _, test := range []struct {
		name, body, delimiter string
		status                int
		ok, truncated         bool
		malformed             int
		wantErr               string
	}{
		{name: "decimal commas", body: "id;total\n42;10,5\n43;11,5\n", truncated: true, wantErr: `set delimiter to ";"`},
		{name: "one silent column", body: "id;total\n42;10\n", truncated: true, wantErr: `set delimiter to ";"`},
		{name: "quoted cell", body: "id;name\n42;\"Ana\"\n", truncated: true, wantErr: `set delimiter to ";"`},
		{name: "header over the name limit", body: strings.Repeat("column;", 20) + "x\n1\n", truncated: true, wantErr: `set delimiter to ";"`},
		{name: "tab", body: "id\ttotal\n42\t10\n", truncated: true, wantErr: `set delimiter to "\t"`},
		{name: "pipe without the option", body: "id|total\n42|10\n", ok: true},
		{name: "chosen", body: "id;total\n42;10,5\n43;11,5\n", delimiter: ";", ok: true},
		{name: "one column kept", body: "id;total\n42;10\n", delimiter: ",", ok: true},
		{name: "every row misfit", body: "id,total\n1\n2\n", malformed: 2, wantErr: misfit},
		{name: "some rows misfit", body: "id,total\n1\n2,3\n", ok: true, malformed: 1},
		{name: "only a blank line", body: "id,total\n\n", ok: true, malformed: 1},
		{name: "only a line of spaces", body: "id,total\n  \n", ok: true, malformed: 1},
		{name: "blank lines beside a misfit row", body: "id,total\n \n1\n", malformed: 2, wantErr: misfit},
		{name: "separators with one cell too many", body: "id,total\n,,\n", malformed: 1, wantErr: misfit},
		{name: "separators that fit the header", body: "id,total\n , \n", ok: true},
		{name: "separators of another kind", body: "id,total\n;;\n", malformed: 1, wantErr: misfit},
		{name: "header only", body: "id,total\n", ok: true},
		{name: "error page", body: "Service down; retry\n", status: 502, wantErr: "HTTP 502"},
		{name: "misfit error page", body: "a,b\n1\n", status: 502, malformed: 1, wantErr: "HTTP 502"},
		{name: "grammar error wins", body: "a,b\n1\n\"open", truncated: true, malformed: 1, wantErr: "unterminated quoted field"},
	} {
		t.Run(test.name, func(t *testing.T) {
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
				if test.status != 0 {
					w.WriteHeader(test.status)
				}
				// Flush inside the header so it always spans two reads.
				_, _ = fmt.Fprint(w, test.body[:1])
				w.(http.Flusher).Flush()
				_, _ = fmt.Fprint(w, test.body[1:])
			}))
			defer server.Close()
			input := map[string]any{"url": server.URL}
			if test.delimiter != "" {
				input["delimiter"] = test.delimiter
			}
			out := csvFetch(t, input)
			message, _ := out["error"].(string)
			if out["ok"] != test.ok || out["streamTruncated"] != test.truncated || out["malformedRows"] != test.malformed ||
				!strings.Contains(message, test.wantErr) || (test.wantErr == "HTTP 502" && message != "HTTP 502") || (test.ok && message != "") {
				t.Fatalf("envelope: %+v", out)
			}
		})
	}
}

func TestCsvFetchMisfitReachesResultPolicies(t *testing.T) {
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		_, _ = fmt.Fprint(w, "id,total\n1\n2\n")
	}))
	defer server.Close()
	registry := NewToolRegistry()
	input := map[string]any{"url": server.URL}
	run := func(exec Func, config map[string]any) (any, error) {
		return exec(context.Background(), Input{Config: config, Context: map[string]any{}})
	}
	out, err := run(NewToolExecutor(registry), map[string]any{"tool": "csv.fetch", "input": input})
	if err != nil || out.(map[string]any)["result"].(map[string]any)["ok"] != false {
		t.Fatalf("default envelope policy: %+v %v", out, err)
	}
	if _, err = run(NewToolExecutor(registry), map[string]any{"tool": "csv.fetch", "resultPolicy": "require_ok", "input": input}); err == nil {
		t.Fatal("require_ok finished green")
	}
	if _, err = run(NewLoopExecutor(registry), map[string]any{"mode": "for_each", "tool": "csv.fetch", "items": []any{"x"}, "input": input}); err == nil {
		t.Fatal("for_each finished green")
	}
}

func TestCsvFetchDelimiterIsValidatedBesideATemplateFilter(t *testing.T) {
	registry := NewToolRegistry()
	input := map[string]any{"url": "https://example.com/a.csv", "filter": "{{context.x.output}}", "delimiter": "semicolon"}
	if err := registry.ValidateInput("csv.fetch", input); err == nil || !strings.Contains(err.Error(), "delimiter must be one of") {
		t.Fatalf("bad delimiter: %v", err)
	}
	input["delimiter"] = "{{context.x.output.sep}}"
	if err := registry.ValidateInput("csv.fetch", input); err != nil {
		t.Fatalf("deferred delimiter: %v", err)
	}
}

func TestCsvFetchFiltersASemicolonFile(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		_, _ = fmt.Fprint(w, "id;total\n42;10,5\n43;11,5\n")
	}))
	defer server.Close()
	out := csvFetch(t, map[string]any{"url": server.URL, "delimiter": ";", "filter": map[string]any{"id": "42"}})
	sample := out["sampleRows"].([]any)
	if out["ok"] != true || out["matchedRows"] != 1 || len(sample) != 1 || sample[0].(map[string]any)["total"] != "10,5" {
		t.Fatalf("filtered semicolon file: %+v", out)
	}
}
