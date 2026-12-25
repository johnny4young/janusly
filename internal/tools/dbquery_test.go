package tools

import (
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"math/rand/v2"
	"reflect"
	"regexp"
	"strings"
	"testing"
	"time"

	"github.com/jackc/pgx/v5/pgconn"
	"github.com/jackc/pgx/v5/pgtype"
)

// The closed statement grammar: every rejection class, both verb classes,
// and the placeholder contract.
func TestValidateDbSQL(t *testing.T) {
	if message := ValidateDbSQL("select id from customers where status = $1", 1, "read"); message != "" {
		t.Fatalf("valid read rejected: %s", message)
	}
	if message := ValidateDbSQL("update customers set status = $1 where id = $2", 2, "write"); message != "" {
		t.Fatalf("valid write rejected: %s", message)
	}

	rejections := map[string]struct {
		sql    string
		params int
		kind   string
	}{
		"sql is required":            {"   ", 0, "read"},
		"no semicolon":               {"select 1; drop table customers", 0, "read"},
		"comments":                   {"select 1 -- sneak", 0, "read"},
		"verb is not allowed":        {"drop table customers", 0, "any"},
		"session control":            {"begin", 0, "any"},
		"only accepts SELECT":        {"update customers set a = 1", 0, "read"},
		"only accepts INSERT":        {"select 1", 0, "write"},
		"start at $1":                {"select $0", 1, "read"},
		"contiguous from $1":         {"select $1, $3", 2, "read"},
		"params length (1)":          {"select $1, $2", 1, "read"},
		"transactions accept only":   {"vacuum full", 0, "any"},
		"copy is dangerous anywhere": {"copy customers to stdout", 0, "any"},
	}
	for label, item := range rejections {
		message := ValidateDbSQL(item.sql, item.params, item.kind)
		if message == "" {
			t.Fatalf("%s: %q must be rejected", label, item.sql)
		}
	}
	// Oversized SQL.
	if message := ValidateDbSQL("select "+strings.Repeat("1,", 20_000)+"1", 0, "read"); message != "sql is too large" {
		t.Fatalf("oversized sql: %s", message)
	}
}

var dbListedWords = strings.Fields("create alter drop truncate grant revoke copy listen notify vacuum analyze call do execute prepare deallocate reset show begin commit rollback savepoint release")

func TestValidateDbSQLListedWords(t *testing.T) {
	commands := map[string]bool{"vacuum": true, "analyze": true, "begin": true, "commit": true, "rollback": true}
	for _, word := range dbListedWords {
		refusal := "sql verb is not allowed: " + strings.ToUpper(word)
		for _, kind := range []string{"read", "write", "any"} {
			if message := ValidateDbSQL(word+" x", 0, kind); !strings.HasPrefix(message, refusal) {
				t.Errorf("%s as first word for %s: %q", word, kind, message)
			}
		}
		for _, test := range []struct {
			sql      string
			accepted bool
		}{
			{`select "` + word + `" from orders`, true},
			{"select id from orders where note = '" + word + "'", !commands[word]},
			{"select " + word + " from orders", word == "call" || word == "release"},
			{"select id,\n" + word + "\nfrom orders", word == "call" || word == "release"},
			{"select id from orders where note = '" + word + " table t'", false},
			{"select f('" + word + "')", false},
			{"select " + word + "()", false},
			{"select s." + word + "()", false},
			{"select s . " + word + "\v( )", false},
			{`select "` + word + `"()`, false},
			{`select s."` + word + `" ( )`, false},
			{"with " + word + " (a) as (select 1) select a from t", false},
			{"select " + word + "('x')", false},
			{`select "` + word + `"('x')`, false},
		} {
			message := ValidateDbSQL(test.sql, 0, "read")
			if test.accepted && message != "" || !test.accepted && !strings.HasPrefix(message, refusal) {
				t.Errorf("%q accepted=%v, got %q", test.sql, test.accepted, message)
			}
		}
	}
}

