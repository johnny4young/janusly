package orgcatalog

import (
	"context"
	"encoding/json"
	"errors"
	"maps"
	"strings"
	"testing"

	"github.com/johnny4young/janusly/internal/grammar"
)

type memoryReader struct {
	entries map[string]Entry
	links   map[string][]Entry
}

func (m *memoryReader) key(orgID, typeSlug, externalKey string) string {
	return orgID + "|" + typeSlug + "|" + externalKey
}

func (m *memoryReader) linkKey(orgID, fromID, relation string) string {
	return orgID + "|" + fromID + "|" + relation
}

func (m *memoryReader) addEntry(orgID string, e Entry) {
	if m.entries == nil {
		m.entries = map[string]Entry{}
	}
	m.entries[m.key(orgID, e.Type, e.ExternalKey)] = e
}

func (m *memoryReader) addLink(orgID, fromID, relation string, target Entry) {
	if m.links == nil {
		m.links = map[string][]Entry{}
	}
	k := m.linkKey(orgID, fromID, relation)
	m.links[k] = append(m.links[k], target)
}

func (m *memoryReader) GetEntryByKey(_ context.Context, orgID, typeSlug, externalKey string) (Entry, bool, error) {
	e, ok := m.entries[m.key(orgID, typeSlug, externalKey)]
	return e, ok, nil
}

func (m *memoryReader) ListLinksByRelation(_ context.Context, orgID, fromEntryID, relation string) ([]Entry, error) {
	return m.links[m.linkKey(orgID, fromEntryID, relation)], nil
}

func TestSlugAndInputValidation(t *testing.T) {
	for _, valid := range []string{"service", "team-1", "env_prod", "a", strings.Repeat("a", 64)} {
		if err := ValidateSlug(valid); err != nil {
			t.Errorf("ValidateSlug(%q) unexpected error: %v", valid, err)
		}
		if err := ValidateRelation(valid); err != nil {
			t.Errorf("ValidateRelation(%q) unexpected error: %v", valid, err)
		}
	}
	for _, invalid := range []string{"", "Service", "-team", "_env", "has space", "a.b", strings.Repeat("a", 65)} {
		if err := ValidateSlug(invalid); !errors.Is(err, ErrInvalidInput) {
			t.Errorf("ValidateSlug(%q) = %v, want ErrInvalidInput", invalid, err)
		}
		if err := ValidateRelation(invalid); !errors.Is(err, ErrInvalidInput) {
			t.Errorf("ValidateRelation(%q) = %v, want ErrInvalidInput", invalid, err)
		}
	}

	for _, badKey := range []string{"", " leading", "trailing ", "bad\nkey", "zero\u200bwidth", strings.Repeat("k", 129)} {
		if err := ValidateExternalKey(badKey); !errors.Is(err, ErrInvalidInput) {
			t.Errorf("ValidateExternalKey(%q) = %v, want ErrInvalidInput", badKey, err)
		}
	}

	if _, err := ValidateLookupPath(""); err != nil {
		t.Fatalf("empty path should be valid: %v", err)
	}
	for _, badPath := range []string{"a..b", ".a", "a.", "__proto__", "owned_by.constructor", "owned_by.prototype", "bad space"} {
		if _, err := ValidateLookupPath(badPath); !errors.Is(err, ErrInvalidInput) {
			t.Errorf("ValidateLookupPath(%q) = %v, want ErrInvalidInput", badPath, err)
		}
	}
	if _, err := ValidateLookupPath("a.b.c.d"); !errors.Is(err, ErrHopLimitExceeded) {
		t.Fatalf("4-segment path should fail with ErrHopLimitExceeded, got %v", err)
	}
}

