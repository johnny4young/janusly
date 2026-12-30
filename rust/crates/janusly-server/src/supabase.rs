use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::redirect::Policy;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::sync::broadcast;

const SUPABASE_USER_RESPONSE_MAX_BYTES: usize = 64 * 1024;
const SUPABASE_CACHE_TTL: Duration = Duration::from_secs(20);
const SUPABASE_CACHE_MAX_ENTRIES: usize = 1024;
const SUPABASE_HTTP_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone)]
pub struct SupabaseUser {
    pub user_id: String,
    pub email: String,
}

#[derive(Debug, Clone)]
struct CacheEntry {
    user: SupabaseUser,
    expires_at: Instant,
}

type InflightMap = HashMap<[u8; 32], broadcast::Sender<Option<SupabaseUser>>>;

#[derive(Clone)]
pub struct SupabaseVerifier {
    client: reqwest::Client,
    cache: Arc<Mutex<HashMap<[u8; 32], CacheEntry>>>,
    inflight: Arc<Mutex<InflightMap>>,
}

/// Owns one in-flight lookup. Dropping it, even on a panic, releases the
/// callers waiting for the answer.
struct InflightEntry {
    verifier: SupabaseVerifier,
    key: [u8; 32],
    /// The key is free again and may already belong to a newer lookup.
    released: bool,
}

impl InflightEntry {
    fn new(verifier: SupabaseVerifier, key: [u8; 32]) -> Self {
        Self {
            verifier,
            key,
            released: false,
        }
    }

    fn take(&mut self) -> Option<broadcast::Sender<Option<SupabaseUser>>> {
        if std::mem::replace(&mut self.released, true) {
            return None;
        }
        self.verifier
            .inflight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.key)
    }

    fn finish(mut self, result: Option<SupabaseUser>) {
        if let Some(tx) = self.take() {
            let _ = tx.send(result);
        }
    }
}

impl Drop for InflightEntry {
    fn drop(&mut self) {
        self.take();
    }
}

impl Default for SupabaseVerifier {
    fn default() -> Self {
        Self::new()
    }
}