func TestValidateDbSQLAcceptsUpsertsQuotedValuesAndReadCTEs(t *testing.T) {
	for _, test := range []struct {
		sql    string
		params int
		kinds  string
	}{
		{"insert into t (id, n) values ($1, $2) on conflict (id) do update set n = excluded.n", 2, "write any"},
		{"INSERT INTO t (id) VALUES ($1) ON CONFLICT DO\n\tNOTHING RETURNING id", 1, "write any"},
		{`insert into "s" . "t" ("id", "do", at) values ($1, 'call', now()) on conflict ("id") do update set "do" = 'release'`, 1, "write any"},
		{"insert into t (id, n) select my_id($1), 'plain' on conflict do nothing", 1, "write any"},
		{"insert into t (id, n) select id, 'release' from staging where x = $1 on conflict (id) do nothing", 1, "write any"},
		{`insert into "año" (id, "sys$log") values ($1, 'release') on conflict do nothing`, 1, "write any"},
		{"insert into año (id) values ($1) on conflict do nothing", 1, "write any"},
		{"insert into t (id, call) select id, release from staging on conflict (id) do update set n = t.n + 1", 0, "write any"},
		{"select t.*, count(*), n - 1 from t where note = 'a--b' and tag in ('/* c */', 'Release') group by id", 0, "read any"},
		{`select '$5', "$6" from t where id = $1`, 1, "read any"},
		{`select 'it''s -- ok', 'say "hi"', "it's", call, release from t`, 0, "read any"},
		{"select id from t where note = 'release' order by release", 0, "read any"},
		{"with x as (select 1 as v) select v from x where v = $1", 1, "read"},
		{`WITH RECURSIVE x(n) AS (select 1 union all select n + 1 from x) select n, "show" from x`, 0, "read"},
		{`with x as (select 1 as "update") select "update", 'delete' from x`, 0, "read"},
		// Accepted before the checks skipped quoted text.
		{"select $$a$$", 0, "read any"},
		{`select 'C:\'`, 0, "read any"},
		{`select E'it\'s', f('insert into t values (1)')`, 0, "read any"},
	} {
		for kind := range strings.FieldsSeq(test.kinds) {
			if message := ValidateDbSQL(test.sql, test.params, kind); message != "" {
				t.Errorf("%s %q: %s", kind, test.sql, message)
			}
		}
	}
}