func TestSanitizeAttributesRedactsSecretsAndProtectsInput(t *testing.T) {
	syntheticAnthropic := "sk-" + "ant-abcdefghijklmnopqrstuvwx"
	syntheticGitHub := "ghp" + "_abcdefghijklmnopqrstuvwxyz1234"
	original := map[string]any{
		"slack_channel": "#payments-oncall",
		"api_key":       "plain-key-value",
		"token":         "secret-tok",
		"note":          "use " + syntheticAnthropic + " or " + syntheticGitHub,
		"nested": map[string]any{
			"password": "hunter2",
			"runbook":  "https://wiki.internal/payments",
			"list":     []any{"ok", "Bearer abcdefghijklmnopqrstuvwxyz123456"},
		},
	}
	snapshot := maps.Clone(original)

	clean, redacted, err := SanitizeAttributes(original)
	if err != nil {
		t.Fatalf("SanitizeAttributes failed: %v", err)
	}
	if redacted < 5 {
		t.Fatalf("expected at least 5 redacted items, got %d", redacted)
	}
	if clean["slack_channel"] != "#payments-oncall" {
		t.Fatalf("non-secret attribute altered: %v", clean["slack_channel"])
	}
	if clean["api_key"] != "[redacted]" || clean["token"] != "[redacted]" {
		t.Fatalf("sensitive keys not redacted: %+v", clean)
	}
	note := clean["note"].(string)
	if strings.Contains(note, "sk-ant-") || strings.Contains(note, "ghp_") || !strings.Contains(note, "[redacted]") {
		t.Fatalf("secret shapes survived in note: %q", note)
	}
	nested := clean["nested"].(map[string]any)
	if nested["password"] != "[redacted]" {
		t.Fatalf("nested password not redacted: %+v", nested)
	}
	list := nested["list"].([]any)
	if strings.Contains(list[1].(string), "Bearer ") {
		t.Fatalf("bearer token survived in slice: %v", list[1])
	}
	if original["api_key"] != snapshot["api_key"] {
		t.Fatal("SanitizeAttributes mutated caller input map")
	}

	if _, _, err := SanitizeAttributes(map[string]any{"__proto__": "bad"}); !errors.Is(err, ErrInvalidInput) {
		t.Fatalf("prototype key must be rejected: %v", err)
	}
	if _, _, err := SanitizeAttributes(map[string]any{"big": strings.Repeat("x", MaxAttributesBytes+1)}); !errors.Is(err, ErrInvalidInput) {
		t.Fatalf("oversized attributes must be rejected: %v", err)
	}
}

