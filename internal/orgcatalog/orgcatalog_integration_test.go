//go:build integration

package orgcatalog_test

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"strings"
	"testing"
	"time"

	"github.com/google/uuid"
	"github.com/jackc/pgx/v5/pgconn"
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
		Source:       "git",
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

func TestOrgCatalogCompositeForeignKeysRejectCrossOrgRows(t *testing.T) {
	pool := testPool(t)
	ctx := t.Context()
	suffix := fmt.Sprint(time.Now().UnixNano())
	orgA, orgB := "org-cat-fk-a-"+suffix, "org-cat-fk-b-"+suffix
	typeA, typeB := "ct-a-"+suffix, "ct-b-"+suffix
	entryA, entryB := "ce-a-"+suffix, "ce-b-"+suffix
	for _, row := range [][2]string{{typeA, orgA}, {typeB, orgB}} {
		if _, err := pool.Exec(ctx, `INSERT INTO catalog_types (id, org_id, slug, name) VALUES ($1, $2, 'team', 'Team')`, row[0], row[1]); err != nil {
			t.Fatalf("seed type: %v", err)
		}
	}
	for _, row := range [][3]string{{entryA, orgA, typeA}, {entryB, orgB, typeB}} {
		if _, err := pool.Exec(ctx, `INSERT INTO catalog_entries (id, org_id, type_id, external_key, name) VALUES ($1, $2, $3, 'k', 'K')`, row[0], row[1], row[2]); err != nil {
			t.Fatalf("seed entry: %v", err)
		}
	}
	cases := map[string]struct {
		sql  string
		args []any
	}{
		"entry of another org's type": {
			`INSERT INTO catalog_entries (id, org_id, type_id, external_key, name) VALUES ($1, $2, $3, 'x', 'X')`,
			[]any{"ce-x-" + suffix, orgB, typeA},
		},
		"link to another org's entry": {
			`INSERT INTO catalog_links (id, org_id, from_entry_id, relation, to_entry_id) VALUES ($1, $2, $3, 'owned_by', $4)`,
			[]any{"cl-to-" + suffix, orgA, entryA, entryB},
		},
		"link from another org's entry": {
			`INSERT INTO catalog_links (id, org_id, from_entry_id, relation, to_entry_id) VALUES ($1, $2, $3, 'owned_by', $4)`,
			[]any{"cl-from-" + suffix, orgA, entryB, entryA},
		},
	}
	for name, tc := range cases {
		t.Run(name, func(t *testing.T) {
			_, err := pool.Exec(ctx, tc.sql, tc.args...)
			var pgErr *pgconn.PgError
			if !errors.As(err, &pgErr) || pgErr.Code != "23503" {
				t.Fatalf("cross-org row must violate a foreign key (23503), got %v", err)
			}
		})
	}
}

func seedTypes(t *testing.T, q *store.Queries, orgID string, slugs ...string) {
	t.Helper()
	for _, slug := range slugs {
		if _, err := orgcatalog.UpsertType(t.Context(), q, orgID, uuid.NewString, orgcatalog.UpsertTypeInput{Slug: slug, Name: slug}); err != nil {
			t.Fatalf("upsert type %s: %v", slug, err)
		}
	}
}

func entryKeys(t *testing.T, q *store.Queries, orgID, typeSlug string) string {
	t.Helper()
	_, entries, err := orgcatalog.ListEntries(t.Context(), q, orgID, typeSlug, 50, 0)
	if err != nil {
		t.Fatalf("list %s: %v", typeSlug, err)
	}
	keys := make([]string, 0, len(entries))
	for _, e := range entries {
		keys = append(keys, e.ExternalKey+"@"+e.Source)
	}
	return strings.Join(keys, ",")
}

