//go:build integration

package mcpserver

import (
	"fmt"
	"strings"
	"testing"
	"time"

	"github.com/google/uuid"

	"github.com/johnny4young/janusly/internal/agentclient"
	"github.com/johnny4young/janusly/internal/orgcatalog"
	"github.com/johnny4young/janusly/internal/store"
)

func TestMCPOrgCatalogTools(t *testing.T) {
	pool, eng := agentTestPool(t)
	ctx := t.Context()
	home := seedAgentTenant(t, pool, eng, "cat-home-"+fmt.Sprint(time.Now().UnixNano()))
	foreign := seedAgentTenant(t, pool, eng, "cat-foreign-"+fmt.Sprint(time.Now().UnixNano()))

	q := store.New(pool)
	for _, slug := range []string{"team", "service"} {
		if _, err := orgcatalog.UpsertType(ctx, q, home.org, uuid.NewString, orgcatalog.UpsertTypeInput{
			Slug: slug, Name: strings.ToUpper(slug[:1]) + slug[1:],
		}); err != nil {
			t.Fatalf("upsert home type %s: %v", slug, err)
		}
	}
	if _, err := orgcatalog.UpsertType(ctx, q, foreign.org, uuid.NewString, orgcatalog.UpsertTypeInput{
		Slug: "service", Name: "Foreign Service",
	}); err != nil {
		t.Fatalf("upsert foreign type: %v", err)
	}

	sync := func(orgID string, in orgcatalog.SyncInput) {
		t.Helper()
		tx, err := pool.Begin(ctx)
		if err != nil {
			t.Fatal(err)
		}
		defer func() { _ = tx.Rollback(ctx) }()
		if _, err := orgcatalog.SyncEntries(ctx, store.New(tx), orgID, uuid.NewString, in); err != nil {
			t.Fatalf("sync %s %s: %v", orgID, in.TypeSlug, err)
		}
		if err := tx.Commit(ctx); err != nil {
			t.Fatal(err)
		}
	}

	sync(home.org, orgcatalog.SyncInput{
		TypeSlug: "team",
		Entries: []orgcatalog.SyncEntryInput{
			{ExternalKey: "sre", Name: "SRE", Attributes: map[string]any{"slack_channel": "#sre"}},
			{ExternalKey: "core", Name: "Core", Attributes: map[string]any{"slack_channel": "#core"}, Links: []orgcatalog.SyncLinkInput{{Relation: "escalates_to", TargetType: "team", TargetKey: "sre"}}},
		},
	})
	sync(home.org, orgcatalog.SyncInput{
		TypeSlug: "service",
		Entries: []orgcatalog.SyncEntryInput{
			{ExternalKey: "checkout", Name: "Checkout", Attributes: map[string]any{"tier": "tier-0"}, Links: []orgcatalog.SyncLinkInput{{Relation: "owned_by", TargetType: "team", TargetKey: "core"}}},
		},
	})
	sync(foreign.org, orgcatalog.SyncInput{
		TypeSlug: "service",
		Entries: []orgcatalog.SyncEntryInput{
			{ExternalKey: "secret-svc", Name: "Secret Foreign", Attributes: map[string]any{"owner": "foreign"}},
		},
	})

	issued := issueAgentClient(t, pool, home, agentclient.IssueInput{Capabilities: []string{"read"}})
	session := agentSession(t, pool, eng, issued.Token)

	// catalog.list_types returns only home org types with entry counts.
	listRes, listPayload := callTool(t, session, "catalog.list_types", map[string]any{})
	if listRes.IsError {
		t.Fatalf("catalog.list_types failed: %s", resultText(listRes))
	}
	types := listPayload["types"].([]any)
	if len(types) != 2 {
		t.Fatalf("expected 2 types, got %+v", types)
	}
	if strings.Contains(resultText(listRes), "Foreign Service") {
		t.Fatalf("catalog.list_types leaked foreign type: %s", resultText(listRes))
	}

	// 2-hop lookup succeeds via MCP.
	res, payload := callTool(t, session, "catalog.lookup", map[string]any{
		"type": "service",
		"key":  "checkout",
		"path": "owned_by.escalates_to.slack_channel",
	})
	if res.IsError || payload["found"] != true || payload["hops"] != float64(2) || payload["value"] != "#sre" {
		t.Fatalf("MCP 2-hop catalog.lookup failed: isErr=%v payload=%+v text=%s", res.IsError, payload, resultText(res))
	}

	// Fallback key works via MCP.
	res, payload = callTool(t, session, "catalog.lookup", map[string]any{
		"type":        "service",
		"key":         "missing-svc",
		"fallbackKey": "checkout",
		"path":        "owned_by.slack_channel",
	})
	if res.IsError || payload["found"] != true || payload["resolvedKey"] != "checkout" || payload["value"] != "#core" {
		t.Fatalf("MCP fallback catalog.lookup failed: isErr=%v payload=%+v", res.IsError, payload)
	}

	// Hop cap (>2) returns expected isError.
	hopErr, _ := callTool(t, session, "catalog.lookup", map[string]any{
		"type": "service",
		"key":  "checkout",
		"path": "a.b.c.d",
	})
	if !hopErr.IsError || !strings.Contains(resultText(hopErr), "maximum 2 relation hops") {
		t.Fatalf("expected hop cap error, got isErr=%v text=%q", hopErr.IsError, resultText(hopErr))
	}

	// Foreign org entry returns found=false cleanly.
	foreignRes, foreignPayload := callTool(t, session, "catalog.lookup", map[string]any{
		"type": "service",
		"key":  "secret-svc",
	})
	if foreignRes.IsError || foreignPayload["found"] != false || foreignPayload["entry"] != nil || foreignPayload["value"] != nil {
		t.Fatalf("foreign lookup leaked data: isErr=%v payload=%+v", foreignRes.IsError, foreignPayload)
	}
}
