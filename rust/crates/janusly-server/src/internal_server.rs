//! Internal observability HTTP surface (`127.0.0.1:9464` by default):
//! `GET /build` (build provenance) and `GET /metrics` (Prometheus text exposition).

use std::fmt::Write as _;
use std::io::Read as _;

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::header::{self, HeaderValue};
use axum::http::{Response, StatusCode};
use axum::routing::get;
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::PgPool;

use crate::background_loops::SweepHealthRegistry;
use crate::metrics::{self, prom_escape};
use crate::ratelimit::RateLimiter;
use janusly_db::system_ops;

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
    /// Reads immutable build identity from compile-time values and hashes the
    /// running executable for `artifact_sha256` (never trusting runtime env vars).
    pub fn from_env() -> Self {
        let commit = option_env!("JANUSLY_BUILD_COMMIT")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("dev")
            .to_owned();
        let tree = option_env!("JANUSLY_BUILD_TREE")
            .map(str::trim)
            .unwrap_or_default()
            .to_owned();
        let artifact_sha256 = option_env!("JANUSLY_BUILD_ARTIFACT_SHA256")
            .map(str::trim)
            .filter(|s| is_hex_len(s, 64))
            .map(str::to_owned)
            .unwrap_or_else(hash_current_executable);
        let built_at = option_env!("JANUSLY_BUILD_TIME")
            .map(str::trim)
            .unwrap_or_default()
            .to_owned();
        Self::from_parts(commit, tree, artifact_sha256, built_at)
    }

    pub fn from_parts(
        commit: String,
        tree: String,
        artifact_sha256: String,
        built_at: String,
    ) -> Self {
        let verified =
            is_real_git_oid(&commit) && is_real_git_oid(&tree) && is_hex_len(&artifact_sha256, 64);
        Self {
            verified,
            commit,
            tree,
            artifact_sha256,
            built_at,
        }
    }
}

fn is_hex_len(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_real_git_oid(value: &str) -> bool {
    is_hex_len(value, 40) && value.bytes().any(|b| b != b'0')
}

fn hash_current_executable() -> String {
    let Ok(path) = std::env::current_exe() else {
        return String::new();
    };
    let Ok(mut file) = std::fs::File::open(path) else {
        return String::new();
    };
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => hasher.update(&buf[..n]),
            Err(_) => return String::new(),
        }
    }
    hex::encode(hasher.finalize())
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
        .header(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        )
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
            let max = pool.options().get_max_connections() as usize;
            let acquired = (size as usize).saturating_sub(idle);
            for (state, count) in [("acquired", acquired), ("idle", idle), ("max", max)] {
                let _ = writeln!(
                    out,
                    "janusly_db_pool_connections{{pool=\"{name}\",state=\"{state}\"}} {count}"
                );
            }
        }
    }

    // Live queue and recovery depth, each query bounded.
    if let Some(pool) = state.api_pool.as_ref() {
        write_queue_metrics(&mut out, pool).await;
    }

    let _ = writeln!(
        out,
        "# HELP janusly_retention_failures_total Data retention table sweeps that failed, by table.\n\
         # TYPE janusly_retention_failures_total counter"
    );
    for (table, failures) in crate::retention::failures() {
        let _ = writeln!(
            out,
            "janusly_retention_failures_total{{table=\"{table}\"}} {failures}"
        );
    }
    let _ = writeln!(
        out,
        "# HELP janusly_retention_orgs_skipped Organizations with a failed or skipped table in the last retention pass.\n\
         # TYPE janusly_retention_orgs_skipped gauge\n\
         janusly_retention_orgs_skipped {}",
        crate::retention::orgs_skipped()
    );

    write_sweep_metrics(&mut out, &state.sweeps);
    metrics::render(&mut out);

    Response::builder()
        .status(StatusCode::OK)
        .header(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; version=0.0.4; charset=utf-8"),
        )
        .body(Body::from(out))
        .expect("metrics response")
}

/// Below the scrape timeout, so a slow database costs only these series.
const QUEUE_METRICS_LIMIT: std::time::Duration = std::time::Duration::from_secs(2);

