package tools

import (
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"reflect"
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
