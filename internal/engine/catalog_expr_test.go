package engine

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"slices"
	"strings"
	"testing"

	"github.com/jackc/pgx/v5/pgconn"

	"github.com/johnny4young/janusly/internal/domain"
	"github.com/johnny4young/janusly/internal/executors"
	"github.com/johnny4young/janusly/internal/grammar"
	"github.com/johnny4young/janusly/internal/orgcatalog"
)

type memoryCatalogReader struct {
	entries map[string]orgcatalog.Entry   // key: orgID|type|externalKey
	links   map[string][]orgcatalog.Entry // key: orgID|fromEntryID|relation
	err     error
}

func (m *memoryCatalogReader) GetEntryByKey(_ context.Context, orgID, typeSlug, externalKey string) (orgcatalog.Entry, bool, error) {
	if m.err != nil {
		return orgcatalog.Entry{}, false, m.err
	}
	entry, ok := m.entries[orgID+"|"+typeSlug+"|"+externalKey]
	return entry, ok, nil
}

func (m *memoryCatalogReader) ListLinksByRelation(_ context.Context, orgID, fromEntryID, relation string) ([]orgcatalog.Entry, error) {
	if m.err != nil {
		return nil, m.err
	}
	return m.links[orgID+"|"+fromEntryID+"|"+relation], nil
}

func fixtureCatalogReader() *memoryCatalogReader {
	teamA := orgcatalog.Entry{
		ID: "team-a-core", Type: "team", ExternalKey: "core", Name: "Core Team",
		Attributes: map[string]any{"approver": "alice@org-a.example", "channel": "#core-oncall"},
		Source:     "api",
	}
	serviceA := orgcatalog.Entry{
		ID: "svc-a-payments", Type: "service", ExternalKey: "payments", Name: "Payments",
		Attributes: map[string]any{"tier": "tier-1", "priority": json.Number("1")},
		Source:     "api",
	}
	teamB := orgcatalog.Entry{
		ID: "team-b-sec", Type: "team", ExternalKey: "sec", Name: "Org B Security",
		Attributes: map[string]any{"approver": "bob@org-b.example"},
		Source:     "api",
	}
	serviceB := orgcatalog.Entry{
		ID: "svc-b-secret", Type: "service", ExternalKey: "vault-ops", Name: "Vault Ops",
		Attributes: map[string]any{"tier": "tier-0"},
		Source:     "api",
	}
	return &memoryCatalogReader{
		entries: map[string]orgcatalog.Entry{
			"org-a|team|core":         teamA,
			"org-a|service|payments":  serviceA,
			"org-b|team|sec":          teamB,
			"org-b|service|vault-ops": serviceB,
		},
		links: map[string][]orgcatalog.Entry{
			"org-a|svc-a-payments|owner_team": {teamA},
			"org-b|svc-b-secret|owner_team":   {teamB},
		},
	}
}

func TestInlineCatalogApprovalAssigneeResolutionAndFallback(t *testing.T) {
	reader := fixtureCatalogReader()
	lookupA := newCatalogLookupFunc(t.Context(), reader, "org-a")
	approvalExec := executors.Registry()["approval"]

	approvalConfig := map[string]any{
		"message":  `Deploy {{context.trigger.output.service}}`,
		"assignee": `{{coalesce(catalog("service", context.trigger.output.service, "owner_team.approver"), "fallback-lead")}}`,
	}

	// Hit through 1-hop relation link (service -> owner_team -> approver).
	renderedHit, err := grammar.RenderTemplateWithRedactions(approvalConfig, map[string]any{
		"context": map[string]any{"trigger": map[string]any{"output": map[string]any{"service": "payments"}}},
		"inputs":  approvalConfig,
	}, grammar.RenderOptions{LookupCatalog: lookupA})
	if err != nil {
		t.Fatalf("render hit failed: %v", err)
	}
	if len(renderedHit.UnresolvedPaths) != 0 {
		t.Fatalf("unexpected unresolved paths on hit: %v", renderedHit.UnresolvedPaths)
	}
	waitHit, err := approvalExec(t.Context(), executors.Input{
		RunID: "run-1", NodeID: "approve", Config: renderedHit.Rendered.(map[string]any),
	})
	if err != nil {
		t.Fatalf("approval exec failed: %v", err)
	}
	if got := waitHit.(executors.Waiting).Metadata["assignee"]; got != "alice@org-a.example" {
		t.Fatalf("assignee = %v, want alice@org-a.example", got)
	}

	// Missing service falls back cleanly without unresolved-path taint.
	renderedFallback, err := grammar.RenderTemplateWithRedactions(approvalConfig, map[string]any{
		"context": map[string]any{"trigger": map[string]any{"output": map[string]any{"service": "unknown-svc"}}},
		"inputs":  approvalConfig,
	}, grammar.RenderOptions{LookupCatalog: lookupA})
	if err != nil {
		t.Fatalf("render fallback failed: %v", err)
	}
	if len(renderedFallback.UnresolvedPaths) != 0 {
		t.Fatalf("coalesce fallback must not taint UnresolvedPaths: %v", renderedFallback.UnresolvedPaths)
	}
	waitFallback, err := approvalExec(t.Context(), executors.Input{
		RunID: "run-2", NodeID: "approve", Config: renderedFallback.Rendered.(map[string]any),
	})
	if err != nil {
		t.Fatalf("approval fallback exec failed: %v", err)
	}
	if got := waitFallback.(executors.Waiting).Metadata["assignee"]; got != "fallback-lead" {
		t.Fatalf("assignee = %v, want fallback-lead", got)
	}
}