func TestValidateDbSQLRefusals(t *testing.T) {
	const semicolon, comment, verb = "no semicolon", "comments are not allowed", "verb is not allowed: "
	for _, test := range []struct{ kind, sql, message string }{
		// A second statement, whatever the quotes around it look like.
		{"read", "select 'a'; delete from t", semicolon},
		{"read", "select 'a; b'", semicolon},
		{"read", `select 'x\'; delete from t; --'`, semicolon},
		{"read", `select E'a\''; delete from t`, semicolon},
		{"read", "select $a$ ' $a$; delete from t", semicolon},
		{"read", "select 1 -- it's", comment},
		{"read", "select '/*' /* x */", comment},
		{"read", "select 'a' /* b */ from t", comment},
		{"read", "select f('a--b')", comment},
		{"write", "delete from t --release where id = 5", comment},
		{"write", "delete from t --call\nwhere id = 5", comment},
		{"write", "update t set note = 'pwn' --call '' where id = 1", comment},
		{"write", "update t set note = 'a' /*call*/ where id = 1", comment},
		{"write", "insert into jobs (command) values ('drop' --call\n ' table t')", comment},
		{"read", "select * from t) q --call", comment},
		// Text that a function runs, whole or built from pieces.
		{"read", "select dblink_exec('c', 'drop table t')", verb + "DROP"},
		{"read", `select "dblink_exec" ('c', 'vacuum')`, verb + "VACUUM"},
		{"read", `select U&"!0064blink_exec" uescape '!' ('c', 'vacuum')`, verb + "VACUUM"},
		{"read", `select U&"\0064blink_exec"('c', 'vacuum')`, verb + "VACUUM"},
		{"read", "select dblink_exec('c', 'do''<<l>>truncate t''')", verb + "DO"},
		{"read", "select é('drop')", verb + "DROP"},
		{"read", "select aſ('drop', ' table t')", verb + "DROP"},
		{"read", "select 'drop' from año", verb + "DROP"},
		{"write", "insert into t values (s.call())", verb + "CALL"},
		{"read", "select s\v.\vcount\n('drop', ' table t')", verb + "DROP"},
		{"read", "select dblink_exec('c', x) from (select 'vacuum' as x) q", verb + "VACUUM"},
		{"any", "select run(replace('do nothing', 'nothing', 'x'))", verb + "DO"},
		// Text joined without a function, for a table whose rows are run.
		{"write", "insert into jobs (command) values ('drop' || ' table t')", verb + "DROP"},
		{"write", "insert into jobs (command) values ('drop'\n' table t')", verb + "DROP"},
		{"write", "update jobs set command = 'drop' operator(pg_catalog.||) ' table t'", verb + "DROP"},
		{"write", "update jobs set command = 'vacuum'", verb + "VACUUM"},
		// Functions reached through a name, an operator or a cast.
		{"read", "select (('drop',' table t')::pair).run", verb + "DROP"},
		{"read", "select (select 'drop') . run", verb + "DROP"},
		{"read", "select 'drop' ### ' table t'", verb + "DROP"},
		{"read", "select a + b from (select 'drop' as a, ' table t' as b) q", verb + "DROP"},
		{"read", "select a * b from (select 'drop' as a, ' table t' as b) q", verb + "DROP"},
		{"read", "select a ? b from (select 'drop' as a, ' table t' as b) q", verb + "DROP"},
		{"read", "select 1 from a join b on conflict('drop', ' table t')", verb + "DROP"},
		{"read", "select 1 from a join b on conflict.in('drop', ' table t')", verb + "DROP"},
		{"read", "select ('drop', ' table t') + 1", verb + "DROP"},
		{"read", "select 'drop' + 1", verb + "DROP"},
		{"read", "select *= q from (select 'drop' as a, ' table t' as b) q", verb + "DROP"},
		{"read", "select 1, *<q from (select 'drop' as a, ' table t' as b) q", verb + "DROP"},
		{"read", "select join('drop', ' table t')", verb + "DROP"},
		{"read", "select max('drop', ' table t')", verb + "DROP"},
		{"write", `update jobs set command = '{"a":"drop table t"}'::json->>'a'`, verb + "DROP"},
		// A quote that could end elsewhere hides nothing.
		{"write", `insert into t values ('C:\') on conflict do nothing`, verb + "DO (the statement has a backslash"},
		{"write", "insert into sys$log (id) values (1) on conflict do nothing", "or quote the name"},
		{"read", `select E'\'', call, '\''`, verb + "CALL"},
		{"any", "select $$'$$, run(concat(left($$'$$, 0), 'drop', ' table t'))", verb + "DROP"},
		{"read", "select 'a, call", verb + "CALL"},
		{"any", "do $$ begin end $$", verb + "DO"},
		{"any", "call f()", verb + "CALL"},
		// WITH reads only.
		{"read", "with x as (Delete from t returning id) select id from x", "WITH contains DELETE"},
		{"read", "with a as (with b as (insert into t values (1) returning 1) select 1) select 1", "WITH contains INSERT"},
		{"read", "with x as (select 1) merge into t using x on true when matched then delete", "WITH contains MERGE"},
		{"read", "with x as (select id from t for update) select id from x", "WITH contains UPDATE"},
		{"write", "with x as (select 1) insert into t select 1", "only accepts INSERT"},
		{"any", "with x as (select 1) select 1", "transactions accept only"},
	} {
		if message := ValidateDbSQL(test.sql, 0, test.kind); !strings.Contains(message, test.message) {
			t.Errorf("%s %q: want %q, got %q", test.kind, test.sql, test.message, message)
		}
	}
	for _, sql := range []string{"postgres://user:hunter2@h/db", "drop postgres://user:hunter2@h/db"} {
		if message := ValidateDbSQL(sql, 0, "read"); message == "" || strings.Contains(message, "hunter2") {
			t.Errorf("a pasted connection URL must be refused without echoing it: %q", message)
		}
	}
}

