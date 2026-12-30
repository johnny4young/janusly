//! What the hourly retention pass removes and, above all, what it keeps.

mod common;

use common::*;
use janusly_server::objectstore::{self, Owner};
use janusly_server::retention;
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::sync::watch;
use uuid::Uuid;

/// Runs SQL in which `{org}` is the organization.
async fn seed(pool: &PgPool, org: &str, sql: &str) {
    sqlx::raw_sql(&sql.replace("{org}", org))
        .execute(pool)
        .await
        .unwrap_or_else(|err| panic!("{err}: {sql}"));
}

async fn ids(pool: &PgPool, org: &str, table: &str) -> Vec<String> {
    let sql = format!("SELECT id FROM {table} WHERE org_id = $1 ORDER BY id");
    sqlx::query_scalar(&sql)
        .bind(org)
        .fetch_all(pool)
        .await
        .unwrap()
}

/// `names` as the ids that the seeds of `org` use.
fn named(org: &str, names: &[&str]) -> Vec<String> {
    let mut ids: Vec<_> = names.iter().map(|name| format!("{org}-{name}")).collect();
    ids.sort();
    ids
}

async fn sweep(pool: &PgPool) -> Result<retention::RetentionSweep, String> {
    let (_running, stopping) = watch::channel(false);
    retention::sweep(pool, 30, &stopping).await
}

/// One run per name with one event, both `days` old.
async fn seed_runs(pool: &PgPool, org: &str, status: &str, days: i32, names: &[&str]) {
    for name in names {
        seed(
            pool,
            org,
            &format!(
                "INSERT INTO runs (id, org_id, workflow_version_id, status, created_at)
                   VALUES ('{{org}}-{name}', '{{org}}', 'v', '{status}', now() - interval '{days} days');
                 INSERT INTO run_nodes (id, run_id, org_id, node_id, status)
                   VALUES ('{{org}}-{name}-node', '{{org}}-{name}', '{{org}}', 'n', 'succeeded');
                 INSERT INTO run_events (id, run_id, org_id, type, seq, payload, created_at)
                   VALUES ('{{org}}-{name}-event', '{{org}}-{name}', '{{org}}', 'run.started', 1,
                           '{{\"big\": 12345678901234567890123}}', now() - interval '{days} days');"
            ),
        )
        .await;
    }
}