func TestOrgCatalogPruneOnlyRemovesEntriesOfTheSyncingSource(t *testing.T) {
	pool := testPool(t)
	q := store.New(pool)
	orgID := "org-cat-src-" + fmt.Sprint(time.Now().UnixNano())
	seedTypes(t, q, orgID, "service")
	entries := func(keys ...string) []orgcatalog.SyncEntryInput {
		out := make([]orgcatalog.SyncEntryInput, 0, len(keys))
		for _, key := range keys {
			out = append(out, orgcatalog.SyncEntryInput{ExternalKey: key, Name: key})
		}
		return out
	}
	if _, err := syncTx(t, pool, orgID, orgcatalog.SyncInput{TypeSlug: "service", Source: "cmdb", PruneMissing: true, Entries: entries("a", "b")}); err != nil {
		t.Fatalf("cmdb sync: %v", err)
	}
	res, err := syncTx(t, pool, orgID, orgcatalog.SyncInput{TypeSlug: "service", Source: "git", PruneMissing: true, Entries: entries("c")})
	if err != nil || res.Pruned != 0 {
		t.Fatalf("git sync must not prune cmdb entries: res=%+v err=%v", res, err)
	}
	if got := entryKeys(t, q, orgID, "service"); got != "a@cmdb,b@cmdb,c@git" {
		t.Fatalf("after git sync: %q", got)
	}
	res, err = syncTx(t, pool, orgID, orgcatalog.SyncInput{TypeSlug: "service", Source: "cmdb", PruneMissing: true, Entries: entries("a")})
	if err != nil || res.Pruned != 1 {
		t.Fatalf("cmdb prune: res=%+v err=%v", res, err)
	}
	if got := entryKeys(t, q, orgID, "service"); got != "a@cmdb,c@git" {
		t.Fatalf("after cmdb prune: %q", got)
	}

	// An empty batch only prunes when the caller confirms it, and then only its own source.
	if _, err := syncTx(t, pool, orgID, orgcatalog.SyncInput{TypeSlug: "service", Source: "cmdb", PruneMissing: true, Entries: []orgcatalog.SyncEntryInput{}}); !errors.Is(err, orgcatalog.ErrInvalidInput) {
		t.Fatalf("unconfirmed empty prune must be rejected, got %v", err)
	}
	res, err = syncTx(t, pool, orgID, orgcatalog.SyncInput{TypeSlug: "service", Source: "cmdb", PruneMissing: true, AllowEmptyPrune: true, Entries: []orgcatalog.SyncEntryInput{}})
	if err != nil || res.Pruned != 1 {
		t.Fatalf("confirmed empty prune: res=%+v err=%v", res, err)
	}
	if got := entryKeys(t, q, orgID, "service"); got != "c@git" {
		t.Fatalf("after confirmed empty prune: %q", got)
	}
}

func TestOrgCatalogSyncRefusesToTakeOverAnotherSourcesEntries(t *testing.T) {
	pool := testPool(t)
	q := store.New(pool)
	orgID := "org-cat-owner-" + fmt.Sprint(time.Now().UnixNano())
	seedTypes(t, q, orgID, "team")
	team := func(keys ...string) []orgcatalog.SyncEntryInput {
		out := make([]orgcatalog.SyncEntryInput, 0, len(keys))
		for _, key := range keys {
			out = append(out, orgcatalog.SyncEntryInput{ExternalKey: key, Name: key})
		}
		return out
	}
	if _, err := syncTx(t, pool, orgID, orgcatalog.SyncInput{TypeSlug: "team", Source: "hr", Entries: team("sre", "web")}); err != nil {
		t.Fatalf("hr sync: %v", err)
	}
	_, err := syncTx(t, pool, orgID, orgcatalog.SyncInput{TypeSlug: "team", Source: "git", Entries: team("ops", "sre")})
	var conflict *orgcatalog.SourceConflictError
	if !errors.As(err, &conflict) || conflict.Total != 1 || conflict.Owners[0] != (orgcatalog.SourceOwner{ExternalKey: "sre", Source: "hr"}) {
		t.Fatalf("taking over hr's entry must fail with its owner, got %v", err)
	}
	if got := entryKeys(t, q, orgID, "team"); got != "sre@hr,web@hr" {
		t.Fatalf("a refused batch must leave the type untouched: %q", got)
	}
	res, err := syncTx(t, pool, orgID, orgcatalog.SyncInput{TypeSlug: "team", Source: "git", ReassignSource: true, Entries: team("ops", "sre")})
	if err != nil || res.Reassigned != 1 || res.Upserted != 2 {
		t.Fatalf("confirmed takeover: res=%+v err=%v", res, err)
	}
	// hr no longer owns sre, so its prune leaves it alone.
	res, err = syncTx(t, pool, orgID, orgcatalog.SyncInput{TypeSlug: "team", Source: "hr", PruneMissing: true, Entries: team("web")})
	if err != nil || res.Pruned != 0 {
		t.Fatalf("hr prune: res=%+v err=%v", res, err)
	}
	if got := entryKeys(t, q, orgID, "team"); got != "ops@git,sre@git,web@hr" {
		t.Fatalf("after takeover and hr prune: %q", got)
	}
}

