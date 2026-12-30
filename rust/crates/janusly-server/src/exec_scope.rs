//! What one node execution leaves behind, even when its future is dropped.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use chrono::{DateTime, Utc};
use janusly_core::dag_exec::{MIN_REDACTED_LENGTH, TextLimit, redact_then_cut, redact_values};
use janusly_db::run_lifecycle::NewRunEventRow;
use serde_json::{Map, Value};
use sqlx::PgPool;

use crate::dag_engine::insert_single_event_best_effort;

#[derive(Default)]
pub struct ExecScope {
    /// Writes that may have reached a provider. A count, because one call of a
    /// loop can learn that it never left while another is still on its way.
    writes: AtomicUsize,
    /// Stored when the first write is about to leave.
    write_event: Mutex<Option<(PgPool, NewRunEventRow)>>,
    secrets: Mutex<Vec<String>>,
    approved: OnceLock<ApprovedCredentials>,
}

/// The id and `updated_at` of each credential an approved call named, `None`
/// for one that did not exist.
pub type ApprovedCredentials = HashMap<String, Option<(String, DateTime<Utc>)>>;

impl ExecScope {
    fn lock(&self) -> MutexGuard<'_, Vec<String>> {
        self.secrets.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Marks the one write a step holds, so the run map can say whether it is
    /// spent. Agents record their own, and a loop holds none.
    pub fn record_first_write(&self, pool: &PgPool, event: NewRunEventRow) {
        *self.write_event() = Some((pool.clone(), event));
    }

    fn write_event(&self) -> MutexGuard<'_, Option<(PgPool, NewRunEventRow)>> {
        self.write_event
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Call it after the last check and before the write leaves: the future may
    /// be dropped at any await.
    pub async fn begin_write(&self) {
        self.writes.fetch_add(1, Ordering::AcqRel);
        let event = self.write_event().take();
        if let Some((pool, event)) = event
            && let Err(err) = insert_single_event_best_effort(&pool, &event).await
        {
            tracing::warn!(run_id = %event.run_id, node_id = ?event.node_id, error = %err, "write attempt event not recorded");
        }
    }

    /// Takes back one `begin_write` whose request provably never left.
    pub fn withdraw_write(&self) {
        self.writes.fetch_sub(1, Ordering::AcqRel);
    }

    /// An external write may have happened, so the node must not be retried.
    pub fn may_have_written(&self) -> bool {
        self.writes.load(Ordering::Acquire) > 0
    }

    /// Binds the rest of this execution to the revisions the approval covered.
    pub fn pin_credentials(&self, approved: ApprovedCredentials) {
        let _ = self.approved.set(approved);
    }

    /// Why this execution may not use a credential, if it may not.
    pub fn credential_problem(
        &self,
        name: &str,
        id: &str,
        updated_at: DateTime<Utc>,
        expires_at: Option<DateTime<Utc>>,
    ) -> Option<String> {
        if let Some(approved) = self.approved.get() {
            let same = matches!(approved.get(name), Some(Some((pinned, at))) if pinned == id && *at == updated_at);
            if !same {
                return Some(format!("credential changed after approval: {name}"));
            }
        }
        expires_at
            .is_some_and(|at| at <= Utc::now())
            .then(|| format!("credential expired: {name}"))
    }

    /// Every resolver calls this before it hands a secret out. A provider may
    /// echo the value without its scheme.
    pub fn register_secret(&self, secret: &str) {
        let secret = secret.trim();
        let mut parts = vec![secret.to_owned()];
        if let Some((scheme, token)) = secret.split_once(' ')
            && scheme.eq_ignore_ascii_case("bearer")
        {
            parts.push(token.trim().to_owned());
        }
        let mut secrets = self.lock();
        for part in parts {
            if part.len() >= MIN_REDACTED_LENGTH && !secrets.contains(&part) {
                secrets.push(part);
            }
        }
    }

    pub fn secrets(&self) -> Vec<String> {
        self.lock().clone()
    }

    pub fn redact(&self, value: &Value) -> Value {
        redact_values(value, &self.lock())
    }

    pub fn redact_map(&self, map: Map<String, Value>) -> Map<String, Value> {
        match self.redact(&Value::Object(map)) {
            Value::Object(map) => map,
            _ => Map::new(),
        }
    }

    /// Masks the secrets of this execution, then shortens the text. Pass
    /// `cut_off` when the text itself is the start of something longer.
    pub fn redact_then_cut(
        &self,
        text: &str,
        cut_off: bool,
        scrub: impl Fn(&str) -> String,
        limit: TextLimit,
    ) -> (String, bool) {
        redact_then_cut(text, &self.lock(), cut_off, scrub, limit)
    }

    /// How far past a cut a reader must look to see a secret that crosses it.
    pub fn longest_secret(&self) -> usize {
        self.lock().iter().map(String::len).max().unwrap_or(0)
    }

    pub fn redact_text(&self, text: &str) -> String {
        match self.redact(&Value::String(text.to_owned())) {
            Value::String(text) => text,
            _ => String::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_approved_call_uses_only_the_credentials_it_was_approved_with() {
        let at = DateTime::<Utc>::UNIX_EPOCH;
        let later = at + chrono::Duration::seconds(1);
        let free = ExecScope::default();
        assert_eq!(free.credential_problem("api", "c1", at, None), None);
        assert_eq!(
            free.credential_problem("api", "c1", at, Some(later)),
            Some("credential expired: api".to_owned())
        );
        let approved = ExecScope::default();
        approved.pin_credentials(HashMap::from([
            ("api".to_owned(), Some(("c1".to_owned(), at))),
            ("late".to_owned(), None),
        ]));
        assert_eq!(approved.credential_problem("api", "c1", at, None), None);
        for (name, id, updated_at) in [
            ("api", "c1", later),
            ("api", "c2", at),
            ("late", "c3", at),
            ("other", "c4", at),
        ] {
            assert_eq!(
                approved.credential_problem(name, id, updated_at, None),
                Some(format!("credential changed after approval: {name}"))
            );
        }
    }

    #[tokio::test]
    async fn a_call_that_never_left_does_not_hide_another_write() {
        let scope = ExecScope::default();
        scope.begin_write().await;
        scope.begin_write().await;
        scope.withdraw_write();
        assert!(scope.may_have_written());
        scope.withdraw_write();
        assert!(!scope.may_have_written());
    }

    #[test]
    fn registered_secrets_are_scrubbed_with_their_parts() {
        let scope = ExecScope::default();
        scope.register_secret("Bearer tok-12345");
        scope.register_secret("abc");
        assert_eq!(
            scope.redact_text("Bearer tok-12345 | tok-12345 | abc"),
            "[redacted] | [redacted] | abc"
        );
    }
}
