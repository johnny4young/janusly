// Postgres DB query tools (reference the source contract):
// credential-backed access to CUSTOMER-owned databases from workflow tool
// nodes.
//
// Invariants:
//   - The multi-tenant boundary is the org-scoped credential lookup
//     (orgId, kind "postgres", name). Customer SQL is never rewritten to
//     inject tenant predicates; the customer's DSN/role/schema/RLS/views
//     own row-level isolation inside the external DB.
//   - Workflow JSON stores only the credential NAME; the DSN resolves
//     through the Secret Store and neither the contract nor the URL is
//     ever echoed (safeDbError redacts postgres:// URLs + secret shapes).
//   - SQL validation rejects semicolons and, outside plain quoted values,
//     comments, DDL/session verbs, and placeholder/param mismatches.
//   - Pools are keyed org+credential: five per org and a process cap
//     (default 25), one connection each. Retired pools count until closed;
//     caller leases preserve in-flight work during credential rotation.
//   - Envelopes never throw; write tools carry WriteSide (dry-run skip).
package tools

import (
	"context"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"regexp"
	"sort"
	"strconv"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgconn"
	"github.com/jackc/pgx/v5/pgtype"

	"github.com/johnny4young/janusly/internal/signature"
)

const (
	dbMaxOrgPools            = 5
	dbMaxRowsDefault         = 100
	dbMaxRowsLimit           = 1_000
	dbMaxTransactionStmts    = 10
	dbMaxIdentifierLength    = 63
	dbSQLTextMax             = 20_000
	dbTimeoutMsDefault       = 30_000
	dbTimeoutMsMax           = 120_000
	dbSchemaDescribeRowLimit = 2_000
	dbDefaultRateLimitPerMin = 60
	dbParamsMaxBytes         = 256 << 10
	dbTransactionMaxBytes    = 512 << 10
)

var (
	dbSafeIdentifier   = regexp.MustCompile(`^[A-Za-z_][A-Za-z0-9_]*$`)
	dbCommentPattern   = regexp.MustCompile(`--|/\*`)
	dbDangerousPattern = regexp.MustCompile(`(?i)\b(create|alter|drop|truncate|grant|revoke|copy|listen|notify|vacuum|analyze|call|do|execute|prepare|deallocate|reset|show|begin|commit|rollback|savepoint|release)\b`)
	dbCTEWritePattern  = regexp.MustCompile(`(?i)\b(insert|update|delete|merge)\b`)
	dbPlaceholder      = regexp.MustCompile(`\$(\d+)`)
	dbPostgresURL      = regexp.MustCompile(`(?i)postgres(?:ql)?://\S+`)
	// pgx writes the position before the refused value and the type after it.
	dbEncodePosition = regexp.MustCompile(`^failed to encode args\[(\d+)\]: `)
	dbEncodeType     = regexp.MustCompile(` format for (\w+) \(OID \d+\): $`)
)

/* ---------------------------- SQL validation --------------------------- */

// FirstSQLVerb returns the lowercased first token.
func FirstSQLVerb(sql string) string {
	fields := strings.Fields(strings.TrimSpace(sql))
	if len(fields) == 0 {
		return ""
	}
	return strings.ToLower(fields[0])
}

func isWriteVerb(verb string) bool {
	return verb == "insert" || verb == "update" || verb == "delete"
}

// A possibly qualified name, in code whose quoted parts are empty.
const dbName = `[\w$"']+(?:[\s\v]*\.[\s\v]*[\w$"']+)*`

var (
	// Whole quoted parts, then what makes the end of a quote unclear.
	dbQuoted = regexp.MustCompile(`'(?:[^']|'')*'|"(?:[^"]|"")*"|['"]|\$(?:\D|$)`)
	// A listed word that is a whole string and not a command by itself.
	dbValueWord = regexp.MustCompile(`(?i)^'(create|alter|drop|truncate|grant|revoke|copy|listen|notify|call|do|execute|prepare|deallocate|reset|show|savepoint|release)'$`)
	// Group 1 is a listed word, and is empty for the action of an upsert.
	dbCodeWord   = regexp.MustCompile(`(?i)\bdo[\s\v]+(?:nothing|update)\b|` + dbDangerousPattern.String())
	dbColumnWord = regexp.MustCompile(`(?i)^(?:call|release)[\s\v]*(?:[^\s\v(]|$)`)
	// Without a group: column lists, a column plus a number, f() and f(*). The rest
	// may join or run text: an operator that starts like a select list's *, then
	// adjacent strings and (row).function, then a name before arguments or an operator.
	dbStep = regexp.MustCompile(`(?i)^(?:insert[\s\v]+into|with(?:[\s\v]+recursive)?)[\s\v]+` + dbName +
		`|\bon[\s\v]+conflict[\s\v]*\([^()']*\)[\s\v]*do\b|[\w"][\s\v]*[-+*/%][\s\v]*\d|(?:\bselect|[.,(])[\s\v]*\*([^\w\s\v$.,()'"]?)` +
		`|(["']{2}[\s\v]+["']{2}|\)[\s\v]*\.)|\b\w+[\s\v]*\([\s\v]*\*?[\s\v]*\)` +
		`|(` + dbName + `[\s\v]*\(|[^\w\s\v$.,()'"]+)`)
	// Comparisons, and keywords that PostgreSQL never takes as a function name.
	dbKnownStep = regexp.MustCompile(`(?i)^(?:|[<>]=?|<>|!=|=|(?:all|and|any|as|case|coalesce|else|exists|from|greatest|in|least|not|nullif|on|or|select|then|using|values|when|where)[\s\v]*\()$`)
)

