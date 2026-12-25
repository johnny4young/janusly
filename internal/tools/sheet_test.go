package tools

import (
	"context"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"sync"
	"testing"
)

func sheetDeps(t *testing.T, org string) *IntegrationDeps {
	t.Helper()
	t.Setenv("JANUSLY_OBJECT_STORE_PROVIDER", "local")
	t.Setenv("JANUSLY_OBJECT_STORE_LOCAL_DIR", t.TempDir())
	var lock sync.Mutex
	return &IntegrationDeps{
		OrgID: func() string { return org },
		Lock: func(context.Context, string) (func(), string) {
			lock.Lock()
			return lock.Unlock, ""
		},
	}
}

func TestSheetAppendValidatesShapeAndNeutralizesFormulas(t *testing.T) {
	deps := sheetDeps(t, "org-safe-sheet")
	root := os.Getenv("JANUSLY_OBJECT_STORE_LOCAL_DIR")
	result := executeSheetAppend(context.Background(), map[string]any{
		"name": "safe", "header": []any{"account", "value"},
		"rows": []any{[]any{"  =cmd|' /C calc'!A0", float64(-42)}},
	}, deps)
	if result["ok"] != true {
		t.Fatalf("explicit-header array row: %+v", result)
	}
	raw, err := os.ReadFile(filepath.Join(root, "orgs", "org-safe-sheet", "sheets", "safe.csv"))
	if err != nil {
		t.Fatal(err)
	}
	if got := string(raw); !strings.Contains(got, "'  =cmd") || !strings.Contains(got, ",-42") {
		t.Fatalf("string formulas must be literal while numeric negatives remain numeric: %q", got)
	}

	for name, header := range map[string]any{
		"non-string": []any{"a", float64(2)},
		"duplicate":  []any{"a", "a"},
		"empty":      []any{"a", " "},
	} {
		bad := executeSheetAppend(context.Background(), map[string]any{
			"name": name, "header": header, "rows": []any{map[string]any{"a": "x"}},
		}, deps)
		if bad["ok"] != false {
			t.Fatalf("%s header must fail closed: %+v", name, bad)
		}
	}
}

// First append creates the sheet with a derived header; later appends
// align to the SHEET's columns even when rows arrive shaped differently.
func TestSheetAppendCreatesThenAligns(t *testing.T) {
	deps := sheetDeps(t, "org-sheet")
	root := os.Getenv("JANUSLY_OBJECT_STORE_LOCAL_DIR")

	first := executeSheetAppend(context.Background(), map[string]any{
		"name": "weekly", "rows": []any{
			map[string]any{"customer": "acme", "total": float64(42)},
		},
	}, deps)
	if first["ok"] != true || first["appended"] != 1 {
		t.Fatalf("first append: %+v", first)
	}
	rejected := executeSheetAppend(context.Background(), map[string]any{
		"name": "weekly", "rows": []any{
			// Silently dropping an unknown key would lose report data.
			map[string]any{"total": float64(7), "customer": "globex", "sneaky": "x"},
		},
	}, deps)
	if rejected["ok"] != false || !strings.Contains(rejected["error"].(string), "outside the sheet header") {
		t.Fatalf("unknown columns must fail closed: %+v", rejected)
	}
	second := executeSheetAppend(context.Background(), map[string]any{
		"name": "weekly", "rows": []any{
			map[string]any{"total": float64(7), "customer": "globex"},
		},
	}, deps)
	if second["ok"] != true || second["appended"] != 1 {
		t.Fatalf("second append: %+v", second)
	}

	raw, err := os.ReadFile(filepath.Join(root, "orgs", "org-sheet", "sheets", "weekly.csv"))
	if err != nil {
		t.Fatalf("read sheet: %v", err)
	}
	lines := strings.Split(strings.TrimRight(string(raw), "\n"), "\n")
	if len(lines) != 3 || lines[0] != "customer,total" {
		t.Fatalf("sheet shape: %q", lines)
	}
	if lines[1] != "acme,42" || lines[2] != "globex,7" {
		t.Fatalf("rows must align to the sheet header: %q", lines)
	}
}

