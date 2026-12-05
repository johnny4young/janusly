//go:build integration

package orgcatalog_test

import (
	"context"
	"errors"
	"fmt"
	"os"
	"strings"
	"testing"
	"time"

	"github.com/google/uuid"
	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/johnny4young/janusly/internal/orgcatalog"
	"github.com/johnny4young/janusly/internal/store"
)

func testPool(t *testing.T) *pgxpool.Pool {
	t.Helper()
	dsn := os.Getenv("JANUSLY_DATABASE_URL")
	if dsn == "" {
		t.Skip("JANUSLY_DATABASE_URL not set")
	}
	pool, err := pgxpool.New(context.Background(), dsn)
	if err != nil {
		t.Fatalf("pgxpool.New: %v", err)
	}
	t.Cleanup(pool.Close)
	return pool
}

func syncTx(t *testing.T, pool *pgxpool.Pool, orgID string, in orgcatalog.SyncInput) (orgcatalog.SyncResult, error) {
	t.Helper()
	tx, err := pool.Begin(t.Context())
	if err != nil {
		t.Fatalf("begin tx: %v", err)
	}
	defer func() { _ = tx.Rollback(context.Background()) }()
	res, syncErr := orgcatalog.SyncEntries(t.Context(), store.New(tx), orgID, uuid.NewString, in)
	if syncErr != nil {
		return res, syncErr
	}
	if err := tx.Commit(t.Context()); err != nil {
		t.Fatalf("commit tx: %v", err)
	}
	return res, nil
}

func TestOrgCatalogSyncLookupPruneAndIsolation(t *testing.T) {
	pool := testPool(t)
	ctx := t.Context()
	q := store.New(pool)
	suffix := fmt.Sprint(time.Now().UnixNano())
	orgA := "org-cat-a-" + suffix
	orgB := "org-cat-b-" + suffix

	if _, err := orgcatalog.UpsertType(ctx, q, orgA, uuid.NewString, orgcatalog.UpsertTypeInput{
		Slug: "team", Name: "Team", Description: "Owning teams",
	}); err != nil {
		t.Fatalf("upsert team type: %v", err)
	}
	if _, err := orgcatalog.UpsertType(ctx, q, orgA, uuid.NewString, orgcatalog.UpsertTypeInput{
		Slug: "service", Name: "Service", Description: "Production services",
	}); err != nil {
		t.Fatalf("upsert service type: %v", err)
	}
	if _, err := orgcatalog.UpsertType(ctx, q, orgB, uuid.NewString, orgcatalog.UpsertTypeInput{
		Slug: "team", Name: "Other Org Team",
	}); err != nil {
		t.Fatalf("upsert orgB team type: %v", err)
	}

	// Sync teams in orgA with a 2-hop escalation target and secret-shaped attribute.
	teamSync := orgcatalog.SyncInput{
		TypeSlug: "team",
		Source:   "git",
		Entries: []orgcatalog.SyncEntryInput{
			{
				ExternalKey: "platform-sre",
				Name:        "Platform SRE",
				Attributes: map[string]any{
					"slack_channel": "#sre-escalation",
					"api_key":       "never-store-this",
					"notes":         "do not store " + "sk-" + "ant-abcdefghijklmnopqrstuvwx",
				},
			},
			{
				ExternalKey: "payments-eng",
				Name:        "Payments Engineering",
				Attributes:  map[string]any{"slack_channel": "#payments-oncall"},
				Links:       []orgcatalog.SyncLinkInput{{Relation: "escalates_to", TargetType: "team", TargetKey: "platform-sre"}},
			},
		},
	}
	res, err := syncTx(t, pool, orgA, teamSync)
	if err != nil {
		t.Fatalf("first team sync: %v", err)
	}
	if res.Upserted != 2 || res.Links != 1 || res.Pruned != 0 || res.RedactedFields < 2 {
		t.Fatalf("unexpected team sync result: %+v", res)
	}

	// Verify idempotency: running the exact same sync preserves entry IDs and prunes 0.
	_, entriesBefore, err := orgcatalog.ListEntries(ctx, q, orgA, "team", 50, 0)
	if err != nil {
		t.Fatalf("list entries before: %v", err)
	}
	res2, err := syncTx(t, pool, orgA, teamSync)
	if err != nil {
		t.Fatalf("second team sync: %v", err)
	}
	if res2.Upserted != 2 || res2.Pruned != 0 {
		t.Fatalf("idempotent sync drifted: %+v", res2)
	}
	_, entriesAfter, err := orgcatalog.ListEntries(ctx, q, orgA, "team", 50, 0)
	if err != nil {
		t.Fatalf("list entries after: %v", err)
	}
	if len(entriesBefore) != 2 || entriesBefore[0].ID != entriesAfter[0].ID || entriesBefore[1].ID != entriesAfter[1].ID {
		t.Fatalf("idempotent sync replaced entry IDs: before=%+v after=%+v", entriesBefore, entriesAfter)
	}

	// Verify secret redaction in PostgreSQL directly.
	var storedRaw string
	if err := pool.QueryRow(ctx, `SELECT attributes_json::text FROM catalog_entries WHERE org_id = $1 AND external_key = 'platform-sre'`, orgA).Scan(&storedRaw); err != nil {
		t.Fatalf("read stored attributes: %v", err)
	}
	if strings.Contains(storedRaw, "never-store-this") || strings.Contains(storedRaw, "sk-ant-") {
		t.Fatalf("secret leaked into persisted attributes_json: %s", storedRaw)
	}

	// Sync services linking to payments-eng.
	if _, err := syncTx(t, pool, orgA, orgcatalog.SyncInput{
		TypeSlug: "service",
		Source:   "git",
		Entries: []orgcatalog.SyncEntryInput{
			{
				ExternalKey: "payments",
				Name:        "Payments API",
				Attributes:  map[string]any{"tier": "tier-0"},
				Links:       []orgcatalog.SyncLinkInput{{Relation: "owned_by", TargetType: "team", TargetKey: "payments-eng"}},
			},
			{
				ExternalKey: "legacy",
				Name:        "Legacy Worker",
				Attributes:  map[string]any{"tier": "tier-3"},
			},
		},
	}); err != nil {
		t.Fatalf("service sync: %v", err)
	}

	// 2-hop lookup against PostgreSQL: service:payments -> owned_by -> team:payments-eng -> escalates_to -> team:platform-sre -> slack_channel
	lookupRes, err := orgcatalog.Lookup(ctx, orgcatalog.NewStoreReader(q), orgA, "service", "payments", "owned_by.escalates_to.slack_channel")
	if err != nil || !lookupRes.Found || lookupRes.Hops != 2 || lookupRes.Value != "#sre-escalation" {
		t.Fatalf("2-hop lookup failed: res=%+v err=%v", lookupRes, err)
	}

	// Cross-org link rejection: orgB cannot link to orgA's team:payments-eng (atomic rollback).
	if _, err := syncTx(t, pool, orgB, orgcatalog.SyncInput{
		TypeSlug: "team",
		Entries: []orgcatalog.SyncEntryInput{
			{
				ExternalKey: "rogue-team",
				Name:        "Rogue",
				Links:       []orgcatalog.SyncLinkInput{{Relation: "escalates_to", TargetType: "team", TargetKey: "payments-eng"}},
			},
		},
	}); !errors.Is(err, orgcatalog.ErrUnknownLinkTarget) {
		t.Fatalf("cross-org link must fail with ErrUnknownLinkTarget, got %v", err)
	}
	_, orgBEntries, err := orgcatalog.ListEntries(ctx, q, orgB, "team", 50, 0)
	if err != nil || len(orgBEntries) != 0 {
		t.Fatalf("failed cross-org sync must roll back cleanly: entries=%+v err=%v", orgBEntries, err)
	}

	// Cross-org lookup isolation.
	crossRes, err := orgcatalog.Lookup(ctx, orgcatalog.NewStoreReader(q), orgB, "service", "payments", "owned_by.slack_channel")
	if err != nil || crossRes.Found || crossRes.Entry != nil || crossRes.Value != nil {
		t.Fatalf("cross-org lookup leaked data: res=%+v err=%v", crossRes, err)
	}

	// Prune missing entries in orgA:service.
	pruneRes, err := syncTx(t, pool, orgA, orgcatalog.SyncInput{
		TypeSlug:     "service",
		PruneMissing: true,
		Entries: []orgcatalog.SyncEntryInput{
			{
				ExternalKey: "payments",
				Name:        "Payments API",
				Attributes:  map[string]any{"tier": "tier-0"},
				Links:       []orgcatalog.SyncLinkInput{{Relation: "owned_by", TargetType: "team", TargetKey: "payments-eng"}},
			},
		},
	})
	if err != nil || pruneRes.Pruned != 1 || pruneRes.Upserted != 1 {
		t.Fatalf("prune sync failed: res=%+v err=%v", pruneRes, err)
	}
	legacyLookup, err := orgcatalog.Lookup(ctx, orgcatalog.NewStoreReader(q), orgA, "service", "legacy", "")
	if err != nil || legacyLookup.Found {
		t.Fatalf("pruned entry still found: res=%+v err=%v", legacyLookup, err)
	}
}

