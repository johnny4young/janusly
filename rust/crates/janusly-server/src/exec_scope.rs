//! What one node execution leaves behind, even when its future is dropped.

use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, MutexGuard, PoisonError};

use janusly_core::dag_exec::redact_values;
use serde_json::{Map, Value};

/// Shorter secrets cannot be redacted without mangling the text around them.
pub const MIN_REDACTED_LENGTH: usize = 4;

#[derive(Default)]
pub struct ExecScope {
    /// An external write may have happened, so the node must not be retried.
    pub write_started: AtomicBool,
    secrets: Mutex<Vec<String>>,
}

impl ExecScope {
    fn lock(&self) -> MutexGuard<'_, Vec<String>> {
        self.secrets.lock().unwrap_or_else(PoisonError::into_inner)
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
        // Longest first, so a part never leaves the rest of its whole behind.
        secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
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
