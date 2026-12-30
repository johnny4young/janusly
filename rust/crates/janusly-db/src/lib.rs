pub mod agent_clients;
pub mod agent_sessions;
pub mod ai_ops;
pub mod audit;
pub mod auth;
pub mod authoring;
pub mod background_loops;
pub mod billing;
pub mod credentials;
pub mod dag_worker;
pub mod digest;
pub mod dlq;
pub mod engine_extras;
pub mod evals;
pub mod identity;
pub mod mcp;
pub mod mcp_server;
pub mod oauth;
pub mod ops_rollout;
pub mod org_admin;
pub mod org_catalog;
pub mod org_extras;
pub mod productsurface;
pub mod prompts;
pub mod publish_requests;
pub mod ratelimit;
pub mod recovery;
pub mod recovery_extra;
pub mod recovery_ops;
pub mod reports;
pub mod retention;
pub mod run_lifecycle;
pub mod runmap;
pub mod runs;
pub mod schedule;
pub mod scim;
pub mod semantic_recovery;
pub mod slack_interactions;
pub mod sso;
pub mod system_ops;
pub mod trigger_ingest;
pub mod upstream;
pub mod usage;
pub mod workflow_health;
pub mod workflow_lifecycle;
pub mod workflow_meta;
pub mod workflows;

use std::time::Duration;

use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;

pub async fn connect_api_pool(
    database_url: &str,
    max_connections: u32,
) -> Result<PgPool, sqlx::Error> {
    PgPoolOptions::new()
        .max_connections(max_connections)
        .acquire_timeout(Duration::from_secs(5))
        .test_before_acquire(false)
        .idle_timeout(Duration::from_secs(300))
        .max_lifetime(Duration::from_secs(1800))
        .connect(database_url)
        .await
}

pub async fn ping(pool: &PgPool) -> Result<(), sqlx::Error> {
    sqlx::query_scalar::<_, i32>("SELECT 1")
        .fetch_one(pool)
        .await
        .map(|_| ())
}
