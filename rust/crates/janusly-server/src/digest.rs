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
use crate::routes::recovery::success_rate;

const SUBJECT: &str = "Janusly weekly digest";
/// More admins than this are reached by the next hourly passes.
const RECIPIENTS_PER_PASS: usize = 50;
/// How often the loop makes a pass.
pub const PASS_EVERY: Duration = Duration::from_secs(60 * 60);
/// Shorter than `PASS_EVERY`, so the next pass always retries.
const RETRY_AFTER: Duration = Duration::from_secs(PASS_EVERY.as_secs() / 2);
/// Somebody has to repair the account, and every try uses the email limit.
const ACCOUNT_RETRY_AFTER: Duration =
    Duration::from_secs(PASS_EVERY.as_secs() * 6 - RETRY_AFTER.as_secs());
/// So many in a row mean that the provider refuses the sender, not the recipient.
const REFUSALS_IN_A_ROW: usize = 3;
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
            let reason = "the digest data could not be read";
            retry_later(pool, org_id, &lease, reason, RETRY_AFTER).await?;
            return Err(format!("read data: {err}"));
        }
    };
    let text = body(&stats);
    let missing = |taken: &[String]| -> Vec<&String> {
        let taken: Vec<_> = taken
            .iter()
            .map(|to| to.strip_prefix(db::UNCONFIRMED).unwrap_or(to))
            .collect();
        admins
            .iter()
            .filter(|to| !taken.contains(&to.as_str()))
            .collect()
    };
    if let Some(taken) = &batch.replaced {
        let undelivered = missing(taken).len();
        tracing::warn!(org_id, undelivered, "weekly digest closed unfinished");
    }
    let mut pending = missing(&batch.taken);
    let mut left = pending.len();
    let mut reached = batch.taken.len();
    let mut unknown_in_a_row = batch
        .taken
        .iter()
        .rev()
        .take_while(|to| to.starts_with(db::UNCONFIRMED))
        .count();
    pending.rotate_left(first_recipient(batch.attempts, left));
    let mut refused_in_a_row = 0;
    let mut cause = None;
    let mut wait = RETRY_AFTER;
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
        match outcome(&sent) {
            Outcome::Sent => {
                left -= 1;
                reached += 1;
                unknown_in_a_row = 0;
                refused_in_a_row = 0;
                db::confirm_recipient(pool, org_id, &lease, to)
                    .await
                    .map_err(|err| format!("confirm recipient: {err}"))?;
            }
            // The next message would probably be lost too.
            Outcome::Unknown => {
                left -= 1;
                reached += 1;
                cause = Some("a delivery is unknown".to_owned());
                wait = wait_after_unknown(unknown_in_a_row);
                break;
            }
            unsent => {
                db::return_recipient(pool, org_id, &lease, to, last_sent_at)
                    .await
                    .map_err(|err| format!("return recipient: {err}"))?;
                match unsent {
                    Outcome::Held => break,
                    Outcome::AccountRefused => {
                        cause = Some("the mail provider refused the account".to_owned());
                        wait = ACCOUNT_RETRY_AFTER;
                        break;
                    }
                    // The provider answers, so an earlier outage is over.
                    _ => {
                        unknown_in_a_row = 0;
                        refused_in_a_row += 1;
                        if refused_in_a_row == REFUSALS_IN_A_ROW {
                            cause = Some(format!("{REFUSALS_IN_A_ROW} refusals in a row"));
                            break;
                        }
                    }
                }
            }
        }
    }
    if left > 0 || reached == 0 {
        let mut reason = format!("{left} recipient(s) pending");
        if let Some(cause) = cause {
            reason = format!("{reason}: {cause}");
        }
        retry_later(pool, org_id, &lease, &reason, wait).await?;
        return Err(reason);
    }
    match db::complete_batch(pool, org_id, &lease).await {
        Ok(Some(unknown)) => unknown.map_or(Ok(()), Err),
        Ok(None) => Err("the lease was lost".to_owned()),
        Err(err) => Err(format!("complete: {err}")),
    }
}

