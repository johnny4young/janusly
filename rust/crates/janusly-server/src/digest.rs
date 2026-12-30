//! The opt-in weekly digest: run totals and open failures of the last seven
//! days, mailed to the admins of each organization that asked for it.

use janusly_db::digest as db;
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use tokio::sync::watch;
use uuid::Uuid;

use crate::AppState;
use crate::exec_scope::ExecScope;
use crate::extended_tools::execute_extended_tool;
use crate::integration_tools::approval_refusal;

const SUBJECT: &str = "Janusly weekly digest";
/// More admins than this are reached by the next hourly passes.
const RECIPIENTS_PER_PASS: usize = 50;

/// One pass over every organization that is due. A failing organization does not
/// stop the next ones, and `stopping` ends the pass between two messages.
pub async fn send_due(state: &AppState, pool: &PgPool, stopping: &watch::Receiver<bool>) {
    let orgs = match db::list_opted_in_orgs(pool).await {
        Ok(orgs) => orgs,
        Err(err) => {
            tracing::error!(error = %err, "weekly digest opt-ins could not be read");
            return;
        }
    };
    for org_id in orgs {
        if *stopping.borrow() {
            return;
        }
        if let Err(problem) = send_org(state, pool, &org_id, stopping).await {
            tracing::warn!(org_id = %org_id, error = %problem, "weekly digest not finished");
        }
    }
}

async fn send_org(
    state: &AppState,
    pool: &PgPool,
    org_id: &str,
    stopping: &watch::Receiver<bool>,
) -> Result<(), String> {
    let lease = Uuid::new_v4().to_string();
    let claimed = db::claim_batch(pool, org_id, &lease).await;
    let Some(batch) = claimed.map_err(|err| format!("claim: {err}"))? else {
        return Ok(());
    };
    let data = tokio::try_join!(
        db::list_admin_emails(pool, org_id),
        db::digest_stats(pool, org_id)
    );
    let (admins, stats) = match data {
        Ok(data) => data,
        Err(err) => {
            retry_later(pool, org_id, &lease, "the digest data could not be read").await?;
            return Err(format!("read data: {err}"));
        }
    };
    let text = body(&stats);
    let missing = |taken: &[String]| -> Vec<&String> {
        admins.iter().filter(|to| !taken.contains(to)).collect()
    };
    if let Some(taken) = &batch.replaced {
        let undelivered = missing(taken).len();
        tracing::warn!(org_id, undelivered, "weekly digest closed unfinished");
    }
    let pending = missing(&batch.taken);
    let mut left = pending.len().saturating_sub(RECIPIENTS_PER_PASS);
    let mut cause = None;
    for to in pending.into_iter().take(RECIPIENTS_PER_PASS) {
        // The lease runs out and a later pass goes on from here.
        if *stopping.borrow() {
            return Ok(());
        }
        if let Some(refusal) = approval_refusal(pool, org_id, "email.send").await {
            let field = |key: &str| refusal.get(key).and_then(Value::as_str).unwrap_or("");
            cause.get_or_insert(format!("{}: {}", field("code"), field("error")));
            left += 1;
            continue;
        }
        // Taken before it is sent: a crash loses this message, never repeats it.
        let last_sent_at = db::take_recipient(pool, org_id, &lease, to)
            .await
            .map_err(|err| format!("take recipient: {err}"))?
            .ok_or("the lease was lost")?;
        let sent = send(state, pool, org_id, to, &text).await;
        if sent["ok"] == json!(true) {
            continue;
        }
        if certainly_not_sent(&sent) {
            db::return_recipient(pool, org_id, &lease, to, last_sent_at)
                .await
                .map_err(|err| format!("return recipient: {err}"))?;
            left += 1;
        } else {
            tracing::warn!(org_id, "weekly digest delivery unknown; not repeated");
        }
    }
    if left > 0 {
        let mut reason = format!("{left} recipient(s) pending");
        if let Some(cause) = cause {
            reason = format!("{reason}: {cause}");
        }
        retry_later(pool, org_id, &lease, &reason).await?;
        return Err(reason);
    }
    match db::complete_batch(pool, org_id, &lease).await {
        Ok(true) => Ok(()),
        Ok(false) => Err("the lease was lost".to_owned()),
        Err(err) => Err(format!("complete: {err}")),
    }
}

async fn retry_later(pool: &PgPool, org_id: &str, lease: &str, reason: &str) -> Result<(), String> {
    db::retry_batch_later(pool, org_id, lease, reason)
        .await
        .map(|_| ())
        .map_err(|err| format!("schedule a retry: {err}"))
}

async fn send(state: &AppState, pool: &PgPool, org_id: &str, to: &str, text: &str) -> Value {
    let input = Map::from_iter([
        ("to".to_owned(), json!(to)),
        ("subject".to_owned(), json!(SUBJECT)),
        ("text".to_owned(), json!(text)),
    ]);
    let scope = ExecScope::default();
    execute_extended_tool(
        Some(state),
        pool,
        org_id,
        "",
        "",
        "email.send",
        &input,
        false,
        &scope,
    )
    .await
}

/// Only a message that never left or a provider 4xx may be sent again.
fn certainly_not_sent(answer: &Value) -> bool {
    match answer["statusCode"].as_u64() {
        Some(status) => (400..500).contains(&status),
        None => answer["dispatched"] == json!(false),
    }
}

fn body(stats: &db::DigestStats) -> String {
    let db::DigestStats {
        succeeded,
        failed,
        open_dead_letters,
    } = stats;
    let total = succeeded + failed;
    let rate = (succeeded * 100).checked_div(total).unwrap_or(100);
    format!(
        "Janusly weekly digest\n\n\
         Last 7 days:\n\
         - Runs: {total} ({succeeded} succeeded, {failed} failed, {rate}% success)\n\
         - Open failures awaiting recovery: {open_dead_letters}\n\n\
         Open the Operations page for details. You receive this because your organization enabled \
         the weekly digest (setting digest.weeklyEnabled).\n"
    )
}
