//! A database from another baseline has the same version number, so the boot
//! check reads its shape.

mod common;

use common::test_pool;
use janusly_db::connect_api_pool;
use janusly_server::migrate::{assert_migrated, run_migrations};
use url::Url;
use uuid::Uuid;

#[tokio::test]
async fn a_database_from_another_baseline_is_refused() {
    let Some(admin) = test_pool().await else {
        return;
    };
    let name = format!("gate_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&admin)
        .await
        .expect("create database");
    let mut url = Url::parse(&std::env::var("JANUSLY_DATABASE_URL").unwrap()).unwrap();
    url.set_path(&name);
    run_migrations(url.as_str()).await.expect("first migration");
    run_migrations(url.as_str())
        .await
        .expect("second migration");
    let pool = connect_api_pool(url.as_str(), 2).await.unwrap();

    for (older, current, missing) in [
        (
            "ALTER TABLE trigger_events DROP COLUMN submitted_by",
            "ALTER TABLE trigger_events ADD COLUMN submitted_by text",
            "public.trigger_events.submitted_by",
        ),
        (
            "ALTER TABLE run_actors DROP CONSTRAINT run_actors_role_check, ADD CONSTRAINT run_actors_role_check CHECK (role IN ('redrive', 'fix', 'resume', 'output', 'service'))",
            "ALTER TABLE run_actors DROP CONSTRAINT run_actors_role_check, ADD CONSTRAINT run_actors_role_check CHECK (role IN ('redrive', 'fix', 'resume', 'output', 'service', 'submit'))",
            "run_actors_role_check",
        ),
        (
            "ALTER TABLE tool_approval_requests ADD CONSTRAINT tool_approval_requests_self_check CHECK (true)",
            "ALTER TABLE tool_approval_requests DROP CONSTRAINT tool_approval_requests_self_check",
            "tool_approval_requests_self_check",
        ),
        (
            "ALTER TABLE run_events DISABLE TRIGGER run_events_assign_seq",
            "ALTER TABLE run_events ENABLE TRIGGER run_events_assign_seq",
            "run_events_assign_seq",
        ),
        (
            "ALTER INDEX sso_connections_provider_conn_id_idx RENAME TO other_idx",
            "ALTER INDEX other_idx RENAME TO sso_connections_provider_conn_id_idx",
            "sso_connections_provider_conn_id_idx",
        ),
    ] {
        sqlx::query(older).execute(&pool).await.expect(older);
        let refused = assert_migrated(&pool).await.expect_err(missing);
        assert!(refused.contains(missing), "{refused}");
        assert!(refused.contains("new empty database"), "{refused}");
        sqlx::query(current).execute(&pool).await.expect(current);
        assert_migrated(&pool).await.expect("current shape");
    }

    pool.close().await;
    sqlx::query(&format!("DROP DATABASE {name} WITH (FORCE)"))
        .execute(&admin)
        .await
        .unwrap();
}
