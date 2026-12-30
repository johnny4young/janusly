//! The weekly digest: opt-ins, one leased batch per organization, and its data.

use std::time::Duration;

use chrono::{DateTime, Utc};
use sqlx::PgPool;

/// Oldest attempt first, so a pass out of time does not always skip the same ones.
pub async fn list_opted_in_orgs(pool: &PgPool) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT c.org_id FROM org_configs c \
         LEFT JOIN org_digest_state s ON s.org_id = c.org_id \
         WHERE c.key = 'digest.weeklyEnabled' AND c.value_json = 'true'::jsonb \
         ORDER BY s.updated_at NULLS FIRST, c.org_id",
    )
    .fetch_all(pool)
    .await
}

/// Prefix of a recipient in `delivered_recipients` until the provider confirms.
pub const UNCONFIRMED: &str = "unconfirmed ";

#[derive(Debug, sqlx::FromRow)]
pub struct ClaimedBatch {
    /// Oldest first, with or without the `UNCONFIRMED` prefix.
    pub taken: Vec<String>,
    /// What the unfinished batch of last week had taken.
    pub replaced: Option<Vec<String>>,
    pub attempts: i32,
}

/// `None` means that the organization is not due, off, or held by another process.
pub async fn claim_batch(
    pool: &PgPool,
    org_id: &str,
    lease_token: &str,
) -> Result<Option<ClaimedBatch>, sqlx::Error> {
    sqlx::query_as(
        "INSERT INTO org_digest_state AS s \
           (org_id, batch_started_at, lease_token, lease_expires_at, attempts) \
         SELECT org_id, now(), $2, now() + interval '5 minutes', 1 FROM org_configs \
         WHERE org_id = $1 AND key = 'digest.weeklyEnabled' AND value_json = 'true'::jsonb \
         ON CONFLICT (org_id) DO UPDATE SET \
           batch_started_at = COALESCE(s.batch_started_at, now()), \
           delivered_recipients = CASE WHEN s.last_sent_at <= now() - interval '167 hours' \
                                       THEN '{}'::text[] ELSE s.delivered_recipients END, \
           attempts = s.attempts + 1, \
           lease_token = excluded.lease_token, \
           lease_expires_at = excluded.lease_expires_at, \
           last_error = NULL, updated_at = now() \
         WHERE s.next_attempt_at <= now() \
           AND (s.lease_expires_at IS NULL OR s.lease_expires_at <= now()) \
         RETURNING delivered_recipients AS taken, \
                   CASE WHEN old.delivered_recipients <> delivered_recipients \
                        THEN old.delivered_recipients END AS replaced, \
                   attempts",
    )
    .bind(org_id)
    .bind(lease_token)
    .fetch_optional(pool)
    .await
}

/// Returns the earlier `last_sent_at`, which `return_recipient` puts back, or
/// `None` when the lease is lost, the recipient is taken or the digest is off.
pub async fn take_recipient(
    pool: &PgPool,
    org_id: &str,
    lease_token: &str,
    recipient: &str,
) -> Result<Option<Option<DateTime<Utc>>>, sqlx::Error> {
    sqlx::query_scalar(
        "UPDATE org_digest_state \
         SET delivered_recipients = array_append(delivered_recipients, $4 || $3), last_sent_at = now(), \
             lease_expires_at = now() + interval '5 minutes', updated_at = now() \
         WHERE org_id = $1 AND lease_token = $2 \
           AND NOT delivered_recipients && ARRAY[$3, $4 || $3] \
           AND EXISTS (SELECT 1 FROM org_configs c WHERE c.org_id = $1 \
                       AND c.key = 'digest.weeklyEnabled' AND c.value_json = 'true'::jsonb) \
         RETURNING old.last_sent_at",
    )
    .bind(org_id)
    .bind(lease_token)
    .bind(recipient)
    .bind(UNCONFIRMED)
    .fetch_optional(pool)
    .await
}

pub async fn confirm_recipient(
    pool: &PgPool,
    org_id: &str,
    lease_token: &str,
    recipient: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query(
        "UPDATE org_digest_state \
         SET delivered_recipients = array_replace(delivered_recipients, $4 || $3, $3), \
             updated_at = now() \
         WHERE org_id = $1 AND lease_token = $2",
    )
    .bind(org_id)
    .bind(lease_token)
    .bind(recipient)
    .bind(UNCONFIRMED)
    .execute(pool)
    .await
    .map(|done| done.rows_affected() == 1)
}