// splitDbSQL returns every character outside quotes as code, and the quoted
// text that the checks must read too: none when plain, because it cannot run as
// SQL. If a quote could end elsewhere, code is empty and text is the statement.
func splitDbSQL(sql string) (code, text string, plain bool) {
	var quoted []string
	unclear, plain := strings.Contains(sql, `\`), true
	code = dbQuoted.ReplaceAllStringFunc(sql, func(part string) string {
		unclear = unclear || len(part) == 1 || part[0] == '$'
		plain = plain && (part[0] != '\'' || !dbDangerousPattern.MatchString(part) || dbValueWord.MatchString(part))
		quoted = append(quoted, part)
		return " " + part[:1] + part[:1] + " "
	})
	if unclear {
		return "", sql, false
	}
	// Go's (?i) also matches letters outside ASCII that PostgreSQL does not fold.
	plain = plain && !strings.ContainsFunc(code, func(char rune) bool { return char > 127 })
	// Code that joins text or passes it to a function may run it: dblink_exec
	// does, outside the read-only transaction.
	for _, step := range dbStep.FindAllStringSubmatch(code, -1) {
		plain = plain && step[1]+step[2] == "" && dbKnownStep.MatchString(step[3])
	}
	if plain {
		return code, "", true
	}
	return code, strings.Join(quoted, " "), false
}

// dbRefusedWord returns the first listed word, or "". It only reads: a word that
// is let through stays in the code that the other checks see.
func dbRefusedWord(code, text string, plain bool) string {
	for _, match := range dbCodeWord.FindAllStringSubmatchIndex(code, -1) {
		if match[2] < 0 || plain && match[2] > 0 && dbColumnWord.MatchString(code[match[2]:]) {
			continue
		}
		return code[match[2]:match[3]]
	}
	return dbDangerousPattern.FindString(text)
}

// ValidateDbSQL enforces the closed statement grammar for one statement.
// kind: "read" | "write" | "any".
func ValidateDbSQL(sql string, paramsLen int, kind string) string {
	trimmed := strings.TrimSpace(sql)
	if trimmed == "" {
		return "sql is required"
	}
	if len(trimmed) > dbSQLTextMax {
		return "sql is too large"
	}
	if strings.Contains(trimmed, ";") {
		return "sql must contain exactly one statement and no semicolon"
	}
	code, text, plain := splitDbSQL(trimmed)
	checked := code + " " + text
	if dbCommentPattern.MatchString(checked) {
		return "sql comments are not allowed"
	}
	// The error is stored in usage records, so it names only a listed word.
	if word := dbRefusedWord(code, text, plain); word != "" {
		hint := "pass text values in params"
		if code == "" {
			hint = "the statement has a backslash, a $ or an unclosed quote: pass that text in params, or quote the name"
		}
		return "sql verb is not allowed: " + strings.ToUpper(word) + " (" + hint + ")"
	}
	verb := FirstSQLVerb(trimmed)
	switch kind {
	case "read":
		if verb != "select" && verb != "with" {
			return "db.query.read only accepts SELECT statements"
		}
		if word := dbCTEWritePattern.FindString(checked); verb == "with" && word != "" {
			return "db.query.read only accepts SELECT statements: WITH contains " + strings.ToUpper(word)
		}
	case "write":
		if !isWriteVerb(verb) {
			return "db.query.write only accepts INSERT, UPDATE, or DELETE statements"
		}
	default:
		if verb != "select" && !isWriteVerb(verb) {
			return "transactions accept only SELECT, INSERT, UPDATE, or DELETE statements"
		}
	}
	return validateDbPlaceholders(checked, paramsLen)
}

func validateDbPlaceholders(sql string, paramsLen int) string {
	seen := map[int]bool{}
	max := 0
	for _, match := range dbPlaceholder.FindAllStringSubmatch(sql, -1) {
		n, err := strconv.Atoi(match[1])
		if err != nil || n <= 0 {
			return "sql placeholders must start at $1"
		}
		seen[n] = true
		if n > max {
			max = n
		}
	}
	for i := 1; i <= max; i++ {
		if !seen[i] {
			return "sql placeholders must be contiguous from $1"
		}
	}
	if paramsLen != max {
		return fmt.Sprintf("params length (%d) must match highest placeholder ($%d)", paramsLen, max)
	}
	return ""
}

func dbPlaceholderArity(sql string) int {
	sql = strings.TrimSpace(sql)
	if len(sql) > dbSQLTextMax {
		return 0 // ValidateDbSQL refuses it
	}
	code, text, _ := splitDbSQL(sql)
	maximum := 0
	for _, match := range dbPlaceholder.FindAllStringSubmatch(code+" "+text, -1) {
		value, err := strconv.Atoi(match[1])
		if err == nil && value > maximum {
			maximum = value
		}
	}
	return maximum
}

func validateDbIdentifier(value, field string) error {
	if value == "" || value != strings.TrimSpace(value) || len(value) > dbMaxIdentifierLength ||
		!dbSafeIdentifier.MatchString(value) {
		return fmt.Errorf("%s must be a simple Postgres identifier of at most %d bytes", field, dbMaxIdentifierLength)
	}
	return nil
}

func validateDbStringArray(raw any, field string, maximum int) ([]any, error) {
	items, ok := arrayItems(raw)
	if !ok || len(items) > maximum {
		return nil, fmt.Errorf("%s allows at most %d names", field, maximum)
	}
	seen := make(map[string]bool, len(items))
	for _, rawItem := range items {
		item, ok := rawItem.(string)
		if !ok {
			return nil, fmt.Errorf("%s entries must be strings", field)
		}
		if err := validateDbIdentifier(item, "table"); err != nil {
			return nil, err
		}
		canonical := strings.ToLower(item)
		if seen[canonical] {
			return nil, fmt.Errorf("%s entries must be unique case-insensitively", field)
		}
		seen[canonical] = true
	}
	return items, nil
}

func validateDbParams(raw any) ([]any, error) {
	params, ok := arrayItems(raw)
	if !ok || len(params) > 100 {
		return nil, fmt.Errorf("params allows at most 100 JSON values")
	}
	serialized, err := json.Marshal(raw)
	if err != nil || len(serialized) > dbParamsMaxBytes {
		return nil, fmt.Errorf("params exceed the %d byte bound", dbParamsMaxBytes)
	}
	return params, nil
}

func validateDbBound(input map[string]any, key string, maximum int, options InputValidationOptions) error {
	raw, present := input[key]
	if !present || isDeferredWholeTemplate(raw, options) {
		return nil
	}
	if _, ok := boundedWholeNumber(raw, 1, int64(maximum)); !ok {
		return fmt.Errorf("%s must be a whole number from 1 to %d", key, maximum)
	}
	return nil
}

func validateDbStatementInput(
	sqlRaw any,
	paramsRaw any,
	paramsPresent bool,
	kind string,
	options InputValidationOptions,
) error {
	paramsKnown := false
	paramsLength := 0
	if paramsPresent {
		if !isDeferredWholeTemplate(paramsRaw, options) {
			params, err := validateDbParams(paramsRaw)
			if err != nil {
				return err
			}
			paramsKnown = true
			paramsLength = len(params)
		}
	} else if options.RequireAll {
		paramsKnown = true
	}
	if isDeferredWholeTemplate(sqlRaw, options) {
		return nil
	}
	sql, ok := sqlRaw.(string)
	if !ok {
		return fmt.Errorf("sql must be a string")
	}
	if !paramsKnown {
		paramsLength = dbPlaceholderArity(sql)
	}
	if message := ValidateDbSQL(sql, paramsLength, kind); message != "" {
		return errors.New(message)
	}
	return nil
}

func validateDbCommonInput(input map[string]any, options InputValidationOptions) error {
	if err := validateTrimmedIdentifier(input, "credential", integrationCredentialMaxRunes, options); err != nil {
		return err
	}
	if err := validateDbBound(input, "timeoutMs", dbTimeoutMsMax, options); err != nil {
		return err
	}
	return nil
}

func validateDbSchemaInput(input map[string]any, options InputValidationOptions) error {
	if err := validateDbCommonInput(input, options); err != nil {
		return err
	}
	if raw, present := input["schema"]; present && !isDeferredWholeTemplate(raw, options) {
		if err := validateDbIdentifier(raw.(string), "schema"); err != nil {
			return err
		}
	}
	if raw, present := input["tables"]; present && !isDeferredWholeTemplate(raw, options) {
		_, err := validateDbStringArray(raw, "tables", 50)
		return err
	}
	return nil
}

func validateDbQueryInput(kind string) func(map[string]any, InputValidationOptions) error {
	return func(input map[string]any, options InputValidationOptions) error {
		if err := validateDbCommonInput(input, options); err != nil {
			return err
		}
		if err := validateDbBound(input, "maxRows", dbMaxRowsLimit, options); err != nil {
			return err
		}
		sqlRaw, sqlPresent := input["sql"]
		if !sqlPresent {
			return nil
		}
		paramsRaw, paramsPresent := input["params"]
		return validateDbStatementInput(sqlRaw, paramsRaw, paramsPresent, kind, options)
	}
}

func validateDbTransactionInput(input map[string]any, options InputValidationOptions) error {
	if err := validateDbCommonInput(input, options); err != nil {
		return err
	}
	if err := validateDbBound(input, "maxRowsPerStatement", dbMaxRowsLimit, options); err != nil {
		return err
	}
	raw, present := input["statements"]
	if !present || isDeferredWholeTemplate(raw, options) {
		return nil
	}
	statements, ok := arrayItems(raw)
	if !ok || len(statements) == 0 || len(statements) > dbMaxTransactionStmts {
		return fmt.Errorf("statements must list 1..%d entries", dbMaxTransactionStmts)
	}
	serialized, err := json.Marshal(raw)
	if err != nil || len(serialized) > dbTransactionMaxBytes {
		return fmt.Errorf("statements exceed the %d byte bound", dbTransactionMaxBytes)
	}
	for index, rawStatement := range statements {
		statement, ok := rawStatement.(map[string]any)
		if !ok {
			return fmt.Errorf("statements[%d] must be an object", index)
		}
		unknown := make([]string, 0)
		for field := range statement {
			if field != "sql" && field != "params" {
				unknown = append(unknown, field)
			}
		}
		sort.Strings(unknown)
		if len(unknown) > 0 {
			return fmt.Errorf("statements[%d] contains unsupported field %s", index, unknown[0])
		}
		sqlRaw, sqlPresent := statement["sql"]
		if !sqlPresent {
			return fmt.Errorf("statements[%d].sql is required", index)
		}
		paramsRaw, paramsPresent := statement["params"]
		if err := validateDbStatementInput(sqlRaw, paramsRaw, paramsPresent, "any", options); err != nil {
			return fmt.Errorf("statements[%d]: %w", index, err)
		}
	}
	return nil
}

/* ------------------------------ shaping -------------------------------- */

// dbJSONSafe needs the column type because pgx decodes date and timestamp to
// the same Go type. Array elements carry the OID of their array.
func dbJSONSafe(value any, oid uint32) any {
	switch typed := value.(type) {
	case time.Time:
		if oid == pgtype.DateOID || oid == pgtype.DateArrayOID {
			return dbDateText(typed)
		}
		return typed.UTC().Format(time.RFC3339Nano)
	case []byte:
		return base64.StdEncoding.EncodeToString(typed)
	case [16]byte:
		return uuid.UUID(typed).String()
	case pgtype.Time:
		return dbClockText(uint64(typed.Microseconds))
	case pgtype.Interval:
		return dbIntervalText(typed)
	case pgtype.InfinityModifier:
		return typed.String()
	case []any:
		for index, item := range typed {
			typed[index] = dbJSONSafe(item, oid)
		}
		return typed
	default:
		return value
	}
}

func dbDateText(date time.Time) string {
	if year := date.Year(); year <= 0 { // Go counts 1 BC as year 0
		return fmt.Sprintf("%04d-%s BC", 1-year, date.Format("01-02"))
	}
	return date.Format(time.DateOnly)
}

func dbClockText(micros uint64) string {
	const second, minute, hour = 1_000_000, 60_000_000, 3_600_000_000
	text := fmt.Sprintf("%02d:%02d:%02d", micros/hour, micros%hour/minute, micros%minute/second)
	if fraction := micros % second; fraction != 0 {
		text += strings.TrimRight(fmt.Sprintf(".%06d", fraction), "0")
	}
	return text
}

// dbIntervalText follows PostgreSQL's default interval style: a positive part
// takes a plus sign after a negative one, and only exactly 1 is singular.
func dbIntervalText(value pgtype.Interval) string {
	switch value {
	case pgtype.Interval{Microseconds: math.MaxInt64, Days: math.MaxInt32, Months: math.MaxInt32, Valid: true}:
		return "infinity"
	case pgtype.Interval{Microseconds: math.MinInt64, Days: math.MinInt32, Months: math.MinInt32, Valid: true}:
		return "-infinity"
	}
	parts := make([]string, 0, 4)
	plus := ""
	for _, part := range []struct {
		amount int32
		unit   string
	}{{value.Months / 12, "year"}, {value.Months % 12, "mon"}, {value.Days, "day"}} {
		switch {
		case part.amount == 0:
			continue
		case part.amount < 0:
			parts, plus = append(parts, fmt.Sprintf("%d %ss", part.amount, part.unit)), "+"
		case part.amount == 1:
			parts, plus = append(parts, plus+"1 "+part.unit), ""
		default:
			parts, plus = append(parts, fmt.Sprintf("%s%d %ss", plus, part.amount, part.unit)), ""
		}
	}
	if value.Microseconds < 0 {
		// Negate as unsigned: the minimum int64 has no positive counterpart.
		parts = append(parts, "-"+dbClockText(-uint64(value.Microseconds)))
	} else if value.Microseconds > 0 || len(parts) == 0 {
		parts = append(parts, plus+dbClockText(uint64(value.Microseconds)))
	}
	return strings.Join(parts, " ")
}

// repeatedDbColumns lists each name that a row object could not hold twice.
func repeatedDbColumns(fields []pgconn.FieldDescription) []string {
	seen := make(map[string]int, len(fields))
	var repeated []string
	for _, field := range fields {
		seen[field.Name]++
		if seen[field.Name] == 2 {
			repeated = append(repeated, strconv.Quote(field.Name))
		}
	}
	return repeated
}

func collectDbRows(rows pgx.Rows, maxRows int) ([]any, bool, error) {
	// Close on EVERY exit: a mid-iteration Values() failure used to return
	// with the rows still open, handing a dirty connection back to the
	// external pool (the caller's deferred rollback discards its error, so
	// the fault surfaced later, on someone else's query).
	defer rows.Close()
	fieldDescriptions := rows.FieldDescriptions()
	if repeated := repeatedDbColumns(fieldDescriptions); len(repeated) > 0 {
		// The advice goes first because safeDbError cuts long messages.
		return nil, false, fmt.Errorf("give each result column its own alias, for example o.id as order_id; repeated names: %s",
			strings.Join(repeated, ", "))
	}
	collected := make([]any, 0, maxRows)
	truncated := false
	for rows.Next() {
		if len(collected) >= maxRows {
			truncated = true
			break
		}
		values, err := rows.Values()
		if err != nil {
			return nil, false, err
		}
		record := map[string]any{}
		for index, field := range fieldDescriptions {
			record[string(field.Name)] = dbJSONSafe(values[index], field.DataTypeOID)
		}
		collected = append(collected, record)
	}
	rows.Close()
	if err := rows.Err(); err != nil { // safe after Close; the deferred Close is a no-op
		return nil, false, err
	}
	return collected, truncated, nil
}

// explainDbParam replaces pgx's refusal to encode a parameter, which quotes the
// value. A number is not converted to text: PostgreSQL also reports text for a
// type it could not infer, as in $1 < $2, where numbers would compare as text.
func explainDbParam(err error) error {
	var serverError *pgconn.PgError
	if errors.As(err, &serverError) || !strings.Contains(err.Error(), "encode") {
		return err
	}
	name := "a parameter"
	if position := dbEncodePosition.FindStringSubmatch(err.Error()); position != nil {
		index, _ := strconv.Atoi(position[1])
		name = fmt.Sprintf("parameter $%d", index+1)
		switch kind := refusedDbParamType(errors.Unwrap(err)); kind {
		case "":
		case "text", "varchar", "bpchar", "name":
			return fmt.Errorf("%[1]s is text in this query and takes only strings: pass a string for text or a long id, or cast a number: $%[2]d::int as a position or index, $%[2]d::numeric as any other number, $%[2]d::numeric::text as text", name, index+1)
		case "_text", "_varchar", "_bpchar", "_name":
			return fmt.Errorf("%[1]s is text[] in this query and takes only strings: pass an array of strings for text or long ids, or cast an array of numbers: $%[2]d::numeric[] as numbers, $%[2]d::numeric[]::text[] as text", name, index+1)
		default:
			if element, isArray := strings.CutPrefix(kind, "_"); isArray {
				kind = element + "[]"
			}
			return fmt.Errorf("%s is %s in this query and the value sent does not fit that type", name, kind)
		}
	}
	return fmt.Errorf(`%s cannot be sent as given: pass a string, such as JSON text for a json or jsonb value, or {"a","b"} for a PostgreSQL array`, name)
}

// refusedDbParamType returns pgx's name for the type, or "" when it has none.
// Cutting the wrapped cause leaves the type last, so the value cannot forge it.
func refusedDbParamType(err error) string {
	cause := errors.Unwrap(err)
	if cause == nil {
		return ""
	}
	match := dbEncodeType.FindStringSubmatch(strings.TrimSuffix(err.Error(), cause.Error()))
	if match == nil {
		return ""
	}
	return match[1]
}

// safeDbError redacts connection URLs and secret shapes; never empty.
// redactedValues carries the RESOLVED credential material (the DSN):
// pgx quotes the whole connection string verbatim in parse failures, and
// a credential whose secretRef points at a process environment variable
// would otherwise echo that variable's value straight back to the
// workflow author through the tool envelope. Value-based redaction is
// the same posture safePersistPayload takes for persisted payloads —
// shape-based scrubbing alone cannot catch an arbitrary secret.
func safeDbError(err error, redactedValues ...string) string {
	raw := "database query failed"
	if err != nil && err.Error() != "" {
		raw = err.Error()
	}
	for _, value := range redactedValues {
		if strings.TrimSpace(value) != "" {
			raw = strings.ReplaceAll(raw, value, "[redacted]")
		}
	}
	scrubbed := strings.TrimSpace(signature.ScrubSecretShapes(dbPostgresURL.ReplaceAllString(raw, "[REDACTED_POSTGRES_URL]")))
	if scrubbed == "" {
		return "database query failed"
	}
	if len(scrubbed) > 300 {
		return truncateUTF8(scrubbed, 300) + "…"
	}
	return scrubbed
}

func truncateUTF8(s string, maxBytes int) string {
	if len(s) <= maxBytes {
		return s
	}
	for maxBytes > 0 && !utf8.RuneStart(s[maxBytes]) {
		maxBytes--
	}
	return s[:maxBytes]
}

/* --------------------------- catalog entries --------------------------- */

func dbTools() []Definition {
	unavailable := func(_ context.Context, _ map[string]any) (map[string]any, error) {
		return map[string]any{"ok": false, "dispatched": false, "error": "integration tools require run context", "latencyMs": 0}, nil
	}
	return []Definition{
		{
			Name:        "db.schema.describe",
			Description: "Describe tables and columns from a stored Postgres credential without running arbitrary SQL.",
			Required:    []string{"credential"},
			Optional:    []string{"schema", "tables"},
			Fields: []Field{
				{Name: "credential", Type: "string", Required: true},
				{Name: "schema", Type: "string"},
				{Name: "tables", Type: "array"},
			},
			InputExample: map[string]any{"credential": "customer-postgres", "schema": "public", "tables": []any{"customers"}},
			Validate:     validateDbSchemaInput,
			Execute:      unavailable,
		},
		{
			Name:        "db.query.read",
			Description: "Run a parameterized SELECT against a stored Postgres credential and return bounded rows.",
			Required:    []string{"credential", "sql"},
			Optional:    []string{"params", "maxRows", "timeoutMs"},
			Fields: []Field{
				{Name: "credential", Type: "string", Required: true},
				{Name: "sql", Type: "string", Required: true},
				{Name: "params", Type: "array"},
				{Name: "maxRows", Type: "number"},
				{Name: "timeoutMs", Type: "number"},
			},
			InputExample: map[string]any{
				"credential": "customer-postgres",
				"sql":        "select id, email from customers where status = $1", "params": []any{"active"},
			},
			Validate: validateDbQueryInput("read"),
			Execute:  unavailable,
		},
		{
			Name:        "db.query.write",
			Description: "Run one parameterized INSERT, UPDATE, or DELETE against a stored Postgres credential.",
			Required:    []string{"credential", "sql"},
			Optional:    []string{"params", "maxRows", "timeoutMs"},
			Fields: []Field{
				{Name: "credential", Type: "string", Required: true},
				{Name: "sql", Type: "string", Required: true},
				{Name: "params", Type: "array"},
				{Name: "maxRows", Type: "number"},
				{Name: "timeoutMs", Type: "number"},
			},
			InputExample: map[string]any{
				"credential": "customer-postgres",
				"sql":        "insert into customers (id, status) values ($1, $2) on conflict (id) do update set status = excluded.status", "params": []any{"cus_123", "active"},
			},
			Validate:  validateDbQueryInput("write"),
			WriteSide: true,
			Execute:   unavailable,
		},
		{
			Name:        "db.query.transaction",
			Description: "Run a bounded transaction of parameterized Postgres SELECT/DML statements through a stored credential.",
			Required:    []string{"credential", "statements"},
			Optional:    []string{"maxRowsPerStatement", "timeoutMs"},
			Fields: []Field{
				{Name: "credential", Type: "string", Required: true},
				{Name: "statements", Type: "array", Required: true},
				{Name: "maxRowsPerStatement", Type: "number"},
				{Name: "timeoutMs", Type: "number"},
			},
			InputExample: map[string]any{
				"credential": "customer-postgres",
				"statements": []any{
					map[string]any{"sql": "update customers set status = $1 where id = $2", "params": []any{"active", "cus_123"}},
					map[string]any{"sql": "select id, status from customers where id = $1", "params": []any{"cus_123"}},
				},
			},
			Validate:  validateDbTransactionInput,
			WriteSide: true,
			Execute:   unavailable,
		},
	}
}

/* ------------------------------ execution ------------------------------ */

type dbStatement struct {
	sql    string
	params []any
}

func dbBoundedInt(input map[string]any, key string, fallback, max int) (int, string) {
	raw, present := input[key]
	if !present {
		return fallback, ""
	}
	value, ok := boundedWholeNumber(raw, 1, int64(max))
	if !ok {
		return 0, key + " out of range"
	}
	return int(value), ""
}

// executeDbTool dispatches the four db.* tools through the chokepoint.
// dbToolPlan is everything a database tool validated before touching the
// gate: the statements to run, the row and time bounds, and whether the
// transaction is read-only.
type dbToolPlan struct {
	statements []dbStatement
	maxRows    int
	timeoutMs  int
	readOnly   bool
}

// planDbTool validates the input BEFORE the gate — bad SQL must not consume
// rate budget. It returns the operator-facing message on rejection.
func planDbTool(name string, input map[string]any) (dbToolPlan, string) {
	plan := dbToolPlan{readOnly: name == "db.schema.describe" || name == "db.query.read"}
	maxRowsKey := "maxRows"
	if name == "db.query.transaction" {
		maxRowsKey = "maxRowsPerStatement"
	}
	var boundError string
	if plan.maxRows, boundError = dbBoundedInt(input, maxRowsKey, dbMaxRowsDefault, dbMaxRowsLimit); boundError != "" {
		return plan, boundError
	}
	if plan.timeoutMs, boundError = dbBoundedInt(input, "timeoutMs", dbTimeoutMsDefault, dbTimeoutMsMax); boundError != "" {
		return plan, boundError
	}
	switch name {
	case "db.schema.describe":
		if schema, present := input["schema"].(string); present && !dbSafeIdentifier.MatchString(schema) {
			return plan, "schema must be a simple Postgres identifier"
		}
		if rawTables, present := input["tables"]; present {
			tables, ok := arrayItems(rawTables)
			if !ok {
				return plan, "tables must be an array"
			}
			if len(tables) > 50 {
				return plan, "tables allows at most 50 names"
			}
			for _, rawTable := range tables {
				table, ok := rawTable.(string)
				if !ok || len(table) > dbMaxIdentifierLength || !dbSafeIdentifier.MatchString(table) {
					return plan, "table names must be simple Postgres identifiers"
				}
			}
		}
	case "db.query.read", "db.query.write":
		sql, _ := input["sql"].(string)
		params := []any(nil)
		if rawParams, present := input["params"]; present {
			params, _ = arrayItems(rawParams)
		}
		if len(params) > 100 {
			return plan, "params allows at most 100 values"
		}
		kind := "read"
		if name == "db.query.write" {
			kind = "write"
		}
		if message := ValidateDbSQL(sql, len(params), kind); message != "" {
			return plan, message
		}
		plan.statements = []dbStatement{{sql: strings.TrimSpace(sql), params: params}}
	case "db.query.transaction":
		rawStatements, ok := arrayItems(input["statements"])
		if !ok || len(rawStatements) == 0 || len(rawStatements) > dbMaxTransactionStmts {
			return plan, fmt.Sprintf("statements must list 1..%d entries", dbMaxTransactionStmts)
		}
		for _, rawStatement := range rawStatements {
			entry, ok := rawStatement.(map[string]any)
			if !ok {
				return plan, "statements entries must be objects"
			}
			sql, _ := entry["sql"].(string)
			params := []any(nil)
			if rawParams, present := entry["params"]; present {
				params, _ = arrayItems(rawParams)
			}
			if len(params) > 100 {
				return plan, "params allows at most 100 values"
			}
			if message := ValidateDbSQL(sql, len(params), "any"); message != "" {
				return plan, message
			}
			plan.statements = append(plan.statements, dbStatement{sql: strings.TrimSpace(sql), params: params})
		}
	}
	return plan, ""
}

// runDbTool executes the planned statements inside tx and shapes the
// tool's result; the caller commits, records usage and adds the envelope.
func runDbTool(ctx context.Context, tx pgx.Tx, name string, input map[string]any, plan dbToolPlan) (map[string]any, error) {
	statements := plan.statements
	switch name {
	case "db.schema.describe":
		schema, _ := input["schema"].(string)
		rawTables := []any(nil)
		if value, present := input["tables"]; present {
			rawTables, _ = arrayItems(value)
		}
		sql, params := buildSchemaDescribeQuery(schema, rawTables)
		rows, err := tx.Query(ctx, sql, params...)
		if err != nil {
			return nil, err
		}
		collected, _, err := collectDbRows(rows, dbSchemaDescribeRowLimit+1)
		if err != nil {
			return nil, err
		}
		truncated := len(collected) > dbSchemaDescribeRowLimit
		if truncated {
			collected = collected[:dbSchemaDescribeRowLimit]
		}
		return map[string]any{"tables": shapeSchemaRows(collected), "truncated": truncated}, nil

	case "db.query.read":
		statement := statements[0]
		wrapped := fmt.Sprintf("select * from (%s) as janusly_db_query limit %d", statement.sql, plan.maxRows+1)
		rows, err := tx.Query(ctx, wrapped, statement.params...)
		if err != nil {
			return nil, explainDbParam(err)
		}
		collected, truncated, err := collectDbRows(rows, plan.maxRows)
		if err != nil {
			return nil, err
		}
		return map[string]any{"rows": collected, "rowCount": len(collected), "truncated": truncated}, nil

	case "db.query.write":
		statement := statements[0]
		rows, err := tx.Query(ctx, statement.sql, statement.params...)
		if err != nil {
			return nil, explainDbParam(err)
		}
		collected, truncated, err := collectDbRows(rows, plan.maxRows)
		if err != nil {
			return nil, err
		}
		rowCount := int(rows.CommandTag().RowsAffected())
		return map[string]any{"rows": collected, "rowCount": rowCount, "truncated": truncated}, nil

	default: // db.query.transaction
		results := make([]any, 0, len(statements))
		for index, statement := range statements {
			sql := statement.sql
			if FirstSQLVerb(sql) == "select" {
				sql = fmt.Sprintf("select * from (%s) as janusly_db_query limit %d", sql, plan.maxRows+1)
			}
			rows, err := tx.Query(ctx, sql, statement.params...)
			if err != nil {
				return nil, fmt.Errorf("statements[%d]: %w", index, explainDbParam(err))
			}
			collected, truncated, err := collectDbRows(rows, plan.maxRows)
			if err != nil {
				return nil, fmt.Errorf("statements[%d]: %w", index, err)
			}
			rowCount := len(collected)
			// A SELECT tag also counts the extra row read to detect truncation.
			if tag := rows.CommandTag(); !tag.Select() {
				rowCount = int(tag.RowsAffected())
			}
			results = append(results, map[string]any{"rows": collected, "rowCount": rowCount, "truncated": truncated})
		}
		return map[string]any{"results": results}, nil
	}
}

func executeDbTool(ctx context.Context, name string, input map[string]any, deps *IntegrationDeps) map[string]any {
	start := time.Now()
	latency := func() int { return int(time.Since(start).Milliseconds()) }
	credential, _ := input["credential"].(string)
	if credential == "" {
		return envelopePreDispatchError(name+" requires credential", latency())
	}
	record := func(ok bool, errMessage string) {
		if deps != nil && deps.Record != nil {
			deps.Record(name, credential, ok, 0, errMessage, latency())
		}
	}
	answerError := func(message string) map[string]any {
		record(false, message)
		return envelopeError(message, latency())
	}
	answerPreDispatchError := func(message string) map[string]any {
		record(false, message)
		return envelopePreDispatchError(message, latency())
	}
	if deps == nil || deps.Gate == nil {
		return envelopePreDispatchError("integration tools require run context", latency())
	}
	if deps.DBPools == nil {
		return answerPreDispatchError("external database pools not configured")
	}
	plan, rejected := planDbTool(name, input)
	if rejected != "" {
		return answerPreDispatchError(rejected)
	}

	ctx, cancel := context.WithTimeout(ctx, time.Duration(plan.timeoutMs)*time.Millisecond)
	defer cancel()

	rateLimit := dbDefaultRateLimitPerMin
	if deps.RateLimitPerMin != nil {
		rateLimit = deps.RateLimitPerMin("db", dbDefaultRateLimitPerMin)
	}
	dsn, gateError := deps.Gate(ctx, name, "postgres", credential, rateLimit)
	if gateError != "" {
		return answerPreDispatchError(gateError)
	}
	orgID := ""
	if deps.OrgID != nil {
		orgID = deps.OrgID()
	}
	// From here on every error may quote the resolved DSN verbatim.
	safeErr := func(err error) string { return safeDbError(err, dsn) }
	lease, err := deps.DBPools.acquire(ctx, orgID, credential, dsn)
	if err != nil {
		return answerPreDispatchError(safeErr(err))
	}

	defer lease.Release()

	txOptions := pgx.TxOptions{}
	if plan.readOnly {
		txOptions.AccessMode = pgx.ReadOnly
	}
	tx, err := lease.pool.BeginTx(ctx, txOptions)
	if err != nil {
		return answerPreDispatchError(safeErr(err))
	}
	defer func() { _ = tx.Rollback(ctx) }()
	if _, err := tx.Exec(ctx, fmt.Sprintf("set local statement_timeout = %d", plan.timeoutMs)); err != nil {
		return answerPreDispatchError(safeErr(err))
	}
	result, err := runDbTool(ctx, tx, name, input, plan)
	if err != nil {
		// Never committed, so nothing was applied; only a failed commit is ambiguous.
		return answerPreDispatchError(safeErr(err))
	}
	if err := tx.Commit(ctx); err != nil {
		return answerError(safeErr(err))
	}
	record(true, "")
	result["ok"] = true
	result["latencyMs"] = latency()
	return result
}

func buildSchemaDescribeQuery(schema string, rawTables []any) (string, []any) {
	params := []any{}
	clauses := []string{"table_schema not in ('pg_catalog', 'information_schema')"}
	if schema != "" {
		params = append(params, schema)
		clauses = append(clauses, fmt.Sprintf("table_schema = $%d", len(params)))
	}
	if len(rawTables) > 0 {
		tables := make([]string, 0, len(rawTables))
		for _, rawTable := range rawTables {
			if table, ok := rawTable.(string); ok {
				tables = append(tables, table)
			}
		}
		params = append(params, tables)
		clauses = append(clauses, fmt.Sprintf("table_name = any($%d::text[])", len(params)))
	}
	sql := fmt.Sprintf(`select table_schema, table_name, column_name, data_type, is_nullable, ordinal_position
from information_schema.columns
where %s
order by table_schema, table_name, ordinal_position
limit %d`, strings.Join(clauses, " and "), dbSchemaDescribeRowLimit+1)
	return sql, params
}

func shapeSchemaRows(rows []any) []any {
	type tableShape struct {
		schema  string
		name    string
		columns []any
	}
	order := []string{}
	byTable := map[string]*tableShape{}
	for _, rawRow := range rows {
		row, ok := rawRow.(map[string]any)
		if !ok {
			continue
		}
		schema := fmt.Sprint(row["table_schema"])
		name := fmt.Sprint(row["table_name"])
		key := schema + "\x00" + name
		table, present := byTable[key]
		if !present {
			table = &tableShape{schema: schema, name: name}
			byTable[key] = table
			order = append(order, key)
		}
		ordinal := 0.0
		if value, ok := row["ordinal_position"].(float64); ok {
			ordinal = value
		} else if value, ok := row["ordinal_position"].(int32); ok {
			ordinal = float64(value)
		}
		table.columns = append(table.columns, map[string]any{
			"name":            fmt.Sprint(row["column_name"]),
			"type":            fmt.Sprint(row["data_type"]),
			"nullable":        row["is_nullable"] == "YES",
			"ordinalPosition": ordinal,
		})
	}
	out := make([]any, 0, len(order))
	for _, key := range order {
		out = append(out, map[string]any{
			"schema": byTable[key].schema, "name": byTable[key].name, "columns": byTable[key].columns,
		})
	}
	return out
}