async fn write_queue_metrics(out: &mut String, pool: &PgPool) {
    let limit = QUEUE_METRICS_LIMIT;
    let (health, depths, dead_letters) = tokio::join!(
        tokio::time::timeout(limit, system_ops::query_queue_health(pool)),
        tokio::time::timeout(limit, system_ops::count_open_run_nodes(pool)),
        tokio::time::timeout(limit, system_ops::count_dead_letters(pool)),
    );
    if let Ok(Ok(health)) = health {
        let _ = writeln!(
            out,
            "# HELP workflow_queue_waiting_jobs Eligible queued workflow nodes awaiting a worker.\n\
             # TYPE workflow_queue_waiting_jobs gauge\n\
             workflow_queue_waiting_jobs {}\n\
             # HELP workflow_queue_active_jobs Workflow nodes currently executing.\n\
             # TYPE workflow_queue_active_jobs gauge\n\
             workflow_queue_active_jobs {}",
            health.waiting, health.active
        );
    }
    if let Ok(Ok(rows)) = depths {
        let help = "# HELP janusly_queue_depth Open run-node rows by state.\n\
                    # TYPE janusly_queue_depth gauge";
        let _ = writeln!(out, "{help}");
        for (state, depth) in rows {
            let _ = writeln!(out, "janusly_queue_depth{{state=\"{state}\"}} {depth}");
        }
    }
    if let Ok(Ok(rows)) = dead_letters {
        let help = "# HELP janusly_dead_letters Production dead letters by status, across tenants.\n\
                    # TYPE janusly_dead_letters gauge";
        let _ = writeln!(out, "{help}");
        for (status, count) in rows {
            let status = prom_escape(&status);
            let _ = writeln!(out, "janusly_dead_letters{{status=\"{status}\"}} {count}");
        }
    }
}

/// Every known sweep reports its failures from the start. One that never
/// succeeded has no timestamp: the alert reads that absence.
fn write_sweep_metrics(out: &mut String, sweeps: &SweepHealthRegistry) {
    let snap = sweeps.snapshot();
    let status = |name: &str| snap.get(name).cloned().unwrap_or_default();
    let _ = writeln!(
        out,
        "# HELP janusly_sweep_runs_total Total supervised background sweep passes.\n\
         # TYPE janusly_sweep_runs_total counter"
    );
    for name in metrics::SWEEP_NAMES {
        let runs = status(name).runs;
        let _ = writeln!(out, "janusly_sweep_runs_total{{sweep=\"{name}\"}} {runs}");
    }
    let _ = writeln!(
        out,
        "# HELP janusly_sweep_failures_total Background-loop passes that completed with an error.\n\
         # TYPE janusly_sweep_failures_total counter"
    );
    for name in metrics::SWEEP_NAMES {
        let failures = status(name).failures;
        let _ = writeln!(
            out,
            "janusly_sweep_failures_total{{sweep=\"{name}\"}} {failures}"
        );
    }
    let _ = writeln!(
        out,
        "# HELP janusly_sweep_last_success_timestamp_seconds Unix time of the last background-loop pass that completed without error.\n\
         # TYPE janusly_sweep_last_success_timestamp_seconds gauge"
    );
    for name in metrics::SWEEP_NAMES {
        if let Some(at) = status(name).last_success_unix {
            let _ = writeln!(
                out,
                "janusly_sweep_last_success_timestamp_seconds{{sweep=\"{name}\"}} {at}"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_identity_rejects_dev_and_zero_placeholders_and_hashes_executable() {
        let id = BuildIdentity::from_env();
        assert_eq!(id.artifact_sha256.len(), 64);
        assert!(is_hex_len(&id.artifact_sha256, 64));

        let zeros = "0".repeat(40);
        let zero_id = BuildIdentity::from_parts(
            zeros.clone(),
            zeros,
            id.artifact_sha256.clone(),
            String::new(),
        );
        assert!(!zero_id.verified);

        let real_commit = "a".repeat(40);
        let real_tree = "b".repeat(40);
        let valid = BuildIdentity::from_parts(
            real_commit,
            real_tree,
            id.artifact_sha256.clone(),
            String::new(),
        );
        assert!(valid.verified);
    }
}