func TestLookupBoundedTwoHopsCyclesAndFallback(t *testing.T) {
	reader := &memoryReader{}
	const org = "org-1"

	svc := Entry{
		ID: "e-svc", Type: "service", ExternalKey: "payments", Name: "Payments API",
		Attributes: map[string]any{"tier": "tier-0"}, Source: "git",
	}
	team := Entry{
		ID: "e-team", Type: "team", ExternalKey: "payments-eng", Name: "Payments Eng",
		Attributes: map[string]any{"slack_channel": "#payments-oncall"}, Source: "git",
	}
	sre := Entry{
		ID: "e-sre", Type: "team", ExternalKey: "platform-sre", Name: "Platform SRE",
		Attributes: map[string]any{"slack_channel": "#sre-escalation", "pagerduty_service": "PD-99"}, Source: "git",
	}
	exec := Entry{
		ID: "e-exec", Type: "team", ExternalKey: "vp-eng", Name: "VP Engineering",
		Attributes: map[string]any{"slack_channel": "#exec"}, Source: "git",
	}
	fallbackSvc := Entry{
		ID: "e-default", Type: "service", ExternalKey: "default", Name: "Default Service",
		Attributes: map[string]any{"tier": "tier-3"}, Source: "git",
	}

	for _, e := range []Entry{svc, team, sre, exec, fallbackSvc} {
		reader.addEntry(org, e)
	}
	reader.addLink(org, svc.ID, "owned_by", team)
	reader.addLink(org, team.ID, "escalates_to", sre)
	reader.addLink(org, sre.ID, "escalates_to", exec)
	reader.addLink(org, fallbackSvc.ID, "owned_by", sre)

	// 0-hop entry lookup
	res, err := Lookup(context.Background(), reader, org, "service", "payments", "")
	if err != nil || !res.Found || res.Hops != 0 || res.Entry == nil || res.Entry.ExternalKey != "payments" {
		t.Fatalf("0-hop entry lookup: res=%+v err=%v", res, err)
	}

	// 0-hop direct attribute
	res, err = Lookup(context.Background(), reader, org, "service", "payments", "tier")
	if err != nil || !res.Found || res.Hops != 0 || res.Value != "tier-0" {
		t.Fatalf("0-hop attribute lookup: res=%+v err=%v", res, err)
	}

	// 1-hop relation + attribute
	res, err = Lookup(context.Background(), reader, org, "service", "payments", "owned_by.slack_channel")
	if err != nil || !res.Found || res.Hops != 1 || res.Value != "#payments-oncall" {
		t.Fatalf("1-hop attribute lookup: res=%+v err=%v", res, err)
	}

	// 2-hop relation + attribute
	res, err = Lookup(context.Background(), reader, org, "service", "payments", "owned_by.escalates_to.pagerduty_service")
	if err != nil || !res.Found || res.Hops != 2 || res.Value != "PD-99" {
		t.Fatalf("2-hop attribute lookup: res=%+v err=%v", res, err)
	}

	// 3rd relation hop must fail with ErrHopLimitExceeded
	if _, err := Lookup(context.Background(), reader, org, "service", "payments", "owned_by.escalates_to.escalates_to"); !errors.Is(err, ErrHopLimitExceeded) {
		t.Fatalf("3rd relation hop should fail with ErrHopLimitExceeded, got %v", err)
	}

	// 4 segments fails at path validation with ErrHopLimitExceeded
	if _, err := Lookup(context.Background(), reader, org, "service", "payments", "owned_by.escalates_to.escalates_to.slack_channel"); !errors.Is(err, ErrHopLimitExceeded) {
		t.Fatalf("4-segment path should fail with ErrHopLimitExceeded, got %v", err)
	}

	// Cycle resistance: 2-node cycle A -> B -> A and self-loop C -> C
	cycA := Entry{ID: "cyc-a", Type: "team", ExternalKey: "cyc-a", Name: "Cycle A"}
	cycB := Entry{ID: "cyc-b", Type: "team", ExternalKey: "cyc-b", Name: "Cycle B"}
	cycSelf := Entry{ID: "cyc-self", Type: "team", ExternalKey: "cyc-self", Name: "Self"}
	reader.addEntry(org, cycA)
	reader.addEntry(org, cycB)
	reader.addEntry(org, cycSelf)
	reader.addLink(org, cycA.ID, "owned_by", cycB)
	reader.addLink(org, cycB.ID, "owned_by", cycA)
	reader.addLink(org, cycSelf.ID, "owned_by", cycSelf)

	res, err = Lookup(context.Background(), reader, org, "team", "cyc-a", "owned_by.owned_by")
	if err != nil || res.Found || !res.CycleDetected {
		t.Fatalf("2-node cycle must stop safely with CycleDetected=true: res=%+v err=%v", res, err)
	}
	res, err = Lookup(context.Background(), reader, org, "team", "cyc-self", "owned_by")
	if err != nil || res.Found || !res.CycleDetected {
		t.Fatalf("self-loop must stop safely with CycleDetected=true: res=%+v err=%v", res, err)
	}

	// Fallback / coalesce
	res, err = LookupCoalesce(context.Background(), reader, org, "service", []string{"unknown-svc", "default"}, "owned_by.slack_channel", "#fallback", true)
	if err != nil || !res.Found || res.UsedDefault || res.ResolvedKey == nil || *res.ResolvedKey != "default" || res.Value != "#sre-escalation" {
		t.Fatalf("coalesce fallback hit failed: res=%+v err=%v", res, err)
	}

	// Default when all candidate keys miss
	res, err = LookupCoalesce(context.Background(), reader, org, "service", []string{"unknown-1", "unknown-2"}, "owned_by.slack_channel", "#ops-triage", true)
	if err != nil || res.Found || !res.UsedDefault || res.Value != "#ops-triage" {
		t.Fatalf("coalesce default failed: res=%+v err=%v", res, err)
	}

	// Cross-org isolation: entries and links in org-2 never leak to org-1 and vice versa.
	otherOrg := "org-2"
	otherSvc := Entry{ID: "svc-other", Type: "service", ExternalKey: "payments", Name: "Other Payments", Attributes: map[string]any{"tier": "t2"}}
	otherTeam := Entry{ID: "team-other", Type: "team", ExternalKey: "other-team", Name: "Other Team", Attributes: map[string]any{"slack_channel": "#other"}}
	reader.addEntry(otherOrg, otherSvc)
	reader.addEntry(otherOrg, otherTeam)
	reader.addLink(otherOrg, otherSvc.ID, "owned_by", otherTeam)

	res, err = Lookup(context.Background(), reader, otherOrg, "service", "payments", "owned_by.slack_channel")
	if err != nil || !res.Found || res.Value != "#other" {
		t.Fatalf("org-2 lookup failed: res=%+v err=%v", res, err)
	}
	res, err = Lookup(context.Background(), reader, otherOrg, "service", "default", "owned_by.slack_channel")
	if err != nil || res.Found {
		t.Fatalf("org-2 must not see org-1 default service: res=%+v err=%v", res, err)
	}
}