func TestInlineCatalogConditionAndEdgeEvaluation(t *testing.T) {
	reader := fixtureCatalogReader()
	lookupA := newCatalogLookupFunc(t.Context(), reader, "org-a")
	condExec := executors.Registry()["condition"]

	runContext := map[string]any{
		"trigger": map[string]any{"output": map[string]any{"service": "payments"}},
	}

	// Condition node with 2-arg dotted suffix AND json.Number normalization.
	out, err := condExec(t.Context(), executors.Input{
		Config: map[string]any{
			"expression": `catalog("service", context.trigger.output.service).tier === "tier-1" && catalog("service", context.trigger.output.service, "priority") === 1`,
		},
		Context:       runContext,
		LookupCatalog: lookupA,
	})
	if err != nil || out.(map[string]any)["result"] != true {
		t.Fatalf("condition node mismatch: out=%#v err=%v", out, err)
	}

	// Edge condition evaluation via edgeAllowsRun.
	wf, issues := domain.Parse([]byte(`{"nodes":[
		{"id":"trigger","type":"noop","config":{}},
		{"id":"tier1","type":"noop","config":{}},
		{"id":"other","type":"noop","config":{}}
	],"edges":[
		{"from":"trigger","to":"tier1","condition":"catalog(\"service\", context.trigger.output.service).tier === \"tier-1\""},
		{"from":"trigger","to":"other","condition":"catalog(\"service\", context.trigger.output.service).tier === \"tier-2\""}
	]}`))
	if len(issues) > 0 {
		t.Fatalf("parse failed: %+v", issues)
	}
	if allowed, err := edgeAllowsRun(wf, "tier1", runContext, lookupA); err != nil || !allowed {
		t.Fatalf("tier1 edge must allow run: allowed=%v err=%v", allowed, err)
	}
	if allowed, err := edgeAllowsRun(wf, "other", runContext, lookupA); err != nil || allowed {
		t.Fatalf("other edge must not allow run: allowed=%v err=%v", allowed, err)
	}
}

func TestInlineCatalogCrossOrgIsolation(t *testing.T) {
	reader := fixtureCatalogReader()
	lookupA := newCatalogLookupFunc(t.Context(), reader, "org-a")
	lookupB := newCatalogLookupFunc(t.Context(), reader, "org-b")

	// Tenant B sees its own vault-ops entry.
	bOK, err := grammar.EvaluateExpression(
		`catalog("service", "vault-ops").tier === "tier-0" && catalog("service", "vault-ops", "owner_team.approver") === "bob@org-b.example"`,
		grammar.Scope{Context: map[string]any{}, Inputs: map[string]any{}, LookupCatalog: lookupB},
	)
	if err != nil || !bOK {
		t.Fatalf("tenant B should read its own catalog entry: ok=%v err=%v", bOK, err)
	}

	// Tenant A cannot read tenant B's entry — behaves identically to missing.
	aCross, err := grammar.EvaluateExpression(
		`catalog("service", "vault-ops").tier === null`,
		grammar.Scope{Context: map[string]any{}, Inputs: map[string]any{}, LookupCatalog: lookupA},
	)
	if err != nil || !aCross {
		t.Fatalf("tenant A must not read tenant B entry: ok=%v err=%v", aCross, err)
	}

	// Standalone template lookup of foreign tenant's entry records unresolved (strict fails closed).
	rendered, err := grammar.RenderTemplateWithRedactions(
		`{{catalog("service", "vault-ops", "owner_team.approver")}}`,
		map[string]any{"context": map[string]any{}, "inputs": map[string]any{}},
		grammar.RenderOptions{LookupCatalog: lookupA},
	)
	if err != nil {
		t.Fatalf("foreign lookup should be not-found, not error: %v", err)
	}
	if rendered.Rendered != "" || len(rendered.UnresolvedPaths) != 1 {
		t.Fatalf("foreign lookup must be unresolved: %+v", rendered)
	}
	strictErr := grammar.NewUnresolvedTemplatePathError(rendered.UnresolvedPaths)
	if strictErr.ErrorCode() != "UNRESOLVED_TEMPLATE_PATH" || strictErr.Count != 1 {
		t.Fatalf("unexpected strict error: %+v", strictErr)
	}
}

