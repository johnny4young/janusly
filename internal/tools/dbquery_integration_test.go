//go:build integration

package tools

import (
	"context"
	"fmt"
	"os"
	"reflect"
	"strings"
	"testing"
	"time"

	"github.com/jackc/pgx/v5"

	"github.com/johnny4young/janusly/internal/grammar"
)

// dbToolHarness runs the real tools against a scratch schema of the test
// database. Results are normalized like the engine normalizes a node output.
type dbToolHarness struct {
	t    *testing.T
	dsn  string
	conn *pgx.Conn
}

func newDbToolHarness(t *testing.T) *dbToolHarness {
	t.Helper()
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")
	dsn := os.Getenv("JANUSLY_DATABASE_URL")
	if dsn == "" {
		t.Skip("JANUSLY_DATABASE_URL not set")
	}
	conn, err := pgx.Connect(t.Context(), dsn)
	if err != nil {
		t.Fatal(err)
	}
	schema := fmt.Sprintf("db_tools_%d", time.Now().UnixNano())
	h := &dbToolHarness{t: t, conn: conn, dsn: dsn + "&search_path=" + schema}
	h.exec("create schema " + schema)
	h.exec("set search_path to " + schema)
	t.Cleanup(func() {
		_, _ = conn.Exec(context.Background(), "drop schema "+schema+" cascade")
		_ = conn.Close(context.Background())
	})
	return h
}

func (h *dbToolHarness) exec(sql string) {
	h.t.Helper()
	if _, err := h.conn.Exec(h.t.Context(), sql); err != nil {
		h.t.Fatalf("%s: %v", sql, err)
	}
}

func (h *dbToolHarness) scalar(sql string) string {
	h.t.Helper()
	var value string
	if err := h.conn.QueryRow(h.t.Context(), sql).Scan(&value); err != nil {
		h.t.Fatalf("%s: %v", sql, err)
	}
	return value
}

// tool returns a caller for one database tool; dsnOptions extends the DSN.
func (h *dbToolHarness) tool(name, dsnOptions string) func(map[string]any) map[string]any {
	h.t.Helper()
	deps := &IntegrationDeps{
		DBPools: testDBPools(h.t, 1),
		Gate: func(context.Context, string, string, string, int) (string, string) {
			return h.dsn + dsnOptions, ""
		},
	}
	return func(input map[string]any) map[string]any {
		h.t.Helper()
		input["credential"] = "customer-postgres"
		result, ok := grammar.NormalizeJSON(executeDbTool(h.t.Context(), name, input, deps)).(map[string]any)
		if !ok || len(result) == 0 {
			h.t.Fatalf("%s %v: result is not a JSON object", name, input)
		}
		return result
	}
}

// onlyRow fails unless the call returned exactly one row.
func onlyRow(t *testing.T, result map[string]any) map[string]any {
	t.Helper()
	rows, _ := result["rows"].([]any)
	if result["ok"] != true || len(rows) != 1 {
		t.Fatalf("expected one row, got %+v", result)
	}
	return rows[0].(map[string]any)
}

// Every pgx query mode a credential can select, with the default first.
var dbQueryModes = []string{
	"", "&default_query_exec_mode=cache_describe", "&default_query_exec_mode=describe_exec",
	"&default_query_exec_mode=exec", "&default_query_exec_mode=simple_protocol",
}

// PostgreSQL's own text is the oracle, so no expectation is written by hand.
func TestDbReadValuesMatchPostgresText(t *testing.T) {
	h := newDbToolHarness(t)
	h.exec("create domain due_date as date")
	read := h.tool("db.query.read", "")
	for _, value := range []string{
		"uuid 'A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11'",
		"date '2026-12-22'", "date '0001-01-01'", "date '0044-03-15 BC'", "date '0001-12-31 BC'",
		"date '4713-01-01 BC'", "date '294276-12-31'", "date 'infinity'", "date '-infinity'", "due_date '2026-12-22'",
		"timestamp 'infinity'", "timestamptz '-infinity'",
		"time '00:00'", "time '10:30:00.5'", "time '23:59:59.000001'", "time '24:00'",
		"interval '0'", "interval '1 year 2 mons 3 days 04:05:06.7'", "interval '14 mons'",
		"interval '1 day'", "interval '-1 day'", "interval '-1 day 2 hours'", "interval '-1 year 3 days'",
		"interval '1 mon -1 day -00:00:00.5'", "interval '-13 mons 5 days -1 hour'", "interval '100 hours'",
		"interval '-0.000001 seconds'", "interval 'infinity'", "interval '-infinity'",
		"interval '2147483647 mons'", "interval '-2147483648 mons'", "interval '-2147483648 days'",
		"interval '2562047788:00:54.775807'", "interval '-2562047788:00:54.775807' - interval '1 microsecond'",
	} {
		row := onlyRow(t, read(map[string]any{"sql": "select " + value + " as value, (" + value + ")::text as expected"}))
		if row["value"] != row["expected"] {
			t.Errorf("%s: got %v, PostgreSQL shows %v", value, row["value"], row["expected"])
		}
	}
}