func TestSanitizeAttributesRedactsEscalationSecrets(t *testing.T) {
	clean, redacted, err := SanitizeAttributes(map[string]any{
		"pagerduty_routing_key": "0123456789abcdef0123456789abcdef",
		"slackWebhookUrl":       "https://hooks.slack.com/services/T0/B0/abc",
		"db_password":           "hunter2",
		"dsn":                   "postgres://svc@db/app",
		"primary":               "postgres://svc:hunter2@db/app",
		"alerts":                "https://hooks.slack.com/services/T1/B1/def",
		"cache":                 "redis://:hunter2@cache:6379/0",
		"homepage":              "https://status.example.com:8443/payments",
		"slack_channel":         "#payments",
		"tier":                  1,
	})
	if err != nil {
		t.Fatal(err)
	}
	for _, key := range []string{"pagerduty_routing_key", "slackWebhookUrl", "db_password", "dsn", "primary", "alerts", "cache"} {
		if clean[key] != grammar.RedactedPlaceholder {
			t.Fatalf("%s must be redacted, got %v", key, clean[key])
		}
	}
	if redacted != 7 || clean["slack_channel"] != "#payments" || clean["tier"] != 1 || clean["homepage"] != "https://status.example.com:8443/payments" {
		t.Fatalf("unexpected sanitize result: redacted=%d %+v", redacted, clean)
	}
}

func TestLookupFinalSegmentPrefersRelationOverAttribute(t *testing.T) {
	reader := &memoryReader{}
	const org = "org-1"
	svc := Entry{ID: "e-svc", Type: "service", ExternalKey: "api", Name: "API", Attributes: map[string]any{"owner": "legacy-string"}}
	team := Entry{ID: "e-team", Type: "team", ExternalKey: "payments", Name: "Payments"}
	reader.addEntry(org, svc)
	reader.addEntry(org, team)
	reader.addLink(org, svc.ID, "owner", team)

	res, err := Lookup(context.Background(), reader, org, "service", "api", "owner")
	if err != nil || !res.Found || res.Hops != 1 || res.Entry == nil || res.Entry.ExternalKey != "payments" {
		t.Fatalf("a segment naming a relation and an attribute must resolve the relation: res=%+v err=%v", res, err)
	}
}