// dbTextOutsideQuotes reads a statement as PostgreSQL does and returns what is
// outside quotes, and its quoted strings. With a backslash or a dollar quote the
// end of a quote is not certain: then it returns the whole statement and false.
func dbTextOutsideQuotes(sql string) (code string, quoted []string, certain bool) {
	var outside strings.Builder
	if strings.Contains(sql, `\`) {
		return sql, nil, false
	}
	for index := 0; index < len(sql); index++ {
		quote := sql[index]
		if quote == '$' && (index+1 == len(sql) || sql[index+1] < '0' || sql[index+1] > '9') {
			return sql, nil, false
		}
		if quote != '\'' && quote != '"' {
			outside.WriteByte(quote)
			continue
		}
		start := index
		for index++; index < len(sql) && (sql[index] != quote || index+1 < len(sql) && sql[index+1] == quote); index++ {
			if sql[index] == quote {
				index++
			}
		}
		if quote == '\'' {
			quoted = append(quoted, sql[start+1:min(index, len(sql))])
		}
		outside.WriteString(" . ")
	}
	return outside.String(), quoted, true
}

// Whatever is accepted shows PostgreSQL no comment, separator or listed word
// outside quotes, except the action of an upsert and a call or release column.
// A listed word in quotes or as a column needs ASCII code, which Go reads alike.
func TestValidateDbSQLNeverAcceptsHiddenCode(t *testing.T) {
	const columns, actions, hidden, quotedWords = "column", "upsert action", "marker in quotes", "word in quotes"
	fragments := []string{
		"call", "release", "CALL", "do", "nothing", "update", "on conflict", "drop", "set", "a", "$1", "f", "in",
		"'", "'", "''", `"`, "$$", "$a$", `\`, "E'", "--", "-", "/*", "*/", "/", "*", ";", "\n", "\v", " ", " ", " ",
		",", ",", "=", "(", ")", ".", "||", "::", "+", "é", "'release'", "'drop'", "'a--b'", "' table t'", `"/*"`,
		"do nothing", "do update", ", call", ", release ", "--call", "/*release*/",
		"a.call()", "s.release (", " aſ('drop', ' table t')", " caſe('drop')",
	}
	starts := []string{"select a", "select ", "with x as (select 1) select ", "insert into t values (1)", "update t set a = 1", "delete from t ", ""}
	listed := regexp.MustCompile(`(?i)\b(?:` + strings.Join(dbListedWords, "|") + `)\b`)
	allowed := regexp.MustCompile(`(?i)\bdo[\s\v]+(?:nothing|update)\b`)
	columnWord := regexp.MustCompile(`(?i)^(?:call|release)$`)
	seen := map[string]int{}
	for seed := range uint64(4_000) {
		random := rand.New(rand.NewPCG(seed, 2))
		sql := starts[random.IntN(len(starts))]
		for range 1 + random.IntN(8) {
			sql += fragments[random.IntN(len(fragments))]
		}
		kind := "any"
		if strings.HasPrefix(sql, "with") {
			kind = "read"
		}
		if ValidateDbSQL(sql, dbPlaceholderArity(sql), kind) != "" {
			continue
		}
		code, quoted, certain := dbTextOutsideQuotes(sql)
		if certain && allowed.MatchString(code) {
			code = allowed.ReplaceAllString(code, " upsert ")
			seen[actions]++
		}
		ascii := !strings.ContainsFunc(code, func(char rune) bool { return char > 127 })
		for _, marker := range []string{"--", "/*", ";"} {
			if strings.Contains(code, marker) {
				t.Fatalf("%q is accepted with %s outside quotes", sql, marker)
			}
			if strings.Contains(sql, marker) {
				seen[hidden]++
			}
		}
		for _, at := range listed.FindAllStringIndex(code, -1) {
			word, before, after := code[at[0]:at[1]], strings.TrimSpace(code[:at[0]]), strings.TrimSpace(code[at[1]:])
			if !ascii || !columnWord.MatchString(word) || before == "" || strings.HasPrefix(after, "(") {
				t.Fatalf("%q is accepted with %s outside quotes", sql, word)
			}
			seen[columns]++
		}
		for _, text := range quoted {
			if word := listed.FindString(text); word != "" {
				if !ascii || word != text {
					t.Fatalf("%q is accepted with %s in quotes", sql, word)
				}
				seen[quotedWords]++
			}
		}
	}
	for _, relaxed := range []string{columns, actions, hidden, quotedWords} {
		if seen[relaxed] < 20 {
			t.Errorf("only %d accepted statements with a %s: the generator proves too little", seen[relaxed], relaxed)
		}
	}
}

