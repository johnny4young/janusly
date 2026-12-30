//! Embedded PostgreSQL 18 baseline schema migration runner (`janusly-server migrate`)
//! and startup migration verification, 100% compatible with the `janusly_schema_version`
//! journal and advisory lock (`0x4a616e75736c7947`).

use sqlx::postgres::PgPoolOptions;
use sqlx::{Executor, PgPool};
use std::time::Duration;

const BASELINE_SQL: &str = include_str!("../../../../db/migrations/00001_baseline.sql");
const MIGRATION_LOCK_KEY: i64 = 0x4a61_6e75_736c_7947; // "JanuslyG"
const LATEST_VERSION: i64 = 1;

const REQUIRED_RELATIONS: &[&str] = &[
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
    "public.trigger_events",
    "public.trigger_resource_dedupes",
    "public.stored_objects",
    "public.runs_source_trigger_event_idx",
    "public.run_events_run_seq_idx",
    "public.workflows_active_search_trgm_idx",
    "public.dead_letters_recovery_search_trgm_idx",
    "public.sso_connections_provider_conn_id_idx",
];

const REQUIRED_EXTENSIONS: &[&str] = &["vector", "pg_trgm"];

const REQUIRED_COLUMNS: &[(&str, &[&str])] = &[
    (
        "run_start_idempotency",
        &[
            "org_id",
            "idempotency_key",
            "run_id",
            "request_hash",
            "actor",
            "created_at",
        ],
    ),
    (
        "run_summary_memory_jobs",
        &[
            "org_id",
            "run_id",
            "attempts",
            "next_attempt_at",
            "lease_token",
            "lease_expires_at",
            "completed_at",
        ],
    ),
    ("run_wakeups", &["run_node_id", "wake_at", "reason"]),
    (
        "rate_limit_windows",
        &["name", "key", "window_start", "count", "expires_at"],
    ),
    (
        "org_digest_state",
        &[
            "org_id",
            "last_sent_at",
            "batch_started_at",
            "delivered_recipients",
            "lease_token",
            "lease_expires_at",
            "next_attempt_at",
        ],
    ),
    (
        "authoring_experiences",
        &[
            "org_id",
            "workflow_id",
            "workflow_version_id",
            "brief_key",
            "brief_json",
            "schema_version",
            "policy_version",
            "registered_at",
            "retain_until",
            "revoked_at",
            "created_by",
        ],
    ),
    ("organizations", &["id", "owner_user_id", "name", "plan"]),
    ("schedule_entries", &["next_fire_at", "claimed_due_at"]),
    ("runs", &["workflow_id", "trigger_kind"]),
    (
        "run_nodes",
        &[
            "org_id",
            "heartbeat_at",
            "loop_execution_id",
            "loop_item_count",
            "loop_config_digest",
            "loop_replay_confirm_inputs",
            "loop_replay_confirm_unknown",
        ],
    ),
    ("run_events", &["org_id", "seq", "actor"]),
    ("run_event_sequences", &["run_id", "last_seq"]),
    ("trigger_events", &["submitted_by"]),
    (
        "trigger_resource_dedupes",
        &[
            "org_id",
            "workflow_id",
            "node_id",
            "resource_key_hash",
            "trigger_event_id",
            "run_id",
            "claimed_at",
            "expires_at",
        ],
    ),
    ("workflow_versions", &["source"]),
    ("recovery_feedback", &["failure_signature"]),
    ("workflow_rollouts", &["decision_reason"]),
    (
        "agent_clients",
        &[
            "gate_assignee",
            "gate_escalate_to",
            "gate_escalate_after_seconds",
        ],
    ),
    (
        "agent_session_gates",
        &["assignee", "escalate_to", "escalate_at", "escalated_at"],
    ),
    (
        "upstream_health_sources",
        &["consecutive_failures", "failure_threshold"],
    ),
    (
        "catalog_types",
        &[
            "id",
            "org_id",
            "slug",
            "name",
            "description",
            "created_at",
            "updated_at",
        ],
    ),
    (
        "catalog_entries",
        &[
            "id",
            "org_id",
            "type_id",
            "external_key",
            "name",
            "attributes_json",
            "source",
            "created_at",
            "updated_at",
        ],
    ),
    (
        "catalog_links",
        &[
            "id",
            "org_id",
            "from_entry_id",
            "relation",
            "to_entry_id",
            "created_at",
        ],
    ),
];