func TestPrepareSyncBatchRejectsUnconfirmedEmptyPrune(t *testing.T) {
	base := SyncInput{TypeSlug: "service", PruneMissing: true, Entries: []SyncEntryInput{}}
	if _, _, _, err := prepareSyncBatch(base); !errors.Is(err, ErrInvalidInput) {
		t.Fatalf("empty prune without confirmation: got %v", err)
	}
	base.AllowEmptyPrune = true
	if _, _, _, err := prepareSyncBatch(base); err != nil {
		t.Fatalf("confirmed empty prune: %v", err)
	}
	if _, _, _, err := prepareSyncBatch(SyncInput{TypeSlug: "service", Entries: []SyncEntryInput{}}); err != nil {
		t.Fatalf("empty batch without prune is a no-op: %v", err)
	}
}

func TestDecodedLargeIntegersStayExactAndEngineGetsFloat64(t *testing.T) {
	attrs := decodeSanitizedAttributes([]byte(`{"billing_id":9007199254740993,"nested":{"n":12345678901234567890}}`))
	if raw, _ := json.Marshal(attrs); string(raw) != `{"billing_id":9007199254740993,"nested":{"n":12345678901234567890}}` {
		t.Fatalf("read path lost precision: %s", raw)
	}

	reader := &memoryReader{}
	reader.addEntry("org-1", Entry{ID: "e1", Type: "account", ExternalKey: "acme", Name: "Acme", Attributes: attrs})
	res, err := Lookup(context.Background(), reader, "org-1", "account", "acme", "billing_id")
	if err != nil || !res.Found {
		t.Fatalf("lookup: %+v %v", res, err)
	}
	out := res.EngineMap()
	if _, ok := out["value"].(float64); !ok {
		t.Fatalf("engine value must be float64 for templates and conditions, got %T", out["value"])
	}
	res, _ = Lookup(context.Background(), reader, "org-1", "account", "acme", "")
	engineMap := res.EngineMap()
	entry, ok := engineMap["entry"].(map[string]any)
	if !ok {
		t.Fatalf("engine entry must be a plain map for grammar/schema evaluation, got %T", engineMap["entry"])
	}
	nested := entry["attributes"].(map[string]any)["nested"].(map[string]any)
	if _, ok := nested["n"].(float64); !ok {
		t.Fatalf("engine entry attributes must be float64, got %T", nested["n"])
	}
	if _, ok := attrs["billing_id"].(json.Number); !ok {
		t.Fatal("engine projection must not mutate the reader's attributes")
	}
}

func TestEngineMapEvaluatesInMemoryWithGrammarExpressions(t *testing.T) {
	reader := &memoryReader{}
	team := Entry{ID: "e-team", Type: "team", ExternalKey: "sre", Name: "SRE", Source: "hr"}
	svc := Entry{ID: "e-svc", Type: "service", ExternalKey: "api", Name: "API", Source: "git"}
	reader.addEntry("org-1", team)
	reader.addEntry("org-1", svc)
	reader.addLink("org-1", svc.ID, "owned_by", team)

	found, err := Lookup(context.Background(), reader, "org-1", "service", "api", "owned_by")
	if err != nil || !found.Found {
		t.Fatalf("found lookup: %+v %v", found, err)
	}
	foundScope := grammar.Scope{
		Context: map[string]any{
			"resolve": map[string]any{"output": map[string]any{"result": found.EngineMap()}},
		},
		Inputs: map[string]any{},
	}
	for _, expr := range []string{
		`context.resolve.output.result.entry.externalKey == "sre"`,
		`context.resolve.output.result.hops == 1`,
		`context.resolve.output.result.resolvedKey == "api"`,
	} {
		ok, err := grammar.EvaluateExpression(expr, foundScope)
		if err != nil || !ok {
			t.Fatalf("expression %q must pass on in-memory EngineMap, got ok=%v err=%v", expr, ok, err)
		}
	}

	missing, err := Lookup(context.Background(), reader, "org-1", "service", "unknown", "")
	if err != nil || missing.Found {
		t.Fatalf("missing lookup: %+v %v", missing, err)
	}
	missingMap := missing.EngineMap()
	if missingMap["entry"] != nil || missingMap["resolvedKey"] != nil {
		t.Fatalf("missing EngineMap must use untyped nil, got entry=%T resolvedKey=%T", missingMap["entry"], missingMap["resolvedKey"])
	}
	missingScope := grammar.Scope{
		Context: map[string]any{
			"resolve": map[string]any{"output": map[string]any{"result": missingMap}},
		},
		Inputs: map[string]any{},
	}
	ok, err := grammar.EvaluateExpression(`context.resolve.output.result.entry == null && context.resolve.output.result.resolvedKey == null`, missingScope)
	if err != nil || !ok {
		t.Fatalf("missing nil expression failed: ok=%v err=%v", ok, err)
	}
}