#[tokio::test]
async fn expired_history_goes_and_protected_history_stays() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let org = format!("retention-{}", Uuid::new_v4());
    seed_runs(
        &pool,
        &org,
        "succeeded",
        400,
        &[
            "old",
            "open-letter",
            "settled-letter",
            "open-case",
            "closed-case",
            "held",
            "late-event",
            "parent",
            "healing",
        ],
    )
    .await;
    seed_runs(&pool, &org, "running", 400, &["active", "child"]).await;
    seed_runs(&pool, &org, "failed", 100, &["recent"]).await;
    seed(&pool, &org, "
        UPDATE runs SET parent_run_id = '{org}-parent' WHERE id = '{org}-child';
        UPDATE run_events SET hold_until = now() + interval '1 day' WHERE id = '{org}-held-event';
        UPDATE run_events SET created_at = now() - interval '10 days' WHERE id = '{org}-late-event-event';
        INSERT INTO dead_letters (id, org_id, run_id, node_id, workflow_json, node_json, error_json, status, created_at)
          VALUES ('{org}-open', '{org}', '{org}-open-letter', 'n', '{}', '{}', '{}', 'open', now() - interval '400 days'),
                 ('{org}-resolved', '{org}', '{org}-settled-letter', 'n', '{}', '{}', '{}', 'resolved', now() - interval '400 days'),
                 ('{org}-replayed-recently', '{org}', '{org}-recent', 'n', '{}', '{}', '{}', 'replayed', now() - interval '100 days');
        INSERT INTO recovery_cases (id, org_id, run_id, workflow_version_id, source, detector_id, source_node_id, detector_kind, action, message, state)
          VALUES ('{org}-case-1', '{org}', '{org}-open-case', 'v', 's', 'd', 'n', 'k', 'observe', 'm', 'contained'),
                 ('{org}-case-2', '{org}', '{org}-closed-case', 'v', 's', 'd', 'n', 'k', 'observe', 'm', 'abandoned');
        INSERT INTO auto_healing_runs (id, org_id, dead_letter_id, signature, status, validation_run_id, loop_attempt_count)
          VALUES ('{org}-heal', '{org}', 'x', 's', 'validating', '{org}-healing', 1);
        INSERT INTO audit_logs (id, org_id, action, created_at, hold_until)
          VALUES ('{org}-audit-old', '{org}', 'a', now() - interval '400 days', NULL),
                 ('{org}-audit-held', '{org}', 'a', now() - interval '400 days', now() + interval '1 day'),
                 ('{org}-audit-recent', '{org}', 'a', now() - interval '300 days', NULL);
        INSERT INTO usage_events (id, org_id, metric, created_at, hold_until)
          VALUES ('{org}-usage-old', '{org}', 'm', now() - interval '100 days', NULL),
                 ('{org}-usage-held', '{org}', 'm', now() - interval '100 days', now() + interval '1 day'),
                 ('{org}-usage-now', '{org}', 'm', date_trunc('month', now()), NULL);
        INSERT INTO trigger_events (id, org_id, trigger_type, workflow_version_id, node_id, status, run_id, payload_json, created_at)
          VALUES ('{org}-trigger-orphan', '{org}', 't', 'v', 'n', 'skipped', NULL, '{}', now() - interval '400 days'),
                 ('{org}-trigger-buffered', '{org}', 't', 'v', 'n', 'buffered', NULL, '{}', now() - interval '400 days'),
                 ('{org}-trigger-of-old', '{org}', 't', 'v', 'n', 'started', '{org}-old', '{}', now() - interval '400 days'),
                 ('{org}-trigger-of-active', '{org}', 't', 'v', 'n', 'started', '{org}-active', '{}', now() - interval '400 days');
        INSERT INTO recovery_feedback (id, org_id, dead_letter_id, workflow_id, suggestion_mode, approach_label, accepted, created_at, hold_until)
          VALUES ('{org}-feedback-old', '{org}', 'x', 'w', 'm', 'l', true, now() - interval '200 days', NULL),
                 ('{org}-feedback-held', '{org}', 'x', 'w', 'm', 'l', true, now() - interval '200 days', now() + interval '1 day'),
                 ('{org}-feedback-recent', '{org}', 'x', 'w', 'm', 'l', true, now() - interval '100 days', NULL);
        INSERT INTO memory_entries (id, org_id, kind, content, embedding, embedding_provider, embedding_model, embedding_dimension, created_at, retain_until, hold_until)
          SELECT '{org}-memory-' || name, '{org}', 'k', 'c', array_fill(0, ARRAY[1024])::vector, 'p', 'm', 1024, now() - interval '400 days', keep, held
          FROM (VALUES ('lapsed', now() - interval '1 day', NULL::timestamptz), ('held', now() - interval '1 day', now() + interval '1 day'),
                       ('valid', now() + interval '1 day', NULL)) AS entry (name, keep, held);
    ")
    .await;
    // An organization with longer windows than the age of its rows.
    let patient = format!("retention-{}", Uuid::new_v4());
    for key in ["runsDays", "auditLogsDays"] {
        set_org_config(&pool, &patient, &format!("retention.{key}"), json!(730)).await;
    }
    seed_runs(&pool, &patient, "succeeded", 400, &["old"]).await;
    seed(
        &pool,
        &patient,
        "INSERT INTO audit_logs (id, org_id, action, created_at)
        VALUES ('{org}-audit', '{org}', 'a', now() - interval '400 days')",
    )
    .await;

    sweep(&pool).await.expect("retention sweep");

    let runs = [
        "open-letter",
        "open-case",
        "held",
        "late-event",
        "parent",
        "healing",
        "active",
        "child",
        "recent",
    ];
    assert_eq!(ids(&pool, &org, "runs").await, named(&org, &runs));
    let nodes: Vec<_> = runs.iter().map(|name| format!("{name}-node")).collect();
    let nodes: Vec<_> = nodes.iter().map(String::as_str).collect();
    assert_eq!(ids(&pool, &org, "run_nodes").await, named(&org, &nodes));
    assert_eq!(
        ids(&pool, &org, "run_events").await,
        named(&org, &["held-event", "late-event-event"])
    );
    assert_eq!(
        ids(&pool, &org, "dead_letters").await,
        named(&org, &["open", "replayed-recently"])
    );
    // The purge of the memory entries leaves its own audit row.
    let audits = ids(&pool, &org, "audit_logs").await;
    assert_eq!(audits.len(), 3, "{audits:?}");
    assert!(!audits.contains(&format!("{org}-audit-old")));
    let purge: Value = sqlx::query_scalar(
        "SELECT metadata FROM audit_logs WHERE org_id = $1 AND action = 'memory.bulk.purged'",
    )
    .bind(&org)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(purge, json!({ "entries": 1, "reason": "retention" }));
    assert_eq!(
        ids(&pool, &org, "usage_events").await,
        named(&org, &["usage-held", "usage-now"])
    );
    assert_eq!(
        ids(&pool, &org, "trigger_events").await,
        named(&org, &["trigger-buffered", "trigger-of-active"])
    );
    assert_eq!(
        ids(&pool, &org, "recovery_feedback").await,
        named(&org, &["feedback-held", "feedback-recent"])
    );
    assert_eq!(
        ids(&pool, &org, "memory_entries").await,
        named(&org, &["memory-held", "memory-valid"])
    );
    assert_eq!(
        ids(&pool, &patient, "runs").await,
        named(&patient, &["old"])
    );
    assert_eq!(
        ids(&pool, &patient, "audit_logs").await,
        named(&patient, &["audit"])
    );
    assert_eq!(
        ids(&pool, &patient, "run_events").await,
        Vec::<String>::new()
    );
}