func TestDbToolInputsSkipQuotedPlaceholdersAndKeepExamplesValid(t *testing.T) {
	registry := NewRegistry()
	if err := registry.ValidatePartialInput("db.query.read", map[string]any{
		"credential": "customer-postgres", "sql": "\n select '$5' where 1 = $1", "params": "{{input.params}}",
	}); err != nil {
		t.Fatalf("a quoted placeholder must not count: %v", err)
	}
	if arity := dbPlaceholderArity("select $1" + strings.Repeat(",1", dbSQLTextMax)); arity != 0 {
		t.Fatalf("oversized sql must not be scanned: %d", arity)
	}
	for _, entry := range registry.CatalogEntries() {
		if err := registry.ValidateInput(entry.Name, entry.InputExample); err != nil {
			t.Errorf("%s example: %v", entry.Name, err)
		}
	}
}

func TestDbRegistrySemanticContract(t *testing.T) {
	registry := NewRegistry()
	if err := registry.ValidatePartialInput("db.query.read", map[string]any{
		"credential": "customer-postgres", "sql": "select $1",
	}); err != nil {
		t.Fatalf("partial proposal may leave the parameter binding unresolved: %v", err)
	}
	if err := registry.ValidateInput("db.query.read", map[string]any{
		"credential": "customer-postgres", "sql": "select $1",
	}); err == nil || !strings.Contains(err.Error(), "params length") {
		t.Fatalf("persisted query must close placeholder bindings: %v", err)
	}
	if err := registry.ValidateInput("db.query.read", map[string]any{
		"credential": "customer-postgres", "sql": "select $1", "params": []string{"active"},
		"maxRows": 10, "timeoutMs": json.Number("30000"),
	}); err != nil {
		t.Fatalf("safe Go-native numbers and typed params should validate: %v", err)
	}
	if err := registry.ValidateInput("db.schema.describe", map[string]any{
		"credential": "customer-postgres", "schema": "public", "tables": []string{"customers"},
	}); err != nil {
		t.Fatalf("typed table lists should validate: %v", err)
	}
	if err := registry.ValidateInput("db.query.transaction", map[string]any{
		"credential": "customer-postgres",
		"statements": []map[string]any{{"sql": "update customers set status = $1", "params": []string{"active"}}},
	}); err != nil {
		t.Fatalf("typed transaction lists should validate: %v", err)
	}

	tests := []struct {
		name    string
		tool    string
		input   map[string]any
		message string
	}{
		{name: "blank credential", tool: "db.query.read", input: map[string]any{"credential": " ", "sql": "select 1"}, message: "credential must be a trimmed"},
		{name: "fractional rows", tool: "db.query.read", input: map[string]any{"credential": "db", "sql": "select 1", "maxRows": 1.5}, message: "whole number"},
		{name: "excess timeout", tool: "db.query.read", input: map[string]any{"credential": "db", "sql": "select 1", "timeoutMs": dbTimeoutMsMax + 1}, message: "timeoutMs"},
		{name: "write through read", tool: "db.query.read", input: map[string]any{"credential": "db", "sql": "update customers set active = true"}, message: "only accepts SELECT"},
		{name: "duplicate tables", tool: "db.schema.describe", input: map[string]any{"credential": "db", "tables": []string{"Customers", "customers"}}, message: "unique case-insensitively"},
		{name: "unsafe schema", tool: "db.schema.describe", input: map[string]any{"credential": "db", "schema": "public;drop"}, message: "simple Postgres identifier"},
		{name: "oversized params", tool: "db.query.read", input: map[string]any{"credential": "db", "sql": "select $1", "params": []any{strings.Repeat("x", dbParamsMaxBytes)}}, message: "params exceed"},
		{name: "unknown transaction field", tool: "db.query.transaction", input: map[string]any{
			"credential": "db", "statements": []any{map[string]any{"sql": "select 1", "retry": true}},
		}, message: "unsupported field retry"},
		{name: "empty transaction", tool: "db.query.transaction", input: map[string]any{"credential": "db", "statements": []any{}}, message: "1..10"},
	}
	for _, test := range tests {
		t.Run(test.name, func(t *testing.T) {
			err := registry.ValidateInput(test.tool, test.input)
			if err == nil || !strings.Contains(err.Error(), test.message) {
				t.Fatalf("expected %q rejection, got %v", test.message, err)
			}
		})
	}
}