func TestSanitizeAttributesRejectsOutOfRangeJSONNumbers(t *testing.T) {
	for _, raw := range []string{"1e200000", "1e20000", "1e309", "1e-20000", "0e200000", "0e-200000", "not-a-number"} {
		if _, _, err := SanitizeAttributes(map[string]any{"n": json.Number(raw)}); !errors.Is(err, ErrInvalidInput) {
			t.Fatalf("SanitizeAttributes must reject out-of-range json.Number %q, got %v", raw, err)
		}
	}
	for _, raw := range []string{"0", "9007199254740993", "12345678901234567890", "-9223372036854775808", "1e308", "1e-308"} {
		clean, _, err := SanitizeAttributes(map[string]any{"n": json.Number(raw)})
		if err != nil {
			t.Fatalf("SanitizeAttributes must accept valid json.Number %q: %v", raw, err)
		}
		if got, ok := clean["n"].(json.Number); !ok || got.String() != raw {
			t.Fatalf("SanitizeAttributes altered valid json.Number %q -> %T %v", raw, clean["n"], clean["n"])
		}
	}
}

func TestSanitizeAttributesCapsFixedPointExpansion(t *testing.T) {
	for raw, want := range map[string]int{"42": 2, "1e308": 309, "1E+2": 3, "1.5e3": 4, "-1.5e-3": 7, "2.50": 4} {
		if got := fixedPointLen(raw); got != want {
			t.Fatalf("fixedPointLen(%q) = %d, want %d", raw, got, want)
		}
	}
	big := make([]any, 60)
	for i := range big {
		big[i] = json.Number("1e308")
	}
	if _, _, err := SanitizeAttributes(map[string]any{"big": big}); !errors.Is(err, ErrInvalidInput) {
		t.Fatalf("attributes that expand past MaxAttributesBytes in jsonb must be rejected, got %v", err)
	}
	underflow := json.Number("0." + strings.Repeat("0", 16100) + "1e-300")
	if _, _, err := SanitizeAttributes(map[string]any{"n": underflow}); !errors.Is(err, ErrInvalidInput) {
		t.Fatalf("a scale past PostgreSQL numeric limits must be rejected, got %v", err)
	}
	if _, _, err := SanitizeAttributes(map[string]any{"big": big[:10]}); err != nil {
		t.Fatalf("expansion under MaxAttributesBytes must pass: %v", err)
	}
}

func TestDecodeSanitizedAttributesPreservesExpandedNumericPayload(t *testing.T) {
	// PostgreSQL jsonb_out formats numeric in fixed-point decimal, so valid
	// scientific-notation floats accepted at sync time can expand past MaxAttributesBytes on read.
	expanded := `{"channel":"#ops","api_key":"secret-val","big":[` +
		strings.Repeat("1"+strings.Repeat("0", 300)+",", 60) + `0]}`
	if len(expanded) <= MaxAttributesBytes {
		t.Fatalf("fixture must exceed MaxAttributesBytes (%d), got %d", MaxAttributesBytes, len(expanded))
	}
	attrs := decodeSanitizedAttributes([]byte(expanded))
	if attrs["channel"] != "#ops" {
		t.Fatalf("expanded stored payload must not wipe non-secret attributes, got %+v", attrs["channel"])
	}
	if attrs["api_key"] != grammar.RedactedPlaceholder {
		t.Fatalf("read-side sanitization must still redact secrets, got %+v", attrs["api_key"])
	}
}
