//! The opt-in weekly digest: run totals and open failures of the last seven
//! days, mailed to the admins of each organization that asked for it.

use std::time::Duration;

use janusly_db::digest as db;
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use tokio::sync::watch;
use tokio::time::Instant;
use uuid::Uuid;

use crate::AppState;
use crate::exec_scope::ExecScope;
use crate::extended_tools::{EMAIL_RATE_LIMIT, execute_extended_tool};
use crate::integration_tools::{approval_refusal, resolve_family_rate_limit};
use crate::ratelimit::{LimitError, RateLimitOptions};

const SUBJECT: &str = "Janusly weekly digest";
/// More admins than this are reached by the next hourly passes.
const RECIPIENTS_PER_PASS: usize = 50;
/// What one pass may take; the next one goes on from there.
pub const PASS_LIMIT: Duration = Duration::from_secs(10 * 60);

/// When a pass has to end: checked between two messages.
struct Deadline<'a> {
    stopping: &'a watch::Receiver<bool>,
    at: Instant,
}

impl Deadline<'_> {
    fn reached(&self) -> bool {
        *self.stopping.borrow() || Instant::now() >= self.at
    }
}

/// One pass over every organization that is due. A failing organization does not
/// stop the next ones; only a failed read of the opt-ins fails the pass.
pub async fn send_due(
    state: &AppState,
    pool: &PgPool,
    stopping: &watch::Receiver<bool>,
    limit: Duration,
) -> Result<(), String> {
    let at = Instant::now() + limit;
    let deadline = Deadline { stopping, at };
    let orgs = db::list_opted_in_orgs(pool)
        .await
        .map_err(|err| format!("read digest opt-ins: {err}"))?;
    for org_id in orgs {
        if deadline.reached() {
            break;
        }
        if let Err(problem) = send_org(state, pool, &org_id, &deadline).await {
            tracing::warn!(org_id = %org_id, error = %problem, "weekly digest not finished");
        }
    }
    Ok(())
}

async fn send_org(
    state: &AppState,
    pool: &PgPool,
    org_id: &str,
    deadline: &Deadline<'_>,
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
    let mut pending = missing(&batch.taken);
    let mut left = pending.len();
    // Each retry starts one further on, or refused addresses could use up every pass.
    let first = batch.attempts.max(1) as usize - 1;
    pending.rotate_left(first % left.max(1));
    let mut cause = None;
    for to in pending.into_iter().take(RECIPIENTS_PER_PASS) {
        // The lease runs out and a later pass goes on from here.
        if deadline.reached() {
            return Ok(());
        }
        if let Some(refusal) = approval_refusal(pool, org_id, "email.send").await {
            let field = |key: &str| refusal.get(key).and_then(Value::as_str).unwrap_or("");
            cause = Some(format!("{}: {}", field("code"), field("error")));
            break;
        }
        if let Err(refusal) = spend_digest_share(state, pool, org_id).await {
            cause = Some(refusal.to_string());
            break;
        }
        // Taken before it is sent: a crash loses this message, never repeats it.
        let last_sent_at = db::take_recipient(pool, org_id, &lease, to)
            .await
            .map_err(|err| format!("take recipient: {err}"))?
            .ok_or("the lease was lost or the digest was turned off")?;
        let sent = send(state, pool, org_id, to, &text).await;
        let outcome = outcome(&sent);
        if matches!(outcome, Outcome::Refused | Outcome::Held) {
            db::return_recipient(pool, org_id, &lease, to, last_sent_at)
                .await
                .map_err(|err| format!("return recipient: {err}"))?;
        }
        match outcome {
            Outcome::Sent => left -= 1,
            Outcome::Unknown => {
                left -= 1;
                tracing::warn!(org_id, "weekly digest delivery unknown; not repeated");
            }
            Outcome::Refused => {}
            Outcome::Held => break,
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

/// Digests may use half of the organization's email limit per minute, so its
/// workflows keep the rest. `email.send` still counts every message in full.
async fn spend_digest_share(
    state: &AppState,
    pool: &PgPool,
    org_id: &str,
) -> Result<(), LimitError> {
    let Some(limiter) = state.limiter.as_ref() else {
        return Ok(());
    };
    let limit = resolve_family_rate_limit(pool, org_id, "email", EMAIL_RATE_LIMIT).await;
    let options = RateLimitOptions {
        name: "email.digest",
        max: (limit / 2).max(1),
        window: Duration::from_secs(60),
    };
    limiter.enforce(org_id, options).await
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

enum Outcome {
    Sent,
    /// The provider may have accepted it.
    Unknown,
    /// The provider does not want this message.
    Refused,
    /// Nothing can be sent for now: no mailer, no connection or a used-up limit.
    Held,
}

fn outcome(answer: &Value) -> Outcome {
    if answer["ok"] == json!(true) {
        return Outcome::Sent;
    }
    match answer["statusCode"].as_u64() {
        Some(429) => Outcome::Held,
        Some(400..500) => Outcome::Refused,
        None if answer["dispatched"] == json!(false) => Outcome::Held,
        _ => Outcome::Unknown,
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
