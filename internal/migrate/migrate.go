// Package migrate owns the complete Janusly schema lifecycle. The embedded
// PostgreSQL 18 baseline is intentionally fresh-install only: existing schemas
// from earlier runtimes are not stamped, reconciled, or upgraded.
package migrate

import (
	"context"
	"database/sql"
	"embed"
	"fmt"

	"github.com/jackc/pgx/v5/pgxpool"
	"github.com/jackc/pgx/v5/stdlib"
	"github.com/pressly/goose/v3"
)

//go:embed sql/*.sql
var migrations embed.FS

const versionTable = "janusly_schema_version"

const migrationLockKey int64 = 0x4a616e75736c7947 // "JanuslyG"

func open(databaseURL string) (*sql.DB, error) {
	// Production also uses this URL for pgxpool. Parse its pool-only options
	// before opening the single-connection migration/inspection handle; passing
	// them to pgx stdlib would send them to PostgreSQL as unknown GUCs.
	config, err := pgxpool.ParseConfig(databaseURL)
	if err != nil {
		// ParseConfig errors may embed the URL, including its password.
		return nil, fmt.Errorf("invalid database connection settings")
	}
	return stdlib.OpenDB(*config.ConnConfig), nil
}

func configure() {
	goose.SetBaseFS(migrations)
	goose.SetTableName(versionTable)
	goose.SetLogger(goose.NopLogger())
}

func acquireMigrationLock(ctx context.Context, db *sql.DB) (func(), error) {
	if _, err := db.ExecContext(ctx, `SELECT pg_advisory_lock($1)`, migrationLockKey); err != nil {
		return nil, fmt.Errorf("acquire migration lock: %w", err)
	}
	return func() {
		// Up pins the pool to one physical connection, so unlock runs on the
		// same PostgreSQL session that acquired the advisory lock.
		_, _ = db.ExecContext(context.WithoutCancel(ctx), `SELECT pg_advisory_unlock($1)`, migrationLockKey)
	}, nil
}

// Up creates the current schema from the embedded baseline. It is idempotent
// only for databases already created by the same Janusly migration history.
func Up(ctx context.Context, databaseURL string) error {
	configure()
	db, err := open(databaseURL)
	if err != nil {
		return err
	}
	defer func() { _ = db.Close() }()

	db.SetMaxOpenConns(1)
	db.SetMaxIdleConns(1)
	release, err := acquireMigrationLock(ctx, db)
	if err != nil {
		return err
	}
	defer release()

	if err := goose.UpContext(ctx, db, "sql"); err != nil {
		return fmt.Errorf("goose up: %w", err)
	}
	if err := assertBaseline(ctx, db); err != nil {
		return err
	}
	return nil
}

// AssertMigrated rejects an absent, stale, newer, or structurally incomplete
// schema before any API or worker starts serving.
func AssertMigrated(ctx context.Context, databaseURL string) error {
	configure()
	db, err := open(databaseURL)
	if err != nil {
		return err
	}
	defer func() { _ = db.Close() }()

	var journal sql.NullString
	if err := db.QueryRowContext(ctx, `SELECT to_regclass($1)`, "public."+versionTable).Scan(&journal); err != nil {
		return fmt.Errorf("inspect migration journal: %w", err)
	}
	if !journal.Valid {
		return fmt.Errorf("database is not migrated: run the binary with the `migrate` subcommand first")
	}
	current, err := goose.GetDBVersionContext(ctx, db)
	if err != nil {
		return fmt.Errorf("database is not migrated: run the binary with the `migrate` subcommand first (%w)", err)
	}
	latest, err := latestEmbeddedVersion()
	if err != nil {
		return err
	}
	if current != latest {
		return fmt.Errorf("database is at migration %d but the binary embeds %d: run the matching binary's `migrate` subcommand first", current, latest)
	}
	return assertBaseline(ctx, db)
}

