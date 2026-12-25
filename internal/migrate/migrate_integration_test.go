//go:build integration

package migrate

import (
	"context"
	"fmt"
	"net/url"
	"os"
	"strings"
	"testing"
	"time"
)

func migrationDatabaseURL(t *testing.T) string {
	t.Helper()
	dsn := os.Getenv("JANUSLY_DATABASE_URL")
	if dsn == "" {
		t.Skip("JANUSLY_DATABASE_URL not set")
	}
	return dsn
}

func createMigrationTestDatabase(t *testing.T) string {
	t.Helper()
	parsed, err := url.Parse(migrationDatabaseURL(t))
	if err != nil {
		t.Fatalf("parse integration database URL: %v", err)
	}
	adminURL := *parsed
	adminURL.Path = "/postgres"
	admin, err := open(adminURL.String())
	if err != nil {
		t.Fatalf("open PostgreSQL maintenance database: %v", err)
	}
	defer func() { _ = admin.Close() }()

	name := fmt.Sprintf("janusly_migrate_%d", time.Now().UnixNano())
	if _, err := admin.ExecContext(context.Background(),
		`CREATE DATABASE "`+name+`" TEMPLATE template0`); err != nil {
		t.Fatalf("create isolated migration database: %v", err)
	}
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
		defer cancel()
		cleanup, openErr := open(adminURL.String())
		if openErr != nil {
			t.Errorf("open maintenance database for cleanup: %v", openErr)
			return
		}
		defer func() { _ = cleanup.Close() }()
		if _, dropErr := cleanup.ExecContext(ctx,
			`DROP DATABASE IF EXISTS "`+name+`" WITH (FORCE)`); dropErr != nil {
			t.Errorf("drop isolated migration database: %v", dropErr)
		}
	})

	targetURL := *parsed
	targetURL.Path = "/" + name
	return targetURL.String()
}