func TestDbReadConvertsArraysAndNulls(t *testing.T) {
	h := newDbToolHarness(t)
	h.exec(`create table shipments (id text primary key, ref uuid, due date, at time, wait interval,
		refs uuid[], dues date[], ats time[], waits interval[], stamps timestamptz[], doc jsonb)`)
	h.exec(`insert into shipments values (1, 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', '2026-12-22', '10:30', '1 day 02:00',
		'{a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11,null}', '{2026-12-22,infinity,null}', '{10:30,null}',
		'{1 day,null}', '{2026-12-22 10:00-05}', '["2026-12-22", [1, null]]')`)
	h.exec("insert into shipments (id) values (2), (3)")
	h.exec(`update shipments set refs = '{}', dues = '{}', ats = '{}', waits = '{}', stamps = '{}' where id = '3'`)
	want := []any{
		map[string]any{
			"id": "1", "ref": "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11", "due": "2026-12-22",
			"at": "10:30:00", "wait": "1 day 02:00:00",
			"refs": []any{"a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11", nil},
			"dues": []any{"2026-12-22", "infinity", nil}, "ats": []any{"10:30:00", nil},
			"waits": []any{"1 day", nil}, "stamps": []any{"2026-12-22T15:00:00Z"},
			"doc": []any{"2026-12-22", []any{float64(1), nil}},
		},
		map[string]any{
			"id": "2", "ref": nil, "due": nil, "at": nil, "wait": nil, "refs": nil, "dues": nil,
			"ats": nil, "waits": nil, "stamps": nil, "doc": nil,
		},
		map[string]any{
			"id": "3", "ref": nil, "due": nil, "at": nil, "wait": nil, "refs": []any{}, "dues": []any{},
			"ats": []any{}, "waits": []any{}, "stamps": []any{}, "doc": nil,
		},
	}
	for _, mode := range dbQueryModes {
		result := h.tool("db.query.read", mode)(map[string]any{"sql": "select * from shipments order by id"})
		if !reflect.DeepEqual(result["rows"], want) {
			t.Errorf("mode %q:\n got %+v\nwant %+v", mode, result["rows"], want)
		}
	}
	// The credential's own session settings change only text PostgreSQL renders.
	german := h.tool("db.query.read", "&options=-c%20datestyle%3DGerman%20-c%20intervalstyle%3Diso_8601")
	row := onlyRow(t, german(map[string]any{"sql": "select due, wait, due::text as shown from shipments where id = '1'"}))
	if row["due"] != "2026-12-22" || row["wait"] != "1 day 02:00:00" || row["shown"] != "22.12.2026" {
		t.Errorf("session styles leaked into typed values: %+v", row)
	}
}

func TestDbRepeatedColumnNamesAreRefused(t *testing.T) {
	h := newDbToolHarness(t)
	h.exec("create table customers (id int, name text)")
	h.exec("create table orders (id int, customer_id int, name text)")
	h.exec("insert into customers values (7, 'Ana')")
	h.exec("insert into orders values (1, 7, 'first')")
	const join = "select o.id, c.id, o.name, c.name from orders o join customers c on c.id = o.customer_id"
	for _, mode := range dbQueryModes {
		read := h.tool("db.query.read", mode)
		for _, sql := range []string{join, join + " where false"} {
			result := read(map[string]any{"sql": sql})
			message, _ := result["error"].(string)
			if result["ok"] != false || result["dispatched"] != false ||
				!strings.Contains(message, "alias") || !strings.HasSuffix(message, `"id", "name"`) {
				t.Errorf("mode %q: %q must ask for aliases: %+v", mode, sql, result)
			}
		}
		row := onlyRow(t, read(map[string]any{
			"sql": `select o.id, c.id as customer, c.id as "ID" from orders o join customers c on c.id = o.customer_id`,
		}))
		if fmt.Sprint(row["id"], row["customer"], row["ID"]) != "1 7 7" {
			t.Errorf("mode %q: aliased columns must all return: %+v", mode, row)
		}
	}

	rename := "update orders set name = 'changed' returning id, id"
	if result := h.tool("db.query.write", "")(map[string]any{"sql": rename}); result["ok"] != false || result["dispatched"] != false {
		t.Errorf("write with repeated names: %+v", result)
	}
	result := h.tool("db.query.transaction", "")(map[string]any{"statements": []any{
		map[string]any{"sql": "update customers set name = 'changed'"}, map[string]any{"sql": rename},
	}})
	message, _ := result["error"].(string)
	if result["ok"] != false || result["dispatched"] != false || !strings.HasPrefix(message, "statements[1]: give each") {
		t.Errorf("transaction with repeated names: %+v", result)
	}
	if got := h.scalar("select (select name from customers) || ' ' || (select name from orders)"); got != "Ana first" {
		t.Errorf("a refused write must change nothing: %s", got)
	}
}