func TestOrgCatalogPruneReportsInboundLinksItRemoves(t *testing.T) {
	pool := testPool(t)
	q := store.New(pool)
	orgID := "org-cat-inbound-" + fmt.Sprint(time.Now().UnixNano())
	seedTypes(t, q, orgID, "team", "service")
	if _, err := syncTx(t, pool, orgID, orgcatalog.SyncInput{TypeSlug: "team", Source: "hr", Entries: []orgcatalog.SyncEntryInput{
		{ExternalKey: "sre", Name: "SRE"},
		{ExternalKey: "payments", Name: "Payments", Links: []orgcatalog.SyncLinkInput{{Relation: "escalates_to", TargetType: "team", TargetKey: "sre"}}},
		{ExternalKey: "keep", Name: "Keep", Links: []orgcatalog.SyncLinkInput{{Relation: "escalates_to", TargetType: "team", TargetKey: "sre"}}},
	}}); err != nil {
		t.Fatalf("team sync: %v", err)
	}
	if _, err := syncTx(t, pool, orgID, orgcatalog.SyncInput{TypeSlug: "service", Source: "git", Entries: []orgcatalog.SyncEntryInput{
		{ExternalKey: "api", Name: "API", Links: []orgcatalog.SyncLinkInput{{Relation: "owned_by", TargetType: "team", TargetKey: "payments"}}},
	}}); err != nil {
		t.Fatalf("service sync: %v", err)
	}
	// Pruning sre and payments breaks api→payments. payments→sre leaves with its
	// owner, and keep→sre goes because the batch redeclares keep without links.
	res, err := syncTx(t, pool, orgID, orgcatalog.SyncInput{TypeSlug: "team", Source: "hr", PruneMissing: true, Entries: []orgcatalog.SyncEntryInput{
		{ExternalKey: "keep", Name: "Keep"},
	}})
	if err != nil || res.Pruned != 2 || res.PrunedInboundLinks != 1 {
		t.Fatalf("prune must report only the inbound link from outside the batch: res=%+v err=%v", res, err)
	}
	var remaining int
	if err := pool.QueryRow(t.Context(), `SELECT count(*) FROM catalog_links WHERE org_id = $1`, orgID).Scan(&remaining); err != nil || remaining != 0 {
		t.Fatalf("links left after prune: %d err=%v", remaining, err)
	}
}

func TestOrgCatalogReadsLargeIntegersExactly(t *testing.T) {
	pool := testPool(t)
	q := store.New(pool)
	orgID := "org-cat-num-" + fmt.Sprint(time.Now().UnixNano())
	seedTypes(t, q, orgID, "account")
	if _, err := syncTx(t, pool, orgID, orgcatalog.SyncInput{TypeSlug: "account", Entries: []orgcatalog.SyncEntryInput{
		{ExternalKey: "acme", Name: "Acme", Attributes: map[string]any{"billing_id": json.Number("9007199254740993")}},
	}}); err != nil {
		t.Fatalf("sync: %v", err)
	}
	_, entries, err := orgcatalog.ListEntries(t.Context(), q, orgID, "account", 50, 0)
	if err != nil || len(entries) != 1 {
		t.Fatalf("list: %+v %v", entries, err)
	}
	if raw, _ := json.Marshal(entries[0].Attributes["billing_id"]); string(raw) != "9007199254740993" {
		t.Fatalf("list lost precision: %s", raw)
	}
	res, err := orgcatalog.Lookup(t.Context(), orgcatalog.NewStoreReader(q), orgID, "account", "acme", "billing_id")
	if raw, _ := json.Marshal(res.Value); err != nil || string(raw) != "9007199254740993" {
		t.Fatalf("lookup lost precision: %s err=%v", raw, err)
	}
}

