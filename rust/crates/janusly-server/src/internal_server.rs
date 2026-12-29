//! Internal observability HTTP surface (`127.0.0.1:9464` by default):
//! `GET /build` (build provenance) and `GET /metrics` (Prometheus text exposition).

use std::fmt::Write as _;

use axum::body::Body;
use axum::extract::State;
use axum::http::header::{self, HeaderValue};
use axum::http::{Response, StatusCode};
use axum::routing::get;
use axum::Router;
use serde::Serialize;
use sqlx::PgPool;

use crate::background_loops::SweepHealthRegistry;
use crate::ratelimit::RateLimiter;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildIdentity {
    pub verified: bool,
    pub commit: String,
    pub tree: String,
    pub artifact_sha256: String,
    pub built_at: String,
}

impl BuildIdentity {
    pub fn from_env() -> Self {
        let commit = option_env!("JANUSLY_BUILD_COMMIT")
            .map(str::to_owned)
            .or_else(|| std::env::var("JANUSLY_BUILD_COMMIT").ok())
            .unwrap_or_else(|| "dev".to_owned());
        let tree = option_env!("JANUSLY_BUILD_TREE")
            .map(str::to_owned)
            .or_else(|| std::env::var("JANUSLY_BUILD_TREE").ok())
            .unwrap_or_default();
        let artifact_sha256 = option_env!("JANUSLY_BUILD_ARTIFACT_SHA256")
            .map(str::to_owned)
            .or_else(|| std::env::var("JANUSLY_BUILD_ARTIFACT_SHA256").ok())
            .unwrap_or_default();
        let built_at = option_env!("JANUSLY_BUILD_TIME")
            .map(str::to_owned)
            .or_else(|| std::env::var("JANUSLY_BUILD_TIME").ok())
            .unwrap_or_default();
        let verified = !commit.is_empty() && commit != "dev" && !tree.is_empty();
        Self {
            verified,
            commit,
            tree,
            artifact_sha256,
            built_at,
        }
    }
}

#[derive(Clone)]
pub struct InternalServerState {
    pub identity: BuildIdentity,
    pub instance_id: String,
    pub api_pool: Option<PgPool>,
    pub worker_pool: Option<PgPool>,
    pub limiter: Option<RateLimiter>,
    pub sweeps: SweepHealthRegistry,
}

pub fn build_internal_router(state: InternalServerState) -> Router {
    Router::new()
        .route("/build", get(build_handler))
        .route("/metrics", get(metrics_handler))
        .with_state(state)
}

async fn build_handler(State(state): State<InternalServerState>) -> Response<Body> {
    let body = serde_json::to_vec(&state.identity).unwrap_or_else(|_| b"{}".to_vec());
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, HeaderValue::from_static("application/json"))
        .header(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))
        .body(Body::from(body))
        .expect("build response")
}

async fn metrics_handler(State(state): State<InternalServerState>) -> Response<Body> {
    let mut out = String::with_capacity(2048);

    // OTel Resource identity gauge.
    let _ = writeln!(
        out,
        "# HELP target_info OTel Resource identity for this process.\n\
         # TYPE target_info gauge\n\
         target_info{{service_name=\"janusly\",service_namespace=\"janusly\",service_instance_id=\"{}\"}} 1",
        prom_escape(&state.instance_id)
    );

    // Rate-limiter degraded buckets gauge.
    let degraded = state
        .limiter
        .as_ref()
        .map(|l| l.tracker().public().degraded_buckets.len())
        .unwrap_or(0);
    let _ = writeln!(
        out,
        "# HELP janusly_rate_limit_degraded_buckets Rate-limiter buckets currently failing open in this process.\n\
         # TYPE janusly_rate_limit_degraded_buckets gauge\n\
         janusly_rate_limit_degraded_buckets {degraded}"
    );

    // Bounded PostgreSQL pool stats.
    let _ = writeln!(
        out,
        "# HELP janusly_db_pool_connections Database pool connections by pool and state.\n\
         # TYPE janusly_db_pool_connections gauge"
    );
    for (name, pool_opt) in [("api", &state.api_pool), ("worker", &state.worker_pool)] {
        if let Some(pool) = pool_opt {
            let size = pool.size();
            let idle = pool.num_idle();
            let _ = writeln!(
                out,
                "janusly_db_pool_connections{{pool=\"{name}\",state=\"size\"}} {size}"
            );
            let _ = writeln!(
                out,
                "janusly_db_pool_connections{{pool=\"{name}\",state=\"idle\"}} {idle}"
            );
        }
    }

    // Live Postgres queue depth & open dead letters (bounded 1s query).
    if let Some(pool) = state.api_pool.as_ref() {
        if let Ok(Ok(qh)) = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            janusly_db::system_ops::query_queue_health(pool),
        )
        .await
        {
            let _ = writeln!(
                out,
                "# HELP janusly_queue_depth Current workflow node queue depth.\n\
                 # TYPE janusly_queue_depth gauge\n\
                 janusly_queue_depth{{state=\"waiting\"}} {}\n\
                 janusly_queue_depth{{state=\"active\"}} {}",
                qh.waiting, qh.active
            );
        }
        if let Ok(Ok(open_dlq)) = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM dead_letters WHERE status = 'open'")
                .fetch_one(pool),
        )
        .await
        {
            let _ = writeln!(
                out,
                "# HELP janusly_dead_letters_open Open dead-letter entries awaiting triage.\n\
                 # TYPE janusly_dead_letters_open gauge\n\
                 janusly_dead_letters_open {open_dlq}"
            );
        }
    }

    // Supervised sweep counters.
    let snap = state.sweeps.snapshot();
    if !snap.is_empty() {
        let _ = writeln!(
            out,
            "# HELP janusly_sweep_runs_total Total supervised background sweep passes.\n\
             # TYPE janusly_sweep_runs_total counter"
        );
        for (name, st) in &snap {
            let _ = writeln!(
                out,
                "janusly_sweep_runs_total{{sweep=\"{}\"}} {}",
                prom_escape(name),
                st.runs
            );
        }
        let _ = writeln!(
            out,
            "# HELP janusly_sweep_failures_total Total failed supervised background sweep passes.\n\
             # TYPE janusly_sweep_failures_total counter"
        );
        for (name, st) in &snap {
            let _ = writeln!(
                out,
                "janusly_sweep_failures_total{{sweep=\"{}\"}} {}",
                prom_escape(name),
                st.failures
            );
        }
    }

    Response::builder()
        .status(StatusCode::OK)
        .header(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; version=0.0.4; charset=utf-8"),
        )
        .body(Body::from(out))
        .expect("metrics response")
}

fn prom_escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}
