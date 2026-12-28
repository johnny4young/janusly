use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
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

    pub async fn verify(
        &self,
        base_url: &str,
        api_key: &str,
        token: &str,
    ) -> Option<SupabaseUser> {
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

        // Singleflight deduplication across concurrent requests carrying the same token.
        let (tx, mut rx_opt) = {
            let mut inflight = self.inflight.lock().expect("supabase inflight lock");
            if let Some(existing) = inflight.get(&key) {
                (None, Some(existing.subscribe()))
            } else {
                let (tx, _) = broadcast::channel(1);
                inflight.insert(key, tx.clone());
                (Some(tx), None)
            }
        };

        if let Some(rx) = rx_opt.as_mut() {
            return rx.recv().await.ok().flatten();
        }

        let result = self.fetch_user(base_url, api_key, token).await;
        if let Some(user) = result.as_ref() {
            let write_now = Instant::now();
            let mut expires_at = write_now + SUPABASE_CACHE_TTL;
            if let Some(remaining) = jwt_exp_remaining(token) {
                let exp_instant = write_now + remaining;
                if exp_instant < expires_at {
                    expires_at = exp_instant;
                }
            }
            if write_now < expires_at {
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
        }

        {
            let mut inflight = self.inflight.lock().expect("supabase inflight lock");
            inflight.remove(&key);
        }
        if let Some(tx) = tx {
            let _ = tx.send(result.clone());
        }

        result
    }

    async fn fetch_user(
        &self,
        base_url: &str,
        api_key: &str,
        token: &str,
    ) -> Option<SupabaseUser> {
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