func TestOrgCatalogConcurrentSyncsSerializePerType(t *testing.T) {
	pool := testPool(t)
	ctx := t.Context()
	orgID := "org-cat-race-" + fmt.Sprint(time.Now().UnixNano())
	if _, err := orgcatalog.UpsertType(ctx, store.New(pool), orgID, uuid.NewString, orgcatalog.UpsertTypeInput{Slug: "service", Name: "Service"}); err != nil {
		t.Fatalf("upsert type: %v", err)
	}
	entries := func(keys ...string) []orgcatalog.SyncEntryInput {
		out := make([]orgcatalog.SyncEntryInput, 0, len(keys))
		for _, key := range keys {
			out = append(out, orgcatalog.SyncEntryInput{ExternalKey: key, Name: key})
		}
		return out
	}
	sync := func(keys ...string) error {
		tx, err := pool.Begin(ctx)
		if err != nil {
			return err
		}
		defer func() { _ = tx.Rollback(context.Background()) }()
		if _, err := orgcatalog.SyncEntries(ctx, store.New(tx), orgID, uuid.NewString, orgcatalog.SyncInput{
			TypeSlug: "service", PruneMissing: true, Entries: entries(keys...),
		}); err != nil {
			return err
		}
		// Hold the transaction open so the other sync overlaps it.
		time.Sleep(20 * time.Millisecond)
		return tx.Commit(ctx)
	}
	for i := range 10 {
		errs := make(chan error, 2)
		go func() { errs <- sync("a", "b") }()
		go func() { errs <- sync("c", "b") }()
		for range 2 {
			if err := <-errs; err != nil {
				t.Fatalf("iteration %d: concurrent sync failed: %v", i, err)
			}
		}
		var keys []string
		rows, err := pool.Query(ctx, `SELECT e.external_key FROM catalog_entries e WHERE e.org_id = $1 ORDER BY 1`, orgID)
		if err != nil {
			t.Fatal(err)
		}
		for rows.Next() {
			var key string
			_ = rows.Scan(&key)
			keys = append(keys, key)
		}
		rows.Close()
		got := strings.Join(keys, ",")
		if got != "a,b" && got != "b,c" {
			t.Fatalf("iteration %d: declarative sync left a mixed catalog %q", i, got)
		}
	}
}
