use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use janusly_core::wire::format_millis_utc;
use janusly_db::credentials::{insert_audit_log_row, NewAuditLog};
use janusly_db::ratelimit as db_rl;
use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

pub const SYSTEM_ORG_ID: &str = "system";
const DEGRADATION_AUDIT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy)]
pub struct RateLimitOptions<'a> {
    pub name: &'a str,
    pub max: i32,
    pub window: Duration,
}

#[derive(Debug, Clone)]
pub struct LimitError {
    pub bucket: String,
    pub retry_after_sec: u64,
}

impl std::fmt::Display for LimitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Rate limit exceeded for {}. Retry in {}s.",
            self.bucket, self.retry_after_sec
        )
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicBucket {
    pub bucket: String,
    pub error_count: usize,
    pub first_observed_at: String,
    pub last_observed_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicHealth {
    pub healthy: bool,
    pub degraded_buckets: Vec<PublicBucket>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AdminBucket {
    pub bucket: String,
    pub error_count: usize,
    pub first_observed_at: String,
    pub last_observed_at: String,
    pub last_error: String,
    pub last_observed_key: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AdminHealth {
    pub healthy: bool,
    pub degraded_buckets: Vec<AdminBucket>,
}

struct BucketState {
    bucket: String,
    error_count: usize,
    first_observed_at: String,
    last_observed_at: String,
    last_error: String,
    last_observed_key: String,
    last_audited_day: String,
}

#[derive(Clone)]
pub struct RateLimitTracker {
    pool: PgPool,
    state: Arc<Mutex<HashMap<String, BucketState>>>,
}

impl RateLimitTracker {
    pub fn new(pool: PgPool) -> Self {
        Self {
            pool,
            state: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub async fn record_error(&self, bucket: &str, key: &str, cause: &str) {
        let now = Utc::now();
        let now_iso = format_millis_utc(now);
        let today = now.format("%Y-%m-%d").to_string();

        let (should_audit, first_observed_at) = {
            let mut guard = self.state.lock().expect("rate limit tracker lock");
            let entry = guard
                .entry(bucket.to_owned())
                .or_insert_with(|| BucketState {
                    bucket: bucket.to_owned(),
                    error_count: 0,
                    first_observed_at: now_iso.clone(),
                    last_observed_at: now_iso.clone(),
                    last_error: String::new(),
                    last_observed_key: String::new(),
                    last_audited_day: String::new(),
                });
            entry.error_count += 1;
            entry.last_observed_at = now_iso;
            entry.last_error = cause.to_owned();
            entry.last_observed_key = key.to_owned();
            let audit = entry.last_audited_day != today;
            if audit {
                entry.last_audited_day = today.clone();
            }
            (audit, entry.first_observed_at.clone())
        };

        if !should_audit {
            return;
        }

        let pool = self.pool.clone();
        let bucket = bucket.to_owned();
        let key = key.to_owned();
        let cause = cause.to_owned();
        let _ = tokio::time::timeout(DEGRADATION_AUDIT_TIMEOUT, async move {
            let existing = db_rl::count_degraded_audit_today(&pool, SYSTEM_ORG_ID, &today, &bucket)
                .await
                .unwrap_or(1);
            if existing > 0 {
                return;
            }
            let metadata = serde_json::json!({
                "bucket": bucket,
                "firstObservedAt": first_observed_at,
                "lastObservedKey": key,
                "lastError": cause,
            });
            let audit_id = Uuid::new_v4().to_string();
            let _ = insert_audit_log_row(
                &pool,
                NewAuditLog {
                    id: &audit_id,
                    org_id: SYSTEM_ORG_ID,
                    user_id: None,
                    action: "rate_limit.degraded",
                    target_type: Some("rate_limit_bucket"),
                    target_id: Some(&bucket),
                    metadata: &metadata,
                },
            )
            .await;
        })
        .await;
    }

    pub async fn record_recovery(&self, bucket: &str) {
        let removed = {
            let mut guard = self.state.lock().expect("rate limit tracker lock");
            guard.remove(bucket)
        };
        let Some(entry) = removed else {
            return;
        };

        let pool = self.pool.clone();
        let bucket = bucket.to_owned();
        let _ = tokio::time::timeout(DEGRADATION_AUDIT_TIMEOUT, async move {
            let metadata = serde_json::json!({
                "bucket": bucket,
                "firstObservedAt": entry.first_observed_at,
                "lastObservedAt": entry.last_observed_at,
                "errorCount": entry.error_count,
            });
            let audit_id = Uuid::new_v4().to_string();
            let _ = insert_audit_log_row(
                &pool,
                NewAuditLog {
                    id: &audit_id,
                    org_id: SYSTEM_ORG_ID,
                    user_id: None,
                    action: "rate_limit.recovered",
                    target_type: Some("rate_limit_bucket"),
                    target_id: Some(&bucket),
                    metadata: &metadata,
                },
            )
            .await;
        })
        .await;
    }

    pub fn public(&self) -> PublicHealth {
        let guard = self.state.lock().expect("rate limit tracker lock");
        let mut by_category: HashMap<String, PublicBucket> = HashMap::new();
        for entry in guard.values() {
            let category = match entry.bucket.find('.') {
                Some(idx) if idx > 0 => &entry.bucket[..idx],
                _ => &entry.bucket,
            };
            by_category
                .entry(category.to_owned())
                .and_modify(|b| {
                    b.error_count += entry.error_count;
                    if entry.first_observed_at < b.first_observed_at {
                        b.first_observed_at = entry.first_observed_at.clone();
                    }
                    if entry.last_observed_at > b.last_observed_at {
                        b.last_observed_at = entry.last_observed_at.clone();
                    }
                })
                .or_insert_with(|| PublicBucket {
                    bucket: category.to_owned(),
                    error_count: entry.error_count,
                    first_observed_at: entry.first_observed_at.clone(),
                    last_observed_at: entry.last_observed_at.clone(),
                });
        }
        let mut buckets: Vec<PublicBucket> = by_category.into_values().collect();
        buckets.sort_by(|a, b| a.bucket.cmp(&b.bucket));
        PublicHealth {
            healthy: buckets.is_empty(),
            degraded_buckets: buckets,
        }
    }

    pub fn admin(&self) -> AdminHealth {
        let guard = self.state.lock().expect("rate limit tracker lock");
        let buckets: Vec<AdminBucket> = guard
            .values()
            .map(|entry| AdminBucket {
                bucket: entry.bucket.clone(),
                error_count: entry.error_count,
                first_observed_at: entry.first_observed_at.clone(),
                last_observed_at: entry.last_observed_at.clone(),
                last_error: entry.last_error.clone(),
                last_observed_key: entry.last_observed_key.clone(),
            })
            .collect();
        AdminHealth {
            healthy: buckets.is_empty(),
            degraded_buckets: buckets,
        }
    }
}

#[derive(Clone)]
pub struct RateLimiter {
    pool: PgPool,
    tracker: RateLimitTracker,
}

impl RateLimiter {
    pub fn new(pool: PgPool) -> Self {
        let tracker = RateLimitTracker::new(pool.clone());
        Self { pool, tracker }
    }

    pub fn tracker(&self) -> &RateLimitTracker {
        &self.tracker
    }

    /// Fixed-window PostgreSQL rate limiter. Always fails OPEN on database errors.
    pub async fn enforce(&self, key: &str, opts: RateLimitOptions<'_>) -> Result<(), LimitError> {
        let now = Utc::now();
        let (window_start, expires_at) = truncate_window(now, opts.window);
        match db_rl::bump_rate_window(&self.pool, opts.name, key, window_start, expires_at).await {
            Ok(count) => {
                self.tracker.record_recovery(opts.name).await;
                if count > opts.max {
                    let rem_secs = (expires_at - now).num_seconds().max(0) as u64 + 1;
                    return Err(LimitError {
                        bucket: opts.name.to_owned(),
                        retry_after_sec: rem_secs.max(1),
                    });
                }
                Ok(())
            }
            Err(err) => {
                let msg = err.to_string();
                self.tracker.record_error(opts.name, key, &msg).await;
                tracing::warn!(bucket = opts.name, error = %msg, "[rate-limit] postgres error, failing open");
                Ok(())
            }
        }
    }
}

fn truncate_window(now: DateTime<Utc>, window: Duration) -> (DateTime<Utc>, DateTime<Utc>) {
    let win_secs = window.as_secs().max(1) as i64;
    let epoch = now.timestamp();
    let start_epoch = epoch - epoch.rem_euclid(win_secs);
    let start = DateTime::from_timestamp(start_epoch, 0).unwrap_or(now);
    let end = start + chrono::Duration::seconds(win_secs);
    (start, end)
}