/// Objects an older baseline built differently under the same version, each
/// with a query that is true when the database has the current shape.
const REQUIRED_SHAPES: &[(&str, &str)] = &[
    (
        "trigger run_events_assign_seq is missing",
        "SELECT EXISTS (SELECT 1 FROM pg_trigger WHERE tgrelid = 'public.run_events'::regclass \
         AND tgname = 'run_events_assign_seq' AND tgenabled IN ('O', 'A'))",
    ),
    (
        "index workflow_drafts_origin_session_idx must be unique and valid",
        "SELECT coalesce((SELECT indisunique AND indisvalid AND indisready \
           AND indrelid = 'public.workflow_drafts'::regclass \
           AND coalesce(pg_get_expr(indpred, indrelid), '') LIKE '%observed_session%' \
         FROM pg_index WHERE indexrelid = to_regclass('public.workflow_drafts_origin_session_idx')), false)",
    ),
    (
        "constraint tool_approval_requests_self_check must not exist",
        "SELECT NOT EXISTS (SELECT 1 FROM pg_constraint \
         WHERE conrelid = 'public.tool_approval_requests'::regclass \
           AND conname = 'tool_approval_requests_self_check')",
    ),
    (
        "constraint run_actors_role_check must allow the submit role",
        "SELECT EXISTS (SELECT 1 FROM pg_constraint WHERE conrelid = 'public.run_actors'::regclass \
           AND conname = 'run_actors_role_check' AND pg_get_constraintdef(oid) LIKE '%submit%')",
    ),
    (
        "composite foreign keys of the catalog tables are missing",
        "SELECT count(*) = 3 FROM pg_constraint \
         WHERE contype = 'f' AND convalidated AND array_length(conkey, 1) = 2 AND confdeltype = 'c' \
           AND (conrelid, conname, confrelid) IN ( \
             ('public.catalog_entries'::regclass, 'catalog_entries_type_fkey', 'public.catalog_types'::regclass), \
             ('public.catalog_links'::regclass, 'catalog_links_from_entry_fkey', 'public.catalog_entries'::regclass), \
             ('public.catalog_links'::regclass, 'catalog_links_to_entry_fkey', 'public.catalog_entries'::regclass))",
    ),
    (
        "schema drizzle must not exist",
        "SELECT NOT EXISTS (SELECT 1 FROM pg_namespace WHERE nspname = 'drizzle')",
    ),
];

const OUTDATED_HINT: &str = "this database comes from another baseline and has no upgrade path; run `migrate` on a new empty database";

fn extract_up_sql(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed == "-- +goose Down" {
            break;
        }
        if trimmed.starts_with("-- +goose ") {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// Applies the embedded PostgreSQL 18 baseline migration idempotently under
/// PostgreSQL session advisory lock `MIGRATION_LOCK_KEY`.
pub async fn run_migrations(database_url: &str) -> Result<(), String> {
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(10))
        .connect(database_url)
        .await
        .map_err(|e| format!("connect database for migrate: {e}"))?;

    let mut conn = pool
        .acquire()
        .await
        .map_err(|e| format!("acquire migration connection: {e}"))?;

    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(MIGRATION_LOCK_KEY)
        .execute(&mut *conn)
        .await
        .map_err(|e| format!("acquire migration lock: {e}"))?;

    let apply_res = async {
        // Create Goose-compatible journal table if missing.
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS public.janusly_schema_version ( \
               id integer GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, \
               version_id bigint NOT NULL, \
               is_applied boolean NOT NULL, \
               tstamp timestamp without time zone DEFAULT now() NOT NULL \
             )",
        )
        .execute(&mut *conn)
        .await
        .map_err(|e| format!("create schema version table: {e}"))?;

        let current: Option<i64> = sqlx::query_scalar(
            "SELECT version_id FROM public.janusly_schema_version \
             WHERE is_applied = true ORDER BY id DESC LIMIT 1",
        )
        .fetch_optional(&mut *conn)
        .await
        .map_err(|e| format!("read current migration version: {e}"))?;

        if current.unwrap_or(0) < LATEST_VERSION {
            let up_sql = extract_up_sql(BASELINE_SQL);
            conn.execute(up_sql.as_str())
                .await
                .map_err(|e| format!("apply baseline migration: {e}"))?;

            sqlx::query(
                "INSERT INTO public.janusly_schema_version (version_id, is_applied) \
                 VALUES (0, true), ($1, true)",
            )
            .bind(LATEST_VERSION)
            .execute(&mut *conn)
            .await
            .map_err(|e| format!("record baseline migration version: {e}"))?;
        }
        Ok::<(), String>(())
    }
    .await;

    let _ = sqlx::query("SELECT pg_advisory_unlock($1)")
        .bind(MIGRATION_LOCK_KEY)
        .execute(&mut *conn)
        .await;
    drop(conn);

    apply_res?;
    assert_migrated(&pool).await?;
    pool.close().await;
    Ok(())
}