func TestDbRowCountIsTheAffectedCount(t *testing.T) {
	h := newDbToolHarness(t)
	h.exec("create table items (id int, n int not null)")
	h.exec("insert into items select g, 0 from generate_series(1, 25) g")
	check := func(label string, raw any, rows, count int, truncated bool) {
		t.Helper()
		result, _ := raw.(map[string]any)
		collected, _ := result["rows"].([]any)
		if len(collected) != rows || fmt.Sprint(result["rowCount"]) != fmt.Sprint(count) || result["truncated"] != truncated {
			t.Errorf("%s: rows=%d rowCount=%v truncated=%v, want %d %d %v",
				label, len(collected), result["rowCount"], result["truncated"], rows, count, truncated)
		}
	}
	statements := []struct {
		label, sql  string
		rows, count int
		truncated   bool
	}{
		{"truncated returning", "update items set n = n + 1 returning id", 10, 25, true},
		{"complete returning", "update items set n = n + 1 where id <= 3 returning id", 3, 3, false},
		{"no returning", "update items set n = n + 1", 0, 25, false},
		{"nothing matched", "update items set n = n + 1 where false returning id", 0, 0, false},
		{"multi-row insert", "insert into items select g, 0 from generate_series(1, 12) g returning id", 10, 12, true},
		{"delete", "delete from items where n = 0 returning id", 10, 12, true},
		{"truncated select", "select id from items", 10, 10, true},
		{"complete select", "select id from items where id <= 3", 3, 3, false},
	}
	for _, mode := range dbQueryModes {
		write := h.tool("db.query.write", mode)
		batch := []any{}
		for _, statement := range statements {
			batch = append(batch, map[string]any{"sql": statement.sql})
			if !strings.HasPrefix(statement.sql, "select") {
				check("write "+mode+" "+statement.label, write(map[string]any{"sql": statement.sql, "maxRows": 10}),
					statement.rows, statement.count, statement.truncated)
			}
		}
		result := h.tool("db.query.transaction", mode)(map[string]any{"statements": batch, "maxRowsPerStatement": 10})
		results, _ := result["results"].([]any)
		if len(results) != len(statements) {
			t.Fatalf("transaction %q: %+v", mode, result)
		}
		for index, statement := range statements {
			check("transaction "+mode+" "+statement.label, results[index], statement.rows, statement.count, statement.truncated)
		}
	}
}