/// Only for a message that was certainly not accepted.
pub async fn return_recipient(
    pool: &PgPool,
    org_id: &str,
    lease_token: &str,
    recipient: &str,
    last_sent_at: Option<DateTime<Utc>>,
) -> Result<bool, sqlx::Error> {
    sqlx::query(
        "UPDATE org_digest_state \
         SET delivered_recipients = array_remove(delivered_recipients, $5 || $3), \
             last_sent_at = $4, updated_at = now() \
         WHERE org_id = $1 AND lease_token = $2",
    )
    .bind(org_id)
    .bind(lease_token)
    .bind(recipient)
    .bind(last_sent_at)
    .bind(UNCONFIRMED)
    .execute(pool)
    .await
    .map(|done| done.rows_affected() == 1)
}

pub async fn retry_batch_later(
    pool: &PgPool,
    org_id: &str,
    lease_token: &str,
    reason: &str,
    wait: Duration,
) -> Result<bool, sqlx::Error> {
    sqlx::query(
        "UPDATE org_digest_state \
         SET lease_token = NULL, lease_expires_at = NULL, \
             next_attempt_at = now() + make_interval(secs => $4), last_error = $3, updated_at = now() \
         WHERE org_id = $1 AND lease_token = $2",
    )
    .bind(org_id)
    .bind(lease_token)
    .bind(reason)
    .bind(wait.as_secs_f64())
    .execute(pool)
    .await
    .map(|done| done.rows_affected() == 1)
}

/// Returns the new `last_error`; the outer `None` means that the lease was lost.
pub async fn complete_batch(
    pool: &PgPool,
    org_id: &str,
    lease_token: &str,
) -> Result<Option<Option<String>>, sqlx::Error> {
    sqlx::query_scalar(
        "UPDATE org_digest_state \
         SET batch_started_at = NULL, delivered_recipients = '{}'::text[], \
             lease_token = NULL, lease_expires_at = NULL, attempts = 0, \
             next_attempt_at = last_sent_at + interval '167 hours', updated_at = now(), \
             last_error = (SELECT count(*) || ' recipient(s) with an unknown delivery' \
                           FROM unnest(delivered_recipients) AS taken \
                           WHERE starts_with(taken, $3) HAVING count(*) > 0) \
         WHERE org_id = $1 AND lease_token = $2 \
         RETURNING last_error",
    )
    .bind(org_id)
    .bind(lease_token)
    .bind(UNCONFIRMED)
    .fetch_optional(pool)
    .await
}

/// Members with the admin role or a custom role that inherits it, when their
/// email is an address at all.
pub async fn list_admin_emails(pool: &PgPool, org_id: &str) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT DISTINCT m.email FROM org_members m \
         LEFT JOIN org_roles r ON r.org_id = m.org_id AND r.name = m.role \
         WHERE m.org_id = $1 AND (m.role = 'admin' OR r.inherits_from = 'admin') \
           AND m.email LIKE '%@%' \
         ORDER BY 1",
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

#[derive(Debug, sqlx::FromRow)]
pub struct DigestStats {
    pub succeeded: i64,
    pub failed: i64,
    pub cancelled: i64,
    pub open_dead_letters: i64,
}

/// Finished runs of the last seven days, without replays and tests like the
/// recovery dashboard, and failures that are still open.
pub async fn digest_stats(pool: &PgPool, org_id: &str) -> Result<DigestStats, sqlx::Error> {
    sqlx::query_as(
        "SELECT count(*) FILTER (WHERE status = 'succeeded') AS succeeded, \
                count(*) FILTER (WHERE status = 'failed') AS failed, \
                count(*) FILTER (WHERE status = 'cancelled') AS cancelled, \
                (SELECT count(*) FROM dead_letters WHERE org_id = $1 AND replay_mode IS NULL \
                   AND status = 'open') AS open_dead_letters \
         FROM runs WHERE org_id = $1 AND replay_mode IS NULL \
           AND created_at >= now() - interval '7 days'",
    )
    .bind(org_id)
    .fetch_one(pool)
    .await
}