func TestFreshMigrationIsIdempotentAndComplete(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 3*time.Minute)
	defer cancel()
	dsn := createMigrationTestDatabase(t)

	if err := AssertMigrated(ctx, dsn); err == nil || !strings.Contains(err.Error(), "database is not migrated") {
		t.Fatalf("empty database must fail the boot gate: %v", err)
	}
	if err := Up(ctx, dsn); err != nil {
		t.Fatalf("migrate fresh database: %v", err)
	}
	if err := Up(ctx, dsn); err != nil {
		t.Fatalf("repeat migration idempotently: %v", err)
	}
	if err := AssertMigrated(ctx, dsn); err != nil {
		t.Fatalf("migrated database must pass the boot gate: %v", err)
	}

	db, err := open(dsn)
	if err != nil {
		t.Fatalf("open migrated database: %v", err)
	}
	defer func() { _ = db.Close() }()

	var serverVersion int
	if err := db.QueryRowContext(ctx, `SHOW server_version_num`).Scan(&serverVersion); err != nil {
		t.Fatalf("read PostgreSQL version: %v", err)
	}
	if serverVersion < 180000 || serverVersion >= 190000 {
		t.Fatalf("integration database must be PostgreSQL 18, got server_version_num=%d", serverVersion)
	}

	var current int64
	if err := db.QueryRowContext(ctx,
		`SELECT COALESCE(MAX(version_id) FILTER (WHERE is_applied), 0) FROM janusly_schema_version`).Scan(&current); err != nil {
		t.Fatalf("read migrated version: %v", err)
	}
	if current != 1 {
		t.Fatalf("migration version = %d, want 1", current)
	}

	for _, relation := range []string{
		"org_digest_state", "rate_limit_windows", "run_start_idempotency", "run_summary_memory_jobs", "run_wakeups",
		"workflows_active_search_trgm_idx", "dead_letters_recovery_search_trgm_idx",
		"run_event_sequences", "run_events_run_seq_idx", "stored_objects", "runs_source_trigger_event_idx",
	} {
		var found bool
		if err := db.QueryRowContext(ctx, `SELECT to_regclass('public.' || $1) IS NOT NULL`, relation).Scan(&found); err != nil {
			t.Fatalf("inspect relation %s: %v", relation, err)
		}
		if !found {
			t.Errorf("current relation %s is missing", relation)
		}
	}
	for _, extension := range []string{"vector", "pg_trgm"} {
		var found bool
		if err := db.QueryRowContext(ctx,
			`SELECT EXISTS (SELECT 1 FROM pg_extension WHERE extname = $1)`, extension).Scan(&found); err != nil {
			t.Fatalf("inspect extension %s: %v", extension, err)
		}
		if !found {
			t.Errorf("current extension %s is missing", extension)
		}
	}

	var obsoleteCount int
	unsupportedPrefix := "go\\_%"
	if err := db.QueryRowContext(ctx, `
		SELECT
			(SELECT count(*) FROM pg_namespace WHERE nspname = 'drizzle') +
			(SELECT count(*) FROM information_schema.tables
			 WHERE table_schema = 'public' AND table_name LIKE $1 ESCAPE '\')
	`, unsupportedPrefix).Scan(&obsoleteCount); err != nil {
		t.Fatalf("inspect unsupported schema objects: %v", err)
	}
	if obsoleteCount != 0 {
		t.Fatalf("fresh database contains %d unsupported schema objects", obsoleteCount)
	}

	if _, err := db.ExecContext(ctx, `ALTER TABLE run_events DISABLE TRIGGER run_events_assign_seq`); err != nil {
		t.Fatalf("disable sequence trigger: %v", err)
	}
	if err := AssertMigrated(ctx, dsn); err == nil || !strings.Contains(err.Error(), "run_events_assign_seq") {
		t.Fatalf("a disabled sequence trigger must fail the boot gate: %v", err)
	}
	// A replica-only trigger never fires for ordinary sessions.
	if _, err := db.ExecContext(ctx, `ALTER TABLE run_events ENABLE REPLICA TRIGGER run_events_assign_seq`); err != nil {
		t.Fatalf("make sequence trigger replica-only: %v", err)
	}
	if err := AssertMigrated(ctx, dsn); err == nil || !strings.Contains(err.Error(), "run_events_assign_seq") {
		t.Fatalf("a replica-only sequence trigger must fail the boot gate: %v", err)
	}
	if _, err := db.ExecContext(ctx, `ALTER TABLE run_events ENABLE TRIGGER run_events_assign_seq`); err != nil {
		t.Fatalf("enable sequence trigger: %v", err)
	}

	// A database from before for_each checkpoints keeps the same version.
	for _, step := range []struct{ damage, repair, missing string }{
		{`ALTER TABLE run_nodes RENAME COLUMN loop_config_digest TO parked`, `ALTER TABLE run_nodes RENAME COLUMN parked TO loop_config_digest`, "run_nodes.loop_config_digest"},
		{`ALTER TABLE run_loop_items RENAME TO parked`, `ALTER TABLE parked RENAME TO run_loop_items`, "run_loop_items"},
	} {
		if _, err := db.ExecContext(ctx, step.damage); err != nil {
			t.Fatalf("damage schema: %v", err)
		}
		if err := AssertMigrated(ctx, dsn); err == nil || !strings.Contains(err.Error(), step.missing) {
			t.Fatalf("schema without %s must fail the boot gate: %v", step.missing, err)
		}
		if _, err := db.ExecContext(ctx, step.repair); err != nil {
			t.Fatalf("repair schema: %v", err)
		}
	}

	if _, err := db.ExecContext(ctx, `DROP TABLE run_wakeups`); err != nil {
		t.Fatalf("damage schema for readiness test: %v", err)
	}
	if err := AssertMigrated(ctx, dsn); err == nil || !strings.Contains(err.Error(), "run_wakeups") {
		t.Fatalf("incomplete schema must fail the boot gate explicitly: %v", err)
	}
}

func TestMigrationAndReadinessAcceptPoolConnectionOptions(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 3*time.Minute)
	defer cancel()
	dsn := createMigrationTestDatabase(t)
	parsed, err := url.Parse(dsn)
	if err != nil {
		t.Fatalf("parse isolated database URL: %v", err)
	}
	query := parsed.Query()
	query.Set("pool_max_conns", "4")
	parsed.RawQuery = query.Encode()
	poolURL := parsed.String()

	if err := Up(ctx, poolURL); err != nil {
		t.Fatalf("migrate with pool option: %v", err)
	}
	if err := Up(ctx, poolURL); err != nil {
		t.Fatalf("second migration with pool option: %v", err)
	}
	if err := AssertMigrated(ctx, poolURL); err != nil {
		t.Fatalf("readiness with pool option: %v", err)
	}
}