// The name is workflow-author input feeding an object key: traversal is
// stripped and an unconfigured store answers an envelope, never a panic.
func TestSheetAppendGuardsKeyAndProvider(t *testing.T) {
	deps := sheetDeps(t, "org-guard")
	root := os.Getenv("JANUSLY_OBJECT_STORE_LOCAL_DIR")

	result := executeSheetAppend(context.Background(), map[string]any{
		"name": "../../escape", "rows": []any{[]any{"a"}},
	}, deps)
	if result["ok"] != false || !strings.Contains(result["error"].(string), "safe base name") {
		t.Fatalf("hostile name must fail rather than be silently rewritten: %+v", result)
	}
	if _, err := os.Stat(filepath.Join(root, "orgs", "org-guard", "sheets", "escape.csv")); !os.IsNotExist(err) {
		t.Fatalf("a rejected sheet must not be written: %v", err)
	}
	if _, err := os.Stat(filepath.Join(root, "escape.csv")); !os.IsNotExist(err) {
		t.Fatal("traversal must never escape the prefix")
	}

	t.Setenv("JANUSLY_OBJECT_STORE_PROVIDER", "noop")
	unconfigured := executeSheetAppend(context.Background(), map[string]any{
		"name": "x", "rows": []any{[]any{"a"}},
	}, deps)
	if unconfigured["ok"] != false || unconfigured["provider"] != "noop" {
		t.Fatalf("noop provider must answer an honest envelope: %+v", unconfigured)
	}
}

func TestSheetAppendDerivesUnionHeaderAndAcceptsTypedSlices(t *testing.T) {
	deps := sheetDeps(t, "org-union-sheet")
	root := os.Getenv("JANUSLY_OBJECT_STORE_LOCAL_DIR")
	result := executeSheetAppend(context.Background(), map[string]any{
		"name": "union.csv",
		"rows": []map[string]any{
			{"customer": "acme"},
			{"total": 42},
		},
	}, deps)
	if result["ok"] != true {
		t.Fatalf("typed object rows: %+v", result)
	}
	raw, err := os.ReadFile(filepath.Join(root, "orgs", "org-union-sheet", "sheets", "union.csv"))
	if err != nil {
		t.Fatal(err)
	}
	if got := strings.TrimSpace(string(raw)); got != "customer,total\nacme,\n,42" {
		t.Fatalf("derived header must preserve every first-batch column: %q", got)
	}
}

func TestSheetInputContractRejectsLossyOrUnboundedShapes(t *testing.T) {
	registry := NewRegistry()
	if err := registry.ValidatePartialInput("sheet.append", map[string]any{
		"rows": "{{context.report.output.rows}}",
	}); err != nil {
		t.Fatalf("deferred rows should remain representable in a proposal: %v", err)
	}
	if err := registry.ValidateInput("sheet.append", map[string]any{
		"name": "weekly", "header": []string{"account", "total"},
		"rows": [][]any{{"acme", 42}},
	}); err != nil {
		t.Fatalf("typed arrays should validate: %v", err)
	}

	tests := []struct {
		name    string
		input   map[string]any
		message string
	}{
		{name: "empty rows", input: map[string]any{"name": "x", "rows": []any{}}, message: "rows must contain"},
		{name: "nested cell", input: map[string]any{"name": "x", "rows": []any{[]any{map[string]any{"hidden": true}}}}, message: "JSON scalar"},
		{name: "oversized cell", input: map[string]any{"name": "x", "rows": []any{[]any{strings.Repeat("x", sheetCellMaxBytes+1)}}}, message: "JSON scalar"},
		{name: "whitespace header", input: map[string]any{"name": "x", "header": []any{" account"}, "rows": []any{[]any{"a"}}}, message: "must be trimmed"},
		{name: "unknown explicit column", input: map[string]any{"name": "x", "header": []any{"account"}, "rows": []any{map[string]any{"other": "a"}}}, message: "outside the sheet header"},
	}
	for _, test := range tests {
		t.Run(test.name, func(t *testing.T) {
			err := registry.ValidateInput("sheet.append", test.input)
			if err == nil || !strings.Contains(err.Error(), test.message) {
				t.Fatalf("expected %q rejection, got %v", test.message, err)
			}
		})
	}
}

// Whatever array row creates a sheet, sending it again must keep working and
// lose nothing.
func TestSheetAppendKeepsAcceptingTheRowThatCreatedTheSheet(t *testing.T) {
	for name, row := range map[string][]string{
		"header-like cells":     {"acme", "42"},
		"repeated cells":        {"acme", "0", "0"},
		"empty cell":            {"acme", ""},
		"line break":            {"acme", "a\nb"},
		"quotes and CRLF":       {`ac"me`, "a\"\r\n\"b", "x,y"},
		"untrimmed cell":        {" acme"},
		"longer than a header":  {strings.Repeat("x", sheetMaxHeaderRunes+1), "y"},
		"all cells blank":       {"", "", ""},
		"one column, one blank": {""},
	} {
		columns := []string{"a", "b", "c"}[:len(row)]
		for shape, tc := range map[string]struct {
			input map[string]any
			want  [][]string
		}{
			"without header": {map[string]any{"name": "log", "rows": [][]string{row}}, [][]string{row, row, row}},
			"with header":    {map[string]any{"name": "log", "rows": [][]string{row}, "header": columns}, [][]string{columns, row, row, row}},
		} {
			t.Run(name+"/"+shape, func(t *testing.T) {
				deps := sheetDeps(t, "org-again")

				for attempt := range 3 {
					if got := executeSheetAppend(context.Background(), tc.input, deps); got["ok"] != true || got["appended"] != 1 {
						t.Fatalf("append %d: %+v", attempt+1, got)
					}
				}

				raw, err := os.ReadFile(filepath.Join(os.Getenv("JANUSLY_OBJECT_STORE_LOCAL_DIR"), "orgs", "org-again", "sheets", "log.csv"))
				if err != nil {
					t.Fatal(err)
				}
				if got := parseCsvRows(string(raw)); !reflect.DeepEqual(got, tc.want) {
					t.Fatalf("records = %q, want %q", got, tc.want)
				}
			})
		}
	}
}