func TestDbBoundedIntAcceptsEverySafeIntegerRepresentation(t *testing.T) {
	for _, value := range []any{1, int32(2), uint64(3), float64(4), json.Number("5")} {
		got, message := dbBoundedInt(map[string]any{"limit": value}, "limit", 10, 10)
		if message != "" || got < 1 || got > 10 {
			t.Fatalf("value %#v rejected: got=%d message=%q", value, got, message)
		}
	}
}

// The static write-capability bit drives the sandbox dry-run skip.
func TestDbToolsWriteSideBits(t *testing.T) {
	registry := NewRegistry()
	for name, expected := range map[string]bool{
		"db.schema.describe": false, "db.query.read": false,
		"db.query.write": true, "db.query.transaction": true,
	} {
		if registry.IsWriteSide(name) != expected {
			t.Fatalf("%s writeSide must be %v", name, expected)
		}
	}
}

// Connection URLs and secret shapes never leave the envelope.
func TestSafeDbError(t *testing.T) {
	scrubbed := safeDbError(errors.New(`connect failed: postgres://user:hunter2@db.internal:5432/prod (token sk-abcdefghijklmnopqrstuvwxyz0123456789)`))
	if strings.Contains(scrubbed, "hunter2") || strings.Contains(scrubbed, "postgres://") ||
		strings.Contains(scrubbed, "sk-abcdefghijklmnop") {
		t.Fatalf("secret material leaked: %s", scrubbed)
	}
	if safeDbError(nil) != "database query failed" {
		t.Fatal("nil error needs the generic message")
	}
}

func TestDbJSONSafeFollowsTheColumnType(t *testing.T) {
	midnight := time.Date(2026, 12, 22, 0, 0, 0, 0, time.UTC)
	bogota := time.FixedZone("", -5*60*60)
	id := [16]byte{0xa0, 0xee, 0xbc, 0x99, 0x9c, 0x0b, 0x4e, 0xf8, 0xbb, 0x6d, 0x6b, 0xb9, 0xbd, 0x38, 0x0a, 0x11}
	interval := func(months, days int32, micros int64) pgtype.Interval {
		return pgtype.Interval{Months: months, Days: days, Microseconds: micros, Valid: true}
	}
	for _, test := range []struct {
		name  string
		value any
		oid   uint32
		want  any
	}{
		{"date", midnight, pgtype.DateOID, "2026-12-22"},
		{"date array", []any{midnight, nil}, pgtype.DateArrayOID, []any{"2026-12-22", nil}},
		{"date BC", time.Date(0, 12, 31, 0, 0, 0, 0, time.UTC), pgtype.DateOID, "0001-12-31 BC"},
		{"infinite date", pgtype.NegativeInfinity, pgtype.DateOID, "-infinity"},
		{"timestamp", midnight, pgtype.TimestampOID, "2026-12-22T00:00:00Z"},
		{"timestamptz array", []any{midnight.In(bogota)}, pgtype.TimestamptzArrayOID, []any{"2026-12-22T00:00:00Z"}},
		{"uuid", id, pgtype.UUIDOID, "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11"},
		{"bytea array", []any{[]byte{1, 2}}, pgtype.ByteaArrayOID, []any{"AQI="}},
		{"json array", []any{"2026-12-22", []any{1.0, nil}}, pgtype.JSONBOID, []any{"2026-12-22", []any{1.0, nil}}},
		{"time", pgtype.Time{Microseconds: 37_800_500_000, Valid: true}, pgtype.TimeOID, "10:30:00.5"},
		{"end of day", pgtype.Time{Microseconds: 86_400_000_000, Valid: true}, pgtype.TimeOID, "24:00:00"},
		{"zero interval", interval(0, 0, 0), pgtype.IntervalOID, "00:00:00"},
		{"interval", interval(14, 1, 14_706_700_000), pgtype.IntervalOID, "1 year 2 mons 1 day 04:05:06.7"},
		{"mixed signs", interval(-13, 5, -500_000), pgtype.IntervalOID, "-1 years -1 mons +5 days -00:00:00.5"},
		{"plus on the clock", interval(0, -1, 7_200_000_000), pgtype.IntervalOID, "-1 days +02:00:00"},
		{"smallest clock", interval(0, 0, math.MinInt64), pgtype.IntervalOID, "-2562047788:00:54.775808"},
		{"infinite interval", interval(math.MaxInt32, math.MaxInt32, math.MaxInt64), pgtype.IntervalOID, "infinity"},
		{"negative infinite interval", interval(math.MinInt32, math.MinInt32, math.MinInt64), pgtype.IntervalOID, "-infinity"},
	} {
		if got := dbJSONSafe(test.value, test.oid); !reflect.DeepEqual(got, test.want) {
			t.Errorf("%s: got %#v, want %#v", test.name, got, test.want)
		}
	}
}