func assertBaseline(ctx context.Context, db *sql.DB) error {
	for _, relation := range []string{
		"public.runs",
		"public.run_nodes",
		"public.run_loop_items",
		"public.run_start_idempotency",
		"public.run_summary_memory_jobs",
		"public.run_wakeups",
		"public.authoring_experiences",
		"public.rate_limit_windows",
		"public.org_digest_state",
		"public.schedule_entries",
		"public.tool_approval_requests",
		"public.run_actors",
		"public.agent_clients",
		"public.workflow_drafts",
		"public.draft_qualifications",
		"public.publish_requests",
		"public.handoffs",
		"public.agent_sessions",
		"public.agent_session_events",
		"public.agent_session_gates",
		"public.oauth_clients",
		"public.oauth_authorization_requests",
		"public.oauth_refresh_history",
		"public.run_event_sequences",
		"public.catalog_types",
		"public.catalog_entries",
		"public.catalog_links",
		"public.trigger_resource_dedupes",
		"public.stored_objects",
		"public.runs_source_trigger_event_idx",
		"public.run_events_run_seq_idx",
		"public.workflows_active_search_trgm_idx",
		"public.dead_letters_recovery_search_trgm_idx",
	} {
		var found sql.NullString
		if err := db.QueryRowContext(ctx, `SELECT to_regclass($1)`, relation).Scan(&found); err != nil {
			return fmt.Errorf("inspect schema relation %s: %w", relation, err)
		}
		if !found.Valid {
			return fmt.Errorf("database schema is incomplete: relation %s is missing; reset the database and rerun migrate", relation)
		}
	}
	for _, extension := range []string{"vector", "pg_trgm"} {
		var exists bool
		if err := db.QueryRowContext(ctx,
			`SELECT EXISTS (SELECT 1 FROM pg_extension WHERE extname = $1)`, extension).Scan(&exists); err != nil {
			return fmt.Errorf("inspect database extension %s: %w", extension, err)
		}
		if !exists {
			return fmt.Errorf("database schema is incomplete: extension %s is missing; reset the database and rerun migrate", extension)
		}
	}

	requiredColumns := []struct {
		relation string
		columns  []string
	}{
		{"run_start_idempotency", []string{"org_id", "idempotency_key", "run_id", "request_hash", "actor", "created_at"}},
		{"run_summary_memory_jobs", []string{"org_id", "run_id", "attempts", "next_attempt_at", "lease_token", "lease_expires_at", "completed_at"}},
		{"run_wakeups", []string{"run_node_id", "wake_at", "reason"}},
		{"rate_limit_windows", []string{"name", "key", "window_start", "count", "expires_at"}},
		{"org_digest_state", []string{"org_id", "last_sent_at", "batch_started_at", "delivered_recipients", "lease_token", "lease_expires_at", "next_attempt_at"}},
		{"authoring_experiences", []string{"org_id", "workflow_id", "workflow_version_id", "brief_key", "brief_json", "schema_version", "policy_version", "registered_at", "retain_until", "revoked_at", "created_by"}},
		{"organizations", []string{"id", "owner_user_id", "name", "plan"}},
		{"schedule_entries", []string{"next_fire_at", "claimed_due_at"}},
		{"runs", []string{"workflow_id", "trigger_kind"}},
		{"run_nodes", []string{"org_id", "heartbeat_at", "loop_execution_id", "loop_item_count", "loop_config_digest", "loop_replay_confirm_inputs", "loop_replay_confirm_unknown"}},
		{"run_events", []string{"org_id", "seq", "actor"}},
		{"run_event_sequences", []string{"run_id", "last_seq"}},
		{"trigger_resource_dedupes", []string{"org_id", "workflow_id", "node_id", "resource_key_hash", "trigger_event_id", "run_id", "claimed_at", "expires_at"}},
		{"workflow_versions", []string{"source"}},
		{"recovery_feedback", []string{"failure_signature"}},
		{"workflow_rollouts", []string{"decision_reason"}},
		{"agent_clients", []string{"gate_assignee", "gate_escalate_to", "gate_escalate_after_seconds"}},
		{"agent_session_gates", []string{"assignee", "escalate_to", "escalate_at", "escalated_at"}},
		{"upstream_health_sources", []string{"consecutive_failures", "failure_threshold"}},
		{"catalog_types", []string{"id", "org_id", "slug", "name", "description", "created_at", "updated_at"}},
		{"catalog_entries", []string{"id", "org_id", "type_id", "external_key", "name", "attributes_json", "source", "created_at", "updated_at"}},
		{"catalog_links", []string{"id", "org_id", "from_entry_id", "relation", "to_entry_id", "created_at"}},
	}
	for _, requirement := range requiredColumns {
		for _, column := range requirement.columns {
			var exists bool
			if err := db.QueryRowContext(ctx, `
				SELECT EXISTS (
					SELECT 1 FROM information_schema.columns
					WHERE table_schema = 'public' AND table_name = $1 AND column_name = $2
				)`, requirement.relation, column).Scan(&exists); err != nil {
				return fmt.Errorf("inspect schema column %s.%s: %w", requirement.relation, column, err)
			}
			if !exists {
				return fmt.Errorf("database schema is incomplete: column public.%s.%s is missing; reset the database and rerun migrate", requirement.relation, column)
			}
		}
	}

	// Without the trigger every event insert fails its NOT NULL seq; name the cause at boot.
	var sequenced bool
	if err := db.QueryRowContext(ctx, `
		SELECT EXISTS (
			SELECT 1 FROM pg_trigger
			WHERE tgrelid = 'public.run_events'::regclass AND tgname = 'run_events_assign_seq' AND tgenabled IN ('O', 'A')
		)`).Scan(&sequenced); err != nil {
		return fmt.Errorf("inspect run event sequence trigger: %w", err)
	}
	if !sequenced {
		return fmt.Errorf("database schema is incomplete: trigger run_events_assign_seq is missing; reset the database and rerun migrate")
	}

	// Session-draft saves use this index as their ON CONFLICT arbiter; an
	// older baseline built it non-unique, and an invalid index cannot arbitrate.
	var draftOriginReady bool
	if err := db.QueryRowContext(ctx, `
		SELECT COALESCE((SELECT indisunique AND indisvalid AND indisready
			AND indrelid = 'public.workflow_drafts'::regclass
			AND COALESCE(pg_get_expr(indpred, indrelid), '') LIKE '%observed_session%'
			FROM pg_index
			WHERE indexrelid = to_regclass('public.workflow_drafts_origin_session_idx')), false)`).Scan(&draftOriginReady); err != nil {
		return fmt.Errorf("inspect workflow draft origin index: %w", err)
	}
	if !draftOriginReady {
		return fmt.Errorf("database schema is outdated: index workflow_drafts_origin_session_idx must be unique and valid; reset the database and rerun migrate")
	}

	// The approval policy is enforced in the decision query; an older baseline's
	// CHECK would still refuse every self-approval the policy allows.
	var selfApprovalBlocked bool
	if err := db.QueryRowContext(ctx, `
		SELECT EXISTS (
			SELECT 1 FROM pg_constraint
			WHERE conrelid = 'public.tool_approval_requests'::regclass AND conname = 'tool_approval_requests_self_check'
		)`).Scan(&selfApprovalBlocked); err != nil {
		return fmt.Errorf("inspect tool approval constraints: %w", err)
	}
	if selfApprovalBlocked {
		return fmt.Errorf("database schema is outdated: constraint tool_approval_requests_self_check must not exist; reset the database and rerun migrate")
	}

	// Catalog tenant isolation relies on composite (org_id, ...) foreign keys;
	// an older baseline created bare single-column FKs.
	requiredCatalogFKs := []struct {
		relation   string
		constraint string
		referenced string
	}{
		{"public.catalog_entries", "catalog_entries_type_fkey", "public.catalog_types"},
		{"public.catalog_links", "catalog_links_from_entry_fkey", "public.catalog_entries"},
		{"public.catalog_links", "catalog_links_to_entry_fkey", "public.catalog_entries"},
	}
	for _, fk := range requiredCatalogFKs {
		var ready bool
		if err := db.QueryRowContext(ctx, `
			SELECT EXISTS (
				SELECT 1 FROM pg_constraint
				WHERE conrelid = $1::regclass
				  AND conname = $2
				  AND contype = 'f'
				  AND convalidated
				  AND array_length(conkey, 1) = 2
				  AND confrelid = $3::regclass
				  AND confdeltype = 'c'
			)`, fk.relation, fk.constraint, fk.referenced).Scan(&ready); err != nil {
			return fmt.Errorf("inspect catalog foreign key %s: %w", fk.constraint, err)
		}
		if !ready {
			return fmt.Errorf("database schema is outdated: composite foreign key %s is missing; reset the database and rerun migrate", fk.constraint)
		}
	}

	var obsoleteSchema bool
	if err := db.QueryRowContext(ctx,
		`SELECT EXISTS (SELECT 1 FROM pg_namespace WHERE nspname = 'drizzle')`).Scan(&obsoleteSchema); err != nil {
		return fmt.Errorf("inspect database namespaces: %w", err)
	}
	if obsoleteSchema {
		return fmt.Errorf("database contains an unsupported schema; reset the database and rerun migrate")
	}
	return nil
}

func latestEmbeddedVersion() (int64, error) {
	entries, err := migrations.ReadDir("sql")
	if err != nil {
		return 0, err
	}
	var latest int64
	for _, entry := range entries {
		var version int64
		if _, err := fmt.Sscanf(entry.Name(), "%d_", &version); err == nil && version > latest {
			latest = version
		}
	}
	if latest == 0 {
		return 0, fmt.Errorf("no embedded migrations found")
	}
	return latest, nil
}