/// Verifies the database has the exact embedded schema version and required baseline tables.
pub async fn assert_migrated(pool: &PgPool) -> Result<(), String> {
    let journal: Option<String> = sqlx::query_scalar("SELECT to_regclass($1)::text")
        .bind("public.janusly_schema_version")
        .fetch_optional(pool)
        .await
        .map_err(|e| format!("inspect migration journal: {e}"))?
        .flatten();
    if journal.is_none() {
        return Err(
            "database is not migrated: run the binary with the `migrate` subcommand first"
                .to_owned(),
        );
    }

    let current: Option<i64> = sqlx::query_scalar(
        "SELECT version_id FROM public.janusly_schema_version \
         WHERE is_applied = true ORDER BY id DESC LIMIT 1",
    )
    .fetch_optional(pool)
    .await
    .map_err(|e| format!("read migration version: {e}"))?;
    let current = current.ok_or_else(|| {
        "database is not migrated: run the binary with the `migrate` subcommand first".to_owned()
    })?;
    if current != LATEST_VERSION {
        return Err(format!(
            "database is at migration {current} but the binary embeds {LATEST_VERSION}: run `migrate` first"
        ));
    }

    for rel in REQUIRED_RELATIONS {
        let found: Option<String> = sqlx::query_scalar("SELECT to_regclass($1)::text")
            .bind(*rel)
            .fetch_optional(pool)
            .await
            .map_err(|e| format!("check baseline table {rel}: {e}"))?
            .flatten();
        if found.is_none() {
            return Err(format!("{rel} is missing: {OUTDATED_HINT}"));
        }
    }
    for extension in REQUIRED_EXTENSIONS {
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_extension WHERE extname = $1)")
                .bind(*extension)
                .fetch_one(pool)
                .await
                .map_err(|e| format!("check extension {extension}: {e}"))?;
        if !exists {
            return Err(format!("extension {extension} is missing: {OUTDATED_HINT}"));
        }
    }
    for (table, columns) in REQUIRED_COLUMNS {
        let missing: Vec<String> = sqlx::query_scalar(
            "SELECT c FROM unnest($2::text[]) c WHERE NOT EXISTS ( \
               SELECT 1 FROM information_schema.columns \
               WHERE table_schema = 'public' AND table_name = $1 AND column_name = c)",
        )
        .bind(*table)
        .bind(*columns)
        .fetch_all(pool)
        .await
        .map_err(|e| format!("check columns of {table}: {e}"))?;
        if !missing.is_empty() {
            return Err(format!(
                "column public.{table}.{} is missing: {OUTDATED_HINT}",
                missing.join(", ")
            ));
        }
    }
    for (problem, check) in REQUIRED_SHAPES {
        let ready: bool = sqlx::query_scalar(check)
            .fetch_one(pool)
            .await
            .map_err(|e| format!("check that {problem}: {e}"))?;
        if !ready {
            return Err(format!("{problem}: {OUTDATED_HINT}"));
        }
    }
    Ok(())
}