func TestExplainDbParamNeverRepeatsTheValue(t *testing.T) {
	const textAdvice = "$2::int as a position or index, $2::numeric as any other number, $2::numeric::text as text"
	object := func(text string) any { return map[string]any{"k": "SECRET " + text} }
	refused := func(oid uint32, value any) error {
		_, err := pgtype.NewMap().Encode(oid, pgtype.TextFormatCode, value, nil)
		if err == nil {
			t.Fatalf("pgx must refuse %#v for oid %d", value, oid)
		}
		return err
	}
	for _, test := range []struct {
		oid            uint32
		value          any
		prefix, suffix string
	}{
		{pgtype.TextOID, 42.5, "parameter $2 is text in", textAdvice},
		{pgtype.VarcharOID, true, "parameter $2 is text in", textAdvice},
		{pgtype.BPCharOID, object(""), "parameter $2 is text in", textAdvice},
		{pgtype.NameOID, object(""), "parameter $2 is text in", textAdvice},
		{pgtype.TextArrayOID, []any{"7", 42.5}, "parameter $2 is text[] in", "$2::numeric[] as numbers, $2::numeric[]::text[] as text"},
		// A value that spells a type must not be taken for the type.
		{pgtype.TextArrayOID, []any{"7", object("format for uuid (OID 2950): y")}, "parameter $2 is text[] in", "$2::numeric[] as numbers, $2::numeric[]::text[] as text"},
		{pgtype.UUIDArrayOID, []any{object("format for text (OID 25): y")}, "parameter $2 is uuid[] in", "does not fit that type"},
		{pgtype.UUIDOID, object("format for text (OID 25): "), "parameter $2 is uuid in", "does not fit that type"},
		{0, []any{object("format for text (OID 25): ")}, "parameter $2 cannot be sent as given", "PostgreSQL array"},
	} {
		got := explainDbParam(fmt.Errorf("failed to encode args[1]: %w", refused(test.oid, test.value))).Error()
		if !strings.HasPrefix(got, test.prefix) || !strings.HasSuffix(got, test.suffix) ||
			strings.Contains(got, "SECRET") || strings.Contains(got, "42.5") || len(got) > 300 {
			t.Errorf("oid %d, %#v: %s", test.oid, test.value, got)
		}
	}
	// Without the position, or in a shape pgx does not use today.
	for _, err := range []error{
		refused(pgtype.TextOID, object("")),
		errors.New(`failed to encode args[0]: SECRET format for text (OID 25): `),
		errors.New(`cannot encode argument 1: "SECRET"`),
	} {
		if got := explainDbParam(err).Error(); !strings.Contains(got, "cannot be sent as given: pass a string") || strings.Contains(got, "SECRET") {
			t.Errorf("%v: %s", err, got)
		}
	}
	for _, err := range []error{errors.New("connection refused"), &pgconn.PgError{Message: `column "encode" does not exist`}} {
		if got := explainDbParam(err); got != err {
			t.Errorf("any other error must stay as it is: %v", got)
		}
	}
}