func TestExistingSchemaIsNotUpgraded(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 3*time.Minute)
	defer cancel()
	dsn := createMigrationTestDatabase(t)
	db, err := open(dsn)
	if err != nil {
		t.Fatalf("open isolated database: %v", err)
	}
	if _, err := db.ExecContext(ctx, `CREATE TABLE runs (id text PRIMARY KEY)`); err != nil {
		_ = db.Close()
		t.Fatalf("seed incompatible schema: %v", err)
	}
	_ = db.Close()

	if err := Up(ctx, dsn); err == nil {
		t.Fatal("an existing incompatible schema must not be stamped or upgraded")
	}
}

func TestBootGateRefusesNonUniqueDraftOriginIndex(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 3*time.Minute)
	defer cancel()
	dsn := createMigrationTestDatabase(t)
	if err := Up(ctx, dsn); err != nil {
		t.Fatalf("migrate fresh database: %v", err)
	}
	db, err := open(dsn)
	if err != nil {
		t.Fatalf("open migrated database: %v", err)
	}
	defer func() { _ = db.Close() }()
	if _, err := db.ExecContext(ctx, `
		DROP INDEX workflow_drafts_origin_session_idx;
		CREATE INDEX workflow_drafts_origin_session_idx ON workflow_drafts (org_id, created_by, (origin->>'sessionId'))
			WHERE (origin->>'sessionId') IS NOT NULL`); err != nil {
		t.Fatalf("recreate the older non-unique index: %v", err)
	}
	if err := AssertMigrated(ctx, dsn); err == nil || !strings.Contains(err.Error(), "workflow_drafts_origin_session_idx") {
		t.Fatalf("a non-unique draft origin index must fail the boot gate: %v", err)
	}
}

func TestBootGateRefusesSelfApprovalCheck(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 3*time.Minute)
	defer cancel()
	dsn := createMigrationTestDatabase(t)
	if err := Up(ctx, dsn); err != nil {
		t.Fatalf("migrate fresh database: %v", err)
	}
	db, err := open(dsn)
	if err != nil {
		t.Fatalf("open migrated database: %v", err)
	}
	defer func() { _ = db.Close() }()
	if _, err := db.ExecContext(ctx, `
		ALTER TABLE tool_approval_requests ADD CONSTRAINT tool_approval_requests_self_check
			CHECK (decided_by IS NULL OR decided_by <> ALL (requester_ids))`); err != nil {
		t.Fatalf("add the older self-approval check: %v", err)
	}
	if err := AssertMigrated(ctx, dsn); err == nil || !strings.Contains(err.Error(), "tool_approval_requests_self_check") {
		t.Fatalf("the older self-approval check must fail the boot gate: %v", err)
	}
}

func TestBootGateRefusesBareCatalogForeignKeys(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 3*time.Minute)
	defer cancel()
	dsn := createMigrationTestDatabase(t)
	if err := Up(ctx, dsn); err != nil {
		t.Fatalf("migrate fresh database: %v", err)
	}
	db, err := open(dsn)
	if err != nil {
		t.Fatalf("open migrated database: %v", err)
	}
	defer func() { _ = db.Close() }()
	if _, err := db.ExecContext(ctx, `
		ALTER TABLE catalog_links DROP CONSTRAINT catalog_links_to_entry_fkey;
		ALTER TABLE catalog_links ADD CONSTRAINT catalog_links_to_entry_id_fkey
			FOREIGN KEY (to_entry_id) REFERENCES catalog_entries (id) ON DELETE CASCADE`); err != nil {
		t.Fatalf("replace composite FK with legacy bare FK: %v", err)
	}
	if err := AssertMigrated(ctx, dsn); err == nil || !strings.Contains(err.Error(), "catalog_links_to_entry_fkey") {
		t.Fatalf("a legacy bare catalog FK must fail the boot gate: %v", err)
	}
}
