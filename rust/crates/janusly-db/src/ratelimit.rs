use chrono::{DateTime, Utc};
use sqlx::PgPool;

pub async fn bump_rate_window(
    pool: &PgPool,
    name: &str,
    key: &str,
    window_start: DateTime<Utc>,
    expires_at: DateTime<Utc>,
) -> Result<i32, sqlx::Error> {
    sqlx::query_scalar::<_, i32>(
        r#"
        INSERT INTO rate_limit_windows (name, key, window_start, count, expires_at)
        VALUES ($1, $2, $3, 1, $4)
        ON CONFLICT (name, key, window_start)
        DO UPDATE SET count = rate_limit_windows.count + 1
        RETURNING count
        "#,
    )
    .bind(name)
    .bind(key)
    .bind(window_start)
    .bind(expires_at)
    .fetch_one(pool)
    .await
}

pub async fn count_degraded_audit_today(
    pool: &PgPool,
    org_id: &str,
    today_date: &str,
    bucket: &str,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar::<_, i64>(
        r#"
        SELECT count(*)
        FROM audit_logs
        WHERE org_id = $1 AND action = 'rate_limit.degraded'
          AND created_at >= $2::date
          AND metadata @> jsonb_build_object('bucket', $3::text)
        "#,
    )
    .bind(org_id)
    .bind(today_date)
    .bind(bucket)
    .fetch_one(pool)
    .await
}