/// Consecutive passes try consecutive groups of `REFUSALS_IN_A_ROW`. Where the
/// groups divide `pending` evenly, each round moves by one, because a pass that is
/// cut short tries only the start of its group.
fn first_recipient(attempts: i32, pending: usize) -> usize {
    let skipped = (attempts.max(1) as usize - 1) * REFUSALS_IN_A_ROW;
    let pending = pending.max(1);
    let rounds = match pending % REFUSALS_IN_A_ROW {
        0 => skipped / pending,
        _ => 0,
    };
    (skipped + rounds) % pending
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

/// Retries after 2, 4, 8 and then every 16 passes, because each one may lose a
/// recipient while the provider is down.
fn wait_after_unknown(earlier_in_a_row: usize) -> Duration {
    PASS_EVERY * (2 << earlier_in_a_row.min(3)) - RETRY_AFTER
}

async fn retry_later(
    pool: &PgPool,
    org_id: &str,
    lease: &str,
    reason: &str,
    wait: Duration,
) -> Result<(), String> {
    db::retry_batch_later(pool, org_id, lease, reason, wait)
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
    /// The provider does not want this message; others may pass.
    Refused,
    /// The provider wants no message at all: a revoked key or an unpaid account.
    AccountRefused,
    /// Nothing can be sent for now: no mailer, no connection or a used-up limit.
    Held,
}

fn outcome(answer: &Value) -> Outcome {
    if answer["ok"] == json!(true) {
        return Outcome::Sent;
    }
    match answer["statusCode"].as_u64() {
        Some(401 | 402) => Outcome::AccountRefused,
        Some(408 | 429) => Outcome::Held,
        // Resend's default sender gets a 403 for everybody but the account owner.
        Some(400..500) => Outcome::Refused,
        None if answer["dispatched"] == json!(false) => Outcome::Held,
        _ => Outcome::Unknown,
    }
}

fn body(stats: &db::DigestStats) -> String {
    let db::DigestStats {
        succeeded,
        failed,
        cancelled,
        open_dead_letters,
    } = *stats;
    let runs = match success_rate(succeeded, failed, cancelled) {
        Some(rate) => format!(
            "{} ({succeeded} succeeded, {failed} failed, {cancelled} cancelled, {rate:.1}% success)",
            succeeded + failed + cancelled
        ),
        None => "none finished".to_owned(),
    };
    format!(
        "Janusly weekly digest\n\n\
         Last 7 days:\n\
         - Runs: {runs}\n\
         - Open failures awaiting recovery: {open_dead_letters}\n\n\
         Open the Operations page for details. You receive this because your organization enabled \
         the weekly digest (setting digest.weeklyEnabled).\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every mix of good and refused admins, with 1 to 3 messages a pass or no limit.
    #[test]
    fn no_admin_is_skipped_for_good_while_the_list_shrinks() {
        for len in 1..=9_usize {
            for good in 0..1_u32 << len {
                for (limit, first_pass) in [(1, 1), (2, 1), (3, 1), (usize::MAX, 1), (1, 8)] {
                    let mut pending: Vec<usize> = (0..len).collect();
                    for attempts in (first_pass..).take(len * len + len) {
                        let first = first_recipient(attempts, pending.len());
                        pending.rotate_left(first);
                        let mut refused = 0;
                        let mut tried = 0;
                        pending.retain(|admin| {
                            if tried == limit || refused == REFUSALS_IN_A_ROW {
                                return true;
                            }
                            tried += 1;
                            let accepted = good >> admin & 1 == 1;
                            refused = if accepted { 0 } else { refused + 1 };
                            !accepted
                        });
                        pending.sort();
                    }
                    let missed = pending.iter().any(|admin| good >> admin & 1 == 1);
                    assert!(!missed, "{len} admins, good {good:b}, limit {limit}");
                }
            }
        }
    }

    #[test]
    fn an_answer_says_whether_to_repeat_go_on_or_stop() {
        let name = |answer: Value| match outcome(&answer) {
            Outcome::Sent => "sent",
            Outcome::Unknown => "unknown",
            Outcome::Refused => "refused",
            Outcome::AccountRefused => "account",
            Outcome::Held => "held",
        };
        for (status, expected) in [
            (302, "unknown"),
            (400, "refused"),
            (401, "account"),
            (402, "account"),
            (403, "refused"),
            (404, "refused"),
            (408, "held"),
            (422, "refused"),
            (429, "held"),
            (500, "unknown"),
            (503, "unknown"),
        ] {
            let answer = json!({ "ok": false, "dispatched": true, "statusCode": status });
            assert_eq!(name(answer), expected, "{status}");
        }
        assert_eq!(name(json!({ "ok": true, "dispatched": true })), "sent");
        assert_eq!(name(json!({ "ok": false, "dispatched": true })), "unknown");
        assert_eq!(name(json!({ "ok": false, "dispatched": false })), "held");
    }
}