func TestOrgCatalogPruneCountsConcurrentCrossTypeInboundLink(t *testing.T) {
	pool := testPool(t)
	ctx := t.Context()
	q := store.New(pool)
	orgID := "org-cat-concurrent-inbound-" + fmt.Sprint(time.Now().UnixNano())
	seedTypes(t, q, orgID, "team", "service")
	if _, err := syncTx(t, pool, orgID, orgcatalog.SyncInput{
		TypeSlug: "team", Source: "hr",
		Entries: []orgcatalog.SyncEntryInput{{ExternalKey: "sre", Name: "SRE"}},
	}); err != nil {
		t.Fatalf("seed team: %v", err)
	}
	if _, err := syncTx(t, pool, orgID, orgcatalog.SyncInput{
		TypeSlug: "service", Source: "git",
		Entries: []orgcatalog.SyncEntryInput{{ExternalKey: "api", Name: "API"}},
	}); err != nil {
		t.Fatalf("seed service: %v", err)
	}

	// Hold an uncommitted cross-type link insert (FOR KEY SHARE on team:sre)
	// while a team prune starts and blocks on FOR UPDATE, then commit the link.
	linkTx, err := pool.Begin(ctx)
	if err != nil {
		t.Fatalf("begin link tx: %v", err)
	}
	defer func() { _ = linkTx.Rollback(context.Background()) }()
	if _, err := orgcatalog.SyncEntries(ctx, store.New(linkTx), orgID, uuid.NewString, orgcatalog.SyncInput{
		TypeSlug: "service", Source: "git",
		Entries: []orgcatalog.SyncEntryInput{{
			ExternalKey: "api", Name: "API",
			Links: []orgcatalog.SyncLinkInput{{Relation: "owned_by", TargetType: "team", TargetKey: "sre"}},
		}},
	}); err != nil {
		t.Fatalf("uncommitted service link sync: %v", err)
	}

	var linkPID int32
	if err := linkTx.QueryRow(ctx, `SELECT pg_backend_pid()`).Scan(&linkPID); err != nil {
		t.Fatalf("link tx backend pid: %v", err)
	}

	type pruneOutcome struct {
		res orgcatalog.SyncResult
		err error
	}
	done := make(chan pruneOutcome, 1)
	go func() {
		tx, txErr := pool.Begin(ctx)
		if txErr != nil {
			done <- pruneOutcome{err: txErr}
			return
		}
		defer func() { _ = tx.Rollback(context.Background()) }()
		res, pruneErr := orgcatalog.SyncEntries(ctx, store.New(tx), orgID, uuid.NewString, orgcatalog.SyncInput{
			TypeSlug: "team", Source: "hr", PruneMissing: true, AllowEmptyPrune: true,
			Entries: []orgcatalog.SyncEntryInput{},
		})
		if pruneErr != nil {
			done <- pruneOutcome{err: pruneErr}
			return
		}
		if commitErr := tx.Commit(ctx); commitErr != nil {
			done <- pruneOutcome{err: commitErr}
			return
		}
		done <- pruneOutcome{res: res}
	}()

	// Wait until the prune query is blocked on FOR UPDATE before committing linkTx.
	deadline := time.Now().Add(5 * time.Second)
	for {
		var blocked bool
		err := pool.QueryRow(ctx, `
			SELECT EXISTS (
				SELECT 1 FROM pg_stat_activity
				WHERE datname = current_database()
				  AND wait_event_type = 'Lock'
				  AND query LIKE '%FOR UPDATE%'
				  AND query LIKE '%catalog_entries%'
				  AND $1::int = ANY(pg_blocking_pids(pid))
			)`, linkPID).Scan(&blocked)
		if err != nil {
			_ = linkTx.Rollback(context.Background())
			<-done
			t.Fatalf("inspect pg_stat_activity: %v", err)
		}
		if blocked {
			break
		}
		if time.Now().After(deadline) {
			_ = linkTx.Rollback(context.Background())
			<-done
			t.Fatal("timed out waiting for prune transaction to block on FOR UPDATE")
		}
		time.Sleep(10 * time.Millisecond)
	}
	if err := linkTx.Commit(ctx); err != nil {
		<-done
		t.Fatalf("commit link tx: %v", err)
	}
	outcome := <-done
	if outcome.err != nil {
		t.Fatalf("concurrent prune failed: %v", outcome.err)
	}
	if outcome.res.Pruned != 1 || outcome.res.PrunedInboundLinks != 1 {
		t.Fatalf("prune must count the concurrent inbound link it cascaded: %+v", outcome.res)
	}
	var remaining int
	if err := pool.QueryRow(ctx, `SELECT count(*) FROM catalog_links WHERE org_id = $1`, orgID).Scan(&remaining); err != nil || remaining != 0 {
		t.Fatalf("expected 0 remaining links after cascade, got %d err=%v", remaining, err)
	}
}