#[tokio::test]
async fn files_go_with_the_run_or_event_that_owns_them() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let _store = local_store();
    let org = format!("retention-{}", Uuid::new_v4());
    // The files of the other tests are in stores that no longer exist.
    seed(&pool, &org, "DELETE FROM stored_objects").await;
    seed_runs(&pool, &org, "succeeded", 400, &["old"]).await;
    seed_runs(&pool, &org, "running", 400, &["active"]).await;
    seed(&pool, &org, "INSERT INTO trigger_events (id, org_id, trigger_type, workflow_version_id, node_id, status, payload_json, created_at)
        VALUES ('{org}-mail', '{org}', 'email_received', 'v', 'n', 'skipped', '{}', now() - interval '400 days'),
               ('{org}-parked', '{org}', 'email_received', 'v', 'n', 'buffered', '{}', now() - interval '400 days')")
    .await;
    let key = |folder: &str, owner: &str| format!("orgs/{org}/{folder}/{org}-{owner}/file.pdf");
    let (old, active) = (format!("{org}-old"), format!("{org}-active"));
    let (mail, parked) = (format!("{org}-mail"), format!("{org}-parked"));
    for (owner, key) in [
        (Owner::Run(&old), key("pdf", "old")),
        (Owner::Run(&active), key("pdf", "active")),
        (Owner::TriggerEvent(&mail), key("email", "mail")),
        (Owner::TriggerEvent(&parked), key("email", "parked")),
    ] {
        let stored = objectstore::put_owned(&pool, &org, owner, &key, b"x", "application/pdf");
        assert!(stored.await.unwrap().ok);
    }
    // Everything is looked at now; the owners decide.
    seed(
        &pool,
        &org,
        "UPDATE stored_objects SET stored_at = now() - interval '2 days', check_after = now()",
    )
    .await;

    let swept = sweep(&pool).await.expect("retention sweep");
    assert_eq!(swept.files_deleted, 2);
    let exists = async |key: String| objectstore::get(&key, 10).await.found;
    assert!(!exists(key("pdf", "old")).await);
    assert!(!exists(key("email", "mail")).await);
    assert!(exists(key("pdf", "active")).await);
    assert!(exists(key("email", "parked")).await);
    let recorded: Vec<String> =
        sqlx::query_scalar("SELECT object_key FROM stored_objects ORDER BY object_key")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(recorded, [key("email", "parked"), key("pdf", "active")]);

    // A file of another store keeps its record, because nothing proves it is gone.
    seed(&pool, &org, "DELETE FROM runs WHERE org_id = '{org}';
        UPDATE stored_objects SET location = 'elsewhere', check_after = now() WHERE root_run_id IS NOT NULL")
    .await;
    assert_eq!(
        sweep(&pool).await.expect("retention sweep").files_deleted,
        0
    );
    assert!(exists(key("pdf", "active")).await);
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM stored_objects")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(left, 2);
}

#[tokio::test]
async fn archived_events_leave_only_after_their_export() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let org = format!("retention-{}", Uuid::new_v4());
    seed(&pool, &org, "DELETE FROM stored_objects").await;
    set_org_config(&pool, &org, "retention.archiveRunEvents", json!(true)).await;
    seed_runs(&pool, &org, "succeeded", 400, &["old"]).await;
    let kept = named(&org, &["old"]);

    // Waiting for a store keeps the run and its events, and is not a failure.
    sweep(&pool).await.expect("retention sweep");
    assert_eq!(ids(&pool, &org, "runs").await, kept);
    assert_eq!(
        ids(&pool, &org, "run_events").await,
        named(&org, &["old-event"])
    );

    let store = local_store();
    // A store that refuses the export keeps them too.
    std::fs::write(&store.dir, "not a folder").unwrap();
    assert!(sweep(&pool).await.is_err());
    assert_eq!(
        ids(&pool, &org, "run_events").await,
        named(&org, &["old-event"])
    );
    std::fs::remove_file(&store.dir).unwrap();

    sweep(&pool).await.expect("retention sweep");
    assert_eq!(ids(&pool, &org, "runs").await, Vec::<String>::new());
    let day = (chrono::Utc::now() - chrono::Duration::days(90)).format("%Y-%m-%d");
    let key = format!("orgs/{org}/archive/run-events/{day}/{org}-old-event.jsonl");
    let archived = String::from_utf8(objectstore::get(&key, 10_000).await.body).unwrap();
    assert!(archived.contains("12345678901234567890123"), "{archived}");
    let event: Value = serde_json::from_str(archived.trim_end()).unwrap();
    assert_eq!(event["runId"], json!(kept[0]));
    assert_eq!(event["type"], "run.started");
}