// PostgreSQL also reports text for a parameter it could not infer, so sending a
// number as text would answer some of these queries wrongly with ok true.
func TestDbNumberForTextParameterIsRefused(t *testing.T) {
	h := newDbToolHarness(t)
	h.exec("create domain phone as text")
	h.exec("create table contacts (t text, v varchar(20), c char(12), p phone, n int, doc jsonb)")
	h.exec(`insert into contacts values ('100000000000000000', '7', '7', '7', 7, '["a","b"]')`)
	const number = float64(573001234567)
	for _, mode := range dbQueryModes[:3] { // the other two never learn the parameter type
		read, write := h.tool("db.query.read", mode), h.tool("db.query.write", mode)
		for _, test := range []struct {
			sql    string
			params []any
			want   string
		}{
			{"select n from contacts where t = $1", []any{number}, "parameter $1 is text "},
			{"select n from contacts where t = $1", []any{float64(100000000000000001)}, "parameter $1 is text "},
			{"select n from contacts where v = $1", []any{number}, "parameter $1 is text "},
			{"select n from contacts where c = $1", []any{number}, "parameter $1 is text "},
			{"select n from contacts where p = $1", []any{number}, "parameter $1 is text "},
			{"select n from contacts where n = $1 and t = $2", []any{7.0, number}, "parameter $2 is text "},
			{"select n from contacts where t = any($1)", []any{[]any{number, "a"}}, "parameter $1 is text[] "},
			{"select $1::text as value", []any{number}, "parameter $1 is text "},
			{"select $1 < $2 as value", []any{number, 10.0}, "parameter $1 is text "},
			{"select greatest($1, $2) as value", []any{number, 9.0}, "parameter $1 is text "},
			{"select doc -> $1 as value from contacts", []any{number}, "parameter $1 is text "},
			{"select substring('abcdef' from $1) as value", []any{number}, "parameter $1 is text "},
			{"update contacts set t = $1", []any{number}, "parameter $1 is text "},
			{"insert into contacts (v) values ($1)", []any{number}, "parameter $1 is text "},
			{"update contacts set n = 0 where $1 > $2", []any{number, 10.0}, "parameter $1 is text "},
		} {
			call := read
			if !strings.HasPrefix(test.sql, "select") {
				call = write
			}
			result := call(map[string]any{"sql": test.sql, "params": test.params})
			message, _ := result["error"].(string)
			if result["ok"] != false || result["dispatched"] != false || !strings.HasPrefix(message, test.want) ||
				!strings.Contains(message, "::numeric") || strings.Contains(message, "573001234567") || strings.Contains(message, "e+") {
				t.Errorf("mode %q: %s: %+v", mode, test.sql, result)
			}
		}
	}
	if got := h.scalar("select t || ' ' || n || ' ' || count(*) over () from contacts"); got != "100000000000000000 7 1" {
		t.Errorf("a refused write must change nothing: %s", got)
	}
}

func TestDbRefusedParameterAdviceWorks(t *testing.T) {
	h := newDbToolHarness(t)
	h.exec("create type mood as enum ('7', 'calm')")
	h.exec("create domain phone as text")
	h.exec("create table contacts (t text, m mood, p phone, u uuid, doc jsonb, tags text[])")
	h.exec(`insert into contacts values ('7', '7', '7', null, '["a","b"]', '{"a,b"}')`)
	secret := map[string]any{"k": "SECRET format for uuid (OID 2950): y"}
	const asGiven = `cannot be sent as given: pass a string, such as JSON text for a json or jsonb value, or {"a","b"} for a PostgreSQL array`
	for index, mode := range dbQueryModes {
		read, write := h.tool("db.query.read", mode), h.tool("db.query.write", mode)
		for _, test := range []struct {
			where   string
			param   any
			refusal string // in the modes that know the parameter type
			works   string // the same condition after following the advice
			with    any
		}{
			{"t = $1", secret, "parameter $1 is text in", "t = $1", "7"},
			{"t = $1", []any{7.0, "SECRET"}, "parameter $1 is text in", "t = $1::numeric::text", 7.0},
			{"t = any($1)", []any{"7", secret}, "parameter $1 is text[] in", "t = any($1)", `{"7","8"}`},
			{"m = $1", secret, "parameter $1 " + asGiven, "m = $1", "7"},
			{"m = any($1)", []any{"7", "SECRET"}, "parameter $1 " + asGiven, "m = any($1)", `{"7","calm"}`},
			{"u = any($1) or true", []any{secret}, "parameter $1 is uuid[] in", "u = any($1) or true", "{}"},
		} {
			want := test.refusal
			if index >= 3 {
				want = asGiven
			}
			result := read(map[string]any{"sql": "select t from contacts where " + test.where, "params": []any{test.param}})
			message, _ := result["error"].(string)
			if result["ok"] != false || !strings.Contains(message, want) || strings.Contains(message, "SECRET") {
				t.Errorf("mode %q: %s: %+v", mode, test.where, result)
			}
			onlyRow(t, read(map[string]any{"sql": "select t from contacts where " + test.works, "params": []any{test.with}}))
		}
		for _, test := range []struct {
			where, text string
			param       any
		}{
			{"doc = $1", `["a","b"]`, []any{"a", "b"}},
			{"$1::json ->> 1 = 'b'", `["a","b"]`, []any{"a", "b"}},
			{"$1 = '[]'::jsonb", "[]", []any{}},
			{"doc <> $1", `{"k":1}`, map[string]any{"k": 1.0}},
			{"tags = $1", `{"a,b"}`, []any{"a,b"}},
			{"t = any($1)", `{"7","8"}`, []any{"7", "8"}},
		} {
			sql := "select t from contacts where " + test.where
			result := read(map[string]any{"sql": sql, "params": []any{test.param}})
			if message, _ := result["error"].(string); index >= 3 && !strings.HasSuffix(message, asGiven) {
				t.Errorf("mode %q: %s: %+v", mode, test.where, result)
			} else if index < 3 { // these modes take the value itself
				onlyRow(t, result)
			}
			onlyRow(t, read(map[string]any{"sql": sql, "params": []any{test.text}}))
		}
		for _, test := range []struct {
			where       string
			param       any
			cast, usage string
		}{
			{`doc -> $1 = '"b"'`, 1.0, "$1::int", " as a position or index"},
			{"substring('abcdef' from $1) = 'bcdef'", 2.0, "$1::int", " as a position or index"},
			{"$1 > '9'", 10.0, "$1::numeric", " as any other number"},
			{"greatest($1, '9') = '10'", 10.0, "$1::numeric", " as any other number"},
			{"t = $1", 7.0, "$1::numeric::text", " as text"},
			{"'9' < all($1)", []any{10.0, 11.0}, "$1::numeric[]", " as numbers"},
			{"t = any($1)", []any{7.0, 8.0}, "$1::numeric[]::text[]", " as text"},
		} {
			if index >= 3 { // the other two never refuse a number
				break
			}
			sql := "select t from contacts where " + test.where
			result := read(map[string]any{"sql": sql, "params": []any{test.param}})
			if message, _ := result["error"].(string); !strings.Contains(message, test.cast+test.usage) {
				t.Errorf("mode %q: %s: %+v", mode, test.where, result)
			}
			onlyRow(t, read(map[string]any{"sql": strings.ReplaceAll(sql, "$1", test.cast), "params": []any{test.param}}))
		}
		// pgx does not know these types, so a number keeps being sent as text.
		onlyRow(t, read(map[string]any{"sql": "select t from contacts where m = $1", "params": []any{7.0}}))
		row := onlyRow(t, write(map[string]any{"sql": "update contacts set p = $1 returning p", "params": []any{7.0}}))
		if row["p"] != "7" {
			t.Errorf("mode %q: number written to a domain column: %+v", mode, row)
		}

		result := h.tool("db.query.transaction", mode)(map[string]any{"statements": []any{
			map[string]any{"sql": "select t from contacts"},
			map[string]any{"sql": "update contacts set t = $1", "params": []any{secret}},
		}})
		message, _ := result["error"].(string)
		if result["ok"] != false || !strings.HasPrefix(message, "statements[1]: ") || strings.Contains(message, "SECRET") {
			t.Errorf("mode %q: transaction: %+v", mode, result)
		}
	}
}

