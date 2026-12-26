//go:build integration

package tools

import (
	"context"
	"fmt"
	"net/url"
	"os"
	"strings"
	"testing"
	"time"

	"github.com/jackc/pgx/v5/pgxpool"
)

// forEachDbUpsertMode runs a test in the default query mode and in the simple
// protocol, the only mode that would run several statements at once.
func forEachDbUpsertMode(t *testing.T, run func(t *testing.T, pool *pgxpool.Pool, table string, call func(tool string, input map[string]any) map[string]any)) {
	t.Setenv("ALLOW_PRIVATE_HTTP_TARGETS", "true")
	base := os.Getenv("JANUSLY_DATABASE_URL")
	if base == "" {
		t.Skip("JANUSLY_DATABASE_URL not set")
	}
	for _, mode := range []string{"cache_statement", "simple_protocol"} {
		t.Run(mode, func(t *testing.T) {
			parsed, err := url.Parse(base)
			if err != nil {
				t.Fatal("JANUSLY_DATABASE_URL must be a URL")
			}
			query := parsed.Query()
			query.Set("default_query_exec_mode", mode)
			parsed.RawQuery = query.Encode()
			dsn := parsed.String()
			pool, err := pgxpool.New(t.Context(), base)
			if err != nil {
				t.Fatal(err)
			}
			t.Cleanup(pool.Close)
			table := fmt.Sprintf("db_upsert_%d", time.Now().UnixNano())
			if _, err := pool.Exec(t.Context(), "create table "+table+" (id int primary key, note text not null)"); err != nil {
				t.Fatal(err)
			}
			t.Cleanup(func() { _, _ = pool.Exec(context.Background(), "drop table if exists "+table) })
			deps := &IntegrationDeps{DBPools: testDBPools(t, 1), Gate: func(context.Context, string, string, string, int) (string, string) { return dsn, "" }}
			run(t, pool, table, func(tool string, input map[string]any) map[string]any {
				input["credential"] = "customer"
				return executeDbTool(t.Context(), tool, input, deps)
			})
		})
	}
}

func dbUpsertNotes(t *testing.T, pool *pgxpool.Pool, table string) string {
	t.Helper()
	var notes string
	if err := pool.QueryRow(t.Context(), "select coalesce(string_agg(id || '=' || note, ',' order by id), '') from "+table).Scan(&notes); err != nil {
		t.Fatal(err)
	}
	return notes
}

func TestDbUpsertIsSafeToRetry(t *testing.T) {
	forEachDbUpsertMode(t, func(t *testing.T, pool *pgxpool.Pool, table string, call func(string, map[string]any) map[string]any) {
		update := "insert into " + table + " (id, note) values ($1, $2) on conflict (id) do update set note = excluded.note"
		nothing := "insert into " + table + " (id, note) values ($1, 'release') on conflict do nothing"
		for _, step := range []struct {
			tool, sql string
			params    []any
			rowCount  int
			notes     string
		}{
			{"db.query.write", update, []any{1, "first"}, 1, "1=first"},
			{"db.query.write", update, []any{1, "second"}, 1, "1=second"},
			{"db.query.write", nothing, []any{1}, 0, "1=second"},
			{"db.query.write", nothing, []any{2}, 1, "1=second,2=release"},
			{"db.query.transaction", update, []any{1, "third"}, 1, "1=third,2=release"},
		} {
			input := map[string]any{"sql": step.sql, "params": step.params}
			if step.tool == "db.query.transaction" {
				input = map[string]any{"statements": []any{input}}
			}
			result := call(step.tool, input)
			if result["ok"] != true {
				t.Fatalf("%s: %v", step.sql, result)
			}
			if results, isTransaction := result["results"].([]any); isTransaction {
				result = results[0].(map[string]any)
			}
			if result["rowCount"] != step.rowCount || dbUpsertNotes(t, pool, table) != step.notes {
				t.Fatalf("%s %v: rowCount %v, rows %s", step.sql, step.params, result["rowCount"], dbUpsertNotes(t, pool, table))
			}
		}
	})
}

func TestDbWithReadsAndNeverWrites(t *testing.T) {
	forEachDbUpsertMode(t, func(t *testing.T, pool *pgxpool.Pool, table string, call func(string, map[string]any) map[string]any) {
		if _, err := pool.Exec(t.Context(), "insert into "+table+" values (1, 'a--b'), (2, 'release'), (3, 'a--b')"); err != nil {
			t.Fatal(err)
		}
		before := dbUpsertNotes(t, pool, table)
		result := call("db.query.read", map[string]any{
			"sql": "with x as (select id, note from " + table + ") select id from x where note = 'a--b' and id >= $1", "params": []any{1}, "maxRows": 1,
		})
		if result["ok"] != true || result["rowCount"] != 1 || result["truncated"] != true {
			t.Fatalf("read CTE: %v", result)
		}
		endless := "with recursive x(n) as (select 1 union all select n + 1 from x) select "
		if result = call("db.query.read", map[string]any{"sql": endless + "n from x", "maxRows": 3}); result["rowCount"] != 3 || result["truncated"] != true {
			t.Fatalf("an endless CTE must stop at the row limit: %v", result)
		}
		if result = call("db.query.read", map[string]any{"sql": endless + "count(*) from x", "timeoutMs": 500}); result["ok"] != false {
			t.Fatalf("an endless CTE must stop at timeoutMs: %v", result)
		}
		// The validator refuses the first; PostgreSQL itself refuses the second.
		for _, sql := range []string{
			"with x as (delete from " + table + " returning id) select id from x",
			"select * from (with x as (delete from " + table + " returning id) select id from x) q",
		} {
			if result = call("db.query.read", map[string]any{"sql": sql}); result["ok"] != false {
				t.Fatalf("%s: %v", sql, result)
			}
		}
		if after := dbUpsertNotes(t, pool, table); after != before {
			t.Fatalf("a read changed the table: %s", after)
		}
	})
}

// Each text takes effect when a function runs it, so the tool must refuse it.
func TestDbUpsertKeepsRefusingTextThatAFunctionRuns(t *testing.T) {
	forEachDbUpsertMode(t, func(t *testing.T, pool *pgxpool.Pool, table string, call func(string, map[string]any) map[string]any) {
		runner := table + "_run"
		if _, err := pool.Exec(t.Context(), "create function "+runner+"(command text) returns text language plpgsql as $f$ begin execute command; return ''; end $f$"); err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { _, _ = pool.Exec(context.Background(), "drop function if exists "+runner) })
		for _, text := range []string{
			"'truncate " + table + "'",
			"'truncate' || ' " + table + "'",
			"'truncate'\n' " + table + "'",
			"concat('truncate', ' " + table + "')",
			"format('%s " + table + "', 'truncate')",
			"'do''<<l>>begin truncate " + table + "; end'''",
			"'insert into " + table + " values (2, ''x''); delete from " + table + "'",
		} {
			sql := "select " + runner + "(" + text + ")"
			if _, err := pool.Exec(t.Context(), "insert into "+table+" values (1, 'kept') on conflict do nothing"); err != nil {
				t.Fatal(err)
			}
			result := call("db.query.transaction", map[string]any{"statements": []any{map[string]any{"sql": sql}}})
			if message, _ := result["error"].(string); !strings.HasPrefix(message, "sql ") || dbUpsertNotes(t, pool, table) != "1=kept" {
				t.Fatalf("%s: %v", sql, result)
			}
			if _, err := pool.Exec(t.Context(), sql); err != nil || dbUpsertNotes(t, pool, table) != "" {
				t.Fatalf("%s must take effect without the validator: %v", sql, err)
			}
		}
	})
}