#[tokio::test]
async fn short_lived_records_expire() {
    let _guard = DB_QUEUE_LOCK.lock().await;
    let Some(pool) = test_pool().await else {
        return;
    };
    let org = format!("retention-{}", Uuid::new_v4());
    seed(&pool, &org, "
        INSERT INTO eval_datasets (id, org_id, name, retention_days, created_at)
          VALUES ('{org}-lapsed', '{org}', 'lapsed', 5, now() - interval '6 days'),
                 ('{org}-valid', '{org}', 'valid', 7, now() - interval '6 days'),
                 ('{org}-endless', '{org}', 'endless', NULL, now() - interval '900 days');
        INSERT INTO eval_examples (id, org_id, dataset_id, source_feedback_id, expected_approach_label, suggestion_mode)
          VALUES ('{org}-lapsed-example', '{org}', '{org}-lapsed', 'f1', 'l', 'm'),
                 ('{org}-valid-example', '{org}', '{org}-valid', 'f2', 'l', 'm');
        INSERT INTO agent_sessions (id, org_id, agent_client_id, external_session_id, runtime, started_at, last_event_at)
          VALUES ('{org}-silent', '{org}', 'c', 'silent', 'codex', now(), now() - interval '15 days'),
                 ('{org}-recent', '{org}', 'c', 'recent', 'codex', now(), now() - interval '13 days');
        INSERT INTO agent_session_gates (id, org_id, agent_client_id, session_id, tool_use_id, tool, content, expires_at, created_at)
          VALUES ('{org}-gate-old', '{org}', 'c', '{org}-recent', 't1', 'Bash', '{}', now() - interval '8 days', now() - interval '8 days'),
                 ('{org}-gate-new', '{org}', 'c', '{org}-recent', 't2', 'Bash', '{}', now() + interval '1 hour', now());
    ")
    .await;
    sweep(&pool).await.expect("retention sweep");
    assert_eq!(
        ids(&pool, &org, "eval_datasets").await,
        named(&org, &["valid", "endless"])
    );
    assert_eq!(
        ids(&pool, &org, "eval_examples").await,
        named(&org, &["valid-example"])
    );
    assert_eq!(
        ids(&pool, &org, "agent_sessions").await,
        named(&org, &["recent"])
    );
    let gates: Vec<(String, bool)> = sqlx::query_as(
        "SELECT status, content IS NULL FROM agent_session_gates WHERE org_id = $1 ORDER BY id",
    )
    .bind(&org)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        gates,
        [("pending".to_owned(), false), ("expired".to_owned(), true)]
    );
}