func TestDbTypedParametersKeepTheirValue(t *testing.T) {
	h := newDbToolHarness(t)
	h.exec("create table contacts (t text, n int, doc jsonb)")
	h.exec(`insert into contacts values ('573001234567', 7, '["a","b"]')`)
	const number = float64(573001234567)
	for _, mode := range dbQueryModes {
		read := h.tool("db.query.read", mode)
		for _, test := range []struct {
			expression string
			param      any
			want       string
		}{
			{"(t = $1)", "573001234567", "true"},
			{"(t = $1::numeric::text)", number, "true"},
			{"(n = $1)", 7.0, "true"},
			{"($1::numeric > 9)", 10.0, "true"},
			{"doc ->> $1::int", 1.0, "b"},
			{"$1::text", "7' or '1'='1", "7' or '1'='1"},
			{"$1::text", nil, "<nil>"},
			// A long id keeps every digit only as a string, whatever the type.
			{"(100000000000000001 = $1)", "100000000000000001", "true"},
			{"$1::numeric::text", "100000000000000001", "100000000000000001"},
			{"$1::numeric::text", 7.5, "7.5"},
			{"$1::jsonb::text", 7.5, "7.5"},
		} {
			row := onlyRow(t, read(map[string]any{"sql": "select " + test.expression + " as value from contacts", "params": []any{test.param}}))
			if fmt.Sprint(row["value"]) != test.want {
				t.Errorf("mode %q: %s with %v: got %v", mode, test.expression, test.param, row["value"])
			}
		}
		result := read(map[string]any{"sql": "select g from generate_series(1, 5) g limit $1", "params": []any{2.0}})
		if rows, _ := result["rows"].([]any); len(rows) != 2 {
			t.Errorf("mode %q: limit $1: %+v", mode, result)
		}
	}
}