// storeSheet writes a sheet straight to the local store and returns its path.
func storeSheet(t *testing.T, org, body string) string {
	t.Helper()
	path := filepath.Join(os.Getenv("JANUSLY_OBJECT_STORE_LOCAL_DIR"), "orgs", org, "sheets", "log.csv")
	if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(path, []byte(body), 0o600); err != nil {
		t.Fatal(err)
	}
	return path
}

func TestSheetAppendExtendsStoredSheets(t *testing.T) {
	for name, tc := range map[string]struct {
		stored string
		input  map[string]any
		want   string
	}{
		"short row is padded":          {"acme,0,0\n", map[string]any{"rows": []any{[]any{"z"}}}, "acme,0,0\nz,,\n"},
		"formula stays literal":        {"acme,0,0\n", map[string]any{"rows": []any{[]any{"=1+1", "\t@x", -2}}}, "acme,0,0\n'=1+1,'\t@x,-2\n"},
		"header sent too late":         {"acme,0,0\n", map[string]any{"rows": []any{[]any{"z", 1, 1}}, "header": []any{"a", "b", "c"}}, "acme,0,0\nz,1,1\n"},
		"blank row of a single column": {"a\n\n", map[string]any{"rows": []any{[]any{"b"}}}, "a\n\nb\n"},
		"malformed row after a header": {"a,b\nx\"y,1\n", map[string]any{"rows": []any{[]any{1, 2}}}, "a,b\nx\"y,1\n1,2\n"},
		"CRLF header, object row":      {"a,b\r\n1,2\r\n", map[string]any{"rows": []any{map[string]any{"b": 4, "a": 3}}}, "a,b\r\n1,2\r\n3,4\n"},
	} {
		t.Run(name, func(t *testing.T) {
			deps := sheetDeps(t, "org-stored")
			path := storeSheet(t, "org-stored", tc.stored)
			tc.input["name"] = "log"

			if got := executeSheetAppend(context.Background(), tc.input, deps); got["ok"] != true {
				t.Fatalf("append: %+v", got)
			}

			if raw, _ := os.ReadFile(path); string(raw) != tc.want {
				t.Fatalf("file = %q, want %q", raw, tc.want)
			}
		})
	}
}

// A refusal writes nothing, says so, and never repeats what the sheet or the
// rows hold.
func TestSheetAppendRefusesRowsItCannotPlace(t *testing.T) {
	const wide, objects, unreadable = "more cells than the sheet has columns", "send the rows as arrays", "cannot be read as CSV or has more than 200 columns"
	for name, tc := range map[string]struct {
		stored string
		rows   []any
		want   string
	}{
		"wide row":                   {"private,0,0\n", []any{[]any{1, 2, 3, "private"}}, wide},
		"object row":                 {"private,0,0\n", []any{map[string]any{"1": "private"}}, objects},
		"object row after an array":  {"private,0,0\n", []any{[]any{1}, map[string]any{"private": 1}}, objects},
		"unterminated quote":         {"private,\"0\n", []any{[]any{1}}, unreadable},
		"first record over 200 wide": {"private" + strings.Repeat(",", sheetMaxColumns) + "\n", []any{[]any{1}}, unreadable},
		"empty file":                 {"", []any{[]any{1}}, unreadable},
	} {
		t.Run(name, func(t *testing.T) {
			deps := sheetDeps(t, "org-refused")
			path := storeSheet(t, "org-refused", tc.stored)
			var recorded string
			deps.Record = func(_, _ string, _ bool, _ int, message string, _ int) { recorded = message }

			got := executeSheetAppend(context.Background(), map[string]any{"name": "log", "rows": tc.rows}, deps)

			message, _ := got["error"].(string)
			if got["ok"] != false || got["dispatched"] != false || !strings.Contains(message, tc.want) || recorded != message {
				t.Fatalf("refusal = %+v, recorded %q", got, recorded)
			}
			if strings.Contains(message, "private") {
				t.Fatalf("the error repeats a cell: %q", message)
			}
			if raw, _ := os.ReadFile(path); string(raw) != tc.stored {
				t.Fatalf("a refused append changed the file: %q", raw)
			}
		})
	}
}