impl SupabaseVerifier {
    pub fn new() -> Self {
        // Redirects are refused outright so a hostile/misconfigured SUPABASE_URL
        // can never leak the service-role `apikey` header on a cross-host hop.
        let client = reqwest::Client::builder()
            .timeout(SUPABASE_HTTP_TIMEOUT)
            .redirect(Policy::none())
            .build()
            .expect("reqwest client with rustls must build");

        Self {
            client,
            cache: Arc::new(Mutex::new(HashMap::new())),
            inflight: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub async fn verify(&self, base_url: &str, api_key: &str, token: &str) -> Option<SupabaseUser> {
        if base_url.is_empty() || api_key.is_empty() || token.is_empty() {
            return None;
        }

        let key = cache_key(base_url, api_key, token);
        let now = Instant::now();
        {
            let guard = self.cache.lock().expect("supabase cache lock");
            if let Some(entry) = guard.get(&key)
                && now < entry.expires_at
            {
                return Some(entry.user.clone());
            }
        }

        // One upstream request per token. It runs detached: a caller that goes
        // away must not cancel the answer the others wait for.
        let mut answer = {
            let mut inflight = self.inflight.lock().expect("supabase inflight lock");
            if let Some(existing) = inflight.get(&key) {
                existing.subscribe()
            } else {
                let (tx, rx) = broadcast::channel(1);
                inflight.insert(key, tx);
                let entry = InflightEntry::new(self.clone(), key);
                let (base_url, api_key, token) =
                    (base_url.to_owned(), api_key.to_owned(), token.to_owned());
                tokio::spawn(async move {
                    let result = entry.verifier.fetch_user(&base_url, &api_key, &token).await;
                    if let Some(user) = result.as_ref() {
                        entry.verifier.remember(entry.key, user, &token);
                    }
                    entry.finish(result);
                });
                rx
            }
        };
        answer.recv().await.ok().flatten()
    }

    fn remember(&self, key: [u8; 32], user: &SupabaseUser, token: &str) {
        let write_now = Instant::now();
        let mut expires_at = write_now + SUPABASE_CACHE_TTL;
        if let Some(remaining) = jwt_exp_remaining(token) {
            expires_at = expires_at.min(write_now + remaining);
        }
        if write_now >= expires_at {
            return;
        }
        let mut cache = self.cache.lock().expect("supabase cache lock");
        if cache.len() >= SUPABASE_CACHE_MAX_ENTRIES {
            evict_cache_locked(&mut cache, write_now);
        }
        cache.insert(
            key,
            CacheEntry {
                user: user.clone(),
                expires_at,
            },
        );
    }

    async fn fetch_user(&self, base_url: &str, api_key: &str, token: &str) -> Option<SupabaseUser> {
        let url = format!("{}/auth/v1/user", base_url.trim_end_matches('/'));
        let mut res = self
            .client
            .get(&url)
            .header("apikey", api_key)
            .header(http::header::AUTHORIZATION, format!("Bearer {token}"))
            .send()
            .await
            .ok()?;

        if res.status() != http::StatusCode::OK {
            return None;
        }

        let mut buf = Vec::new();
        while let Some(chunk) = res.chunk().await.ok()? {
            if buf.len() + chunk.len() > SUPABASE_USER_RESPONSE_MAX_BYTES {
                return None;
            }
            buf.extend_from_slice(&chunk);
        }

        #[derive(Deserialize)]
        struct Payload {
            id: String,
            #[serde(default)]
            email: String,
        }

        let payload: Payload = serde_json::from_slice(&buf).ok()?;
        if payload.id.is_empty() {
            return None;
        }
        Some(SupabaseUser {
            user_id: payload.id,
            email: payload.email.to_ascii_lowercase(),
        })
    }
}

fn cache_key(base_url: &str, api_key: &str, token: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(base_url.as_bytes());
    hasher.update([0u8]);
    hasher.update(api_key.as_bytes());
    hasher.update([0u8]);
    hasher.update(token.as_bytes());
    hasher.finalize().into()
}

/// Reads unverified `exp` strictly to cap local cache TTL after Supabase verified the token.
fn jwt_exp_remaining(token: &str) -> Option<Duration> {
    let mut parts = token.split('.');
    let _header = parts.next()?;
    let payload_b64 = parts.next()?;
    let _sig = parts.next()?;
    let raw = URL_SAFE_NO_PAD.decode(payload_b64).ok()?;
    #[derive(Deserialize)]
    struct Claims {
        exp: i64,
    }
    let claims: Claims = serde_json::from_slice(&raw).ok()?;
    if claims.exp <= 0 {
        return None;
    }
    let now_unix = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs() as i64;
    let delta = claims.exp.saturating_sub(now_unix);
    Some(Duration::from_secs(delta.max(0) as u64))
}

fn evict_cache_locked(cache: &mut HashMap<[u8; 32], CacheEntry>, now: Instant) {
    cache.retain(|_, v| now < v.expires_at);
    if cache.len() < SUPABASE_CACHE_MAX_ENTRIES {
        return;
    }
    let mut items: Vec<([u8; 32], Instant)> =
        cache.iter().map(|(k, v)| (*k, v.expires_at)).collect();
    items.sort_by_key(|(_, exp)| *exp);
    for (k, _) in items.into_iter().take(cache.len() / 2) {
        cache.remove(&k);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_finished_lookup_leaves_the_next_one_alone() {
        let verifier = SupabaseVerifier::new();
        let key = [7u8; 32];
        let (first, _) = broadcast::channel(1);
        let register = |tx| verifier.inflight.lock().unwrap().insert(key, tx);
        register(first);
        let mut entry = InflightEntry::new(verifier.clone(), key);
        assert!(entry.take().is_some());
        let (second, _) = broadcast::channel(1);
        register(second);
        drop(entry);
        assert!(verifier.inflight.lock().unwrap().contains_key(&key));
    }
}