func TestInlineCatalogFailClosedOnBackendAndHopErrors(t *testing.T) {
	failingReader := &memoryCatalogReader{err: errors.New("pq: secret internal dsn connection refused")}
	lookupErr := newCatalogLookupFunc(t.Context(), failingReader, "org-a")

	// Template rendering fails closed and scrubs raw driver error text.
	_, err := grammar.RenderTemplateWithRedactions(
		`{{coalesce(catalog("service", "payments", "tier"), "fallback")}}`,
		map[string]any{"context": map[string]any{}, "inputs": map[string]any{}},
		grammar.RenderOptions{LookupCatalog: lookupErr},
	)
	if err == nil {
		t.Fatal("expected template render to fail closed on backend error")
	}
	if strings.Contains(err.Error(), "dsn") || err.Error() != "catalog lookup failed" {
		t.Fatalf("backend error must be scrubbed to generic message, got %q", err.Error())
	}

	// An outage is an error, never a decided branch, even under negation.
	wf, _ := domain.Parse([]byte(`{"nodes":[
		{"id":"a","type":"noop","config":{}},
		{"id":"b","type":"noop","config":{}}
	],"edges":[
		{"from":"a","to":"b","condition":"!(catalog(\"service\", \"payments\").tier === \"tier-1\")"}
	]}`))
	if allowed, err := edgeAllowsRun(wf, "b", map[string]any{}, lookupErr); err == nil || allowed {
		t.Fatalf("outage must surface from the edge: allowed=%v err=%v", allowed, err)
	}
	if _, err := projectOutputs(map[string]string{"tier": `{{catalog("service", "payments", "tier")}}`},
		map[string]any{}, map[string]any{}, lookupErr); err == nil {
		t.Fatal("outage must surface from declared outputs")
	}

	// Exceeding the 2-hop bound fails closed with ErrHopLimitExceeded.
	reader := fixtureCatalogReader()
	lookupA := newCatalogLookupFunc(t.Context(), reader, "org-a")
	_, hopErr := grammar.EvaluateExpression(
		`catalog("service", "payments", "a.b.c.d") === "x"`,
		grammar.Scope{Context: map[string]any{}, Inputs: map[string]any{}, LookupCatalog: lookupA},
	)
	if !errors.Is(hopErr, orgcatalog.ErrHopLimitExceeded) {
		t.Fatalf("expected ErrHopLimitExceeded, got %v", hopErr)
	}

	// A lookup the data made invalid skips the branch; a retry cannot help.
	hopWF, _ := domain.Parse([]byte(`{"nodes":[
		{"id":"a","type":"noop","config":{}},
		{"id":"b","type":"noop","config":{}}
	],"edges":[{"from":"a","to":"b","condition":"catalog(\"service\", \"payments\", \"a.b.c.d\") === null"}]}`))
	if allowed, err := edgeAllowsRun(hopWF, "b", map[string]any{}, lookupA); err != nil || allowed {
		t.Fatalf("invalid lookup must skip the edge: allowed=%v err=%v", allowed, err)
	}
}

func TestInlineCatalogOutageMatchesStepRetryPolicy(t *testing.T) {
	for _, tc := range []struct {
		cause error
		want  string
	}{
		{context.DeadlineExceeded, "timeout"},
		{&pgconn.PgError{Code: "57014", Message: "dsn"}, "timeout"},
		{fmt.Errorf("dsn: %w", io.ErrUnexpectedEOF), "network"},
		{&pgconn.PgError{Code: "08006", Message: "dsn"}, "network"},
		{&pgconn.PgError{Code: "42P01", Message: "dsn"}, ""},
	} {
		_, _, err := newCatalogLookupFunc(t.Context(), &memoryCatalogReader{err: tc.cause}, "org-a")("service", "payments", "")
		labels := classifyError(serializeError(err))
		if got := slices.Contains(labels, tc.want); got != (tc.want != "") || len(labels) > 2 || strings.Contains(err.Error(), "dsn") {
			t.Fatalf("%v: error %q labels %v, want %q", tc.cause, err, labels, tc.want)
		}
	}
}

func TestProjectOutputsSupportsInlineCatalog(t *testing.T) {
	reader := fixtureCatalogReader()
	lookupA := newCatalogLookupFunc(t.Context(), reader, "org-a")
	projected, err := projectOutputs(
		map[string]string{
			"approver": `{{coalesce(catalog("service", context.input.service, "owner_team.approver"), "fallback")}}`,
			"tier":     `{{catalog("service", context.input.service).tier}}`,
		},
		map[string]any{"input": map[string]any{"service": "payments"}},
		map[string]any{"service": "payments"},
		lookupA,
	)
	if err != nil {
		t.Fatalf("project outputs: %v", err)
	}
	if projected["approver"] != "alice@org-a.example" || projected["tier"] != "tier-1" {
		t.Fatalf("unexpected projected outputs: %#v", projected)
	}
}
