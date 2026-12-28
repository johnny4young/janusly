use serde_json::value::RawValue;
use sqlx::types::Json;
use sqlx::{FromRow, PgPool};

#[derive(Debug, Clone, FromRow)]
pub struct RunUsageEventRow {
    pub metric: String,
    pub quantity: i32,
    pub metadata: Option<Json<Box<RawValue>>>,
}

pub async fn list_run_usage_slice(
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
    limit: i32,
) -> Result<Vec<RunUsageEventRow>, sqlx::Error> {
    sqlx::query_as::<_, RunUsageEventRow>(
        r#"
        SELECT metric, quantity, metadata
        FROM usage_events
        WHERE org_id = $1 AND run_id = $2
        ORDER BY created_at DESC NULLS LAST, id DESC NULLS LAST
        LIMIT $3
        "#,
    )
    .bind(org_id)
    .bind(run_id)
    .bind(limit)
    .fetch_all(pool)
    .await
}
