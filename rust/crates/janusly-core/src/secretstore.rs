use std::fs;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use rand::RngCore;
use rand::rngs::OsRng;
use thiserror::Error;
use zeroize::Zeroizing;

pub const SECRET_REF_PREFIX: &str = "janusly-secret://";
pub const KEY_VERSION: i32 = 1;
pub const MAX_SECRET_BYTES: usize = 64 * 1024;
const ROOT_KEY_BYTES: usize = 32;
const DATA_KEY_BYTES: usize = 32;
const NONCE_BYTES: usize = 12;
const GCM_TAG_BYTES: usize = 16;

const ALLOWLIST_ENV: &str = "JANUSLY_CREDENTIAL_ENV_ALLOWLIST";
pub const TENANT_CREDENTIAL_PREFIX: &str = "JANUSLY_CRED_";

const RESERVED_ENV_PREFIXES: &[&str] = &[
    "JANUSLY_",
    "SUPABASE_",
    "WORKOS_",
    "AWS_",
    "OTEL_",
    "ALLOW_",
    "PG",
    "POSTGRES_",
    "RAILWAY_",
    "RENDER_",
    "FLY_",
    "HEROKU_",
    "NIXPACKS_",
];

const RESERVED_ENV_NAMES: &[&str] = &[
    "PATH",
    "HOME",
    "NODE_ENV",
    "DATABASE_URL",
    "REDIS_URL",
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "RESEND_API_KEY",
    "SENDGRID_API_KEY",
    "OLLAMA_BASE_URL",
    "API_ALLOWED_ORIGINS",
    "PORT",
    "DYNO",
];

#[derive(Debug, Error, PartialEq, Eq)]
pub enum SecretStoreError {
    #[error("credential_secret_root_key_invalid")]
    RootKeyInvalid,
    #[error("credential_secret_root_key_missing")]
    RootKeyMissing,
    #[error("credential_secret_value_invalid")]
    ValueInvalid,
    #[error("credential_secret_resolution_unavailable")]
    ResolutionUnavailable,
}

#[derive(Clone)]
pub struct CredentialMasterKeyRing {
    current: Zeroizing<[u8; ROOT_KEY_BYTES]>,
    previous: Vec<Zeroizing<[u8; ROOT_KEY_BYTES]>>,
}

impl std::fmt::Debug for CredentialMasterKeyRing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CredentialMasterKeyRing")
            .field("previous_count", &self.previous.len())
            .finish()
    }
}

#[derive(Debug, Clone)]
pub struct SealedEnvelope {
    pub ciphertext: String,
    pub data_nonce: String,
    pub data_tag: String,
    pub wrapped_key: String,
    pub wrap_nonce: String,
    pub wrap_tag: String,
    pub key_version: i32,
}

#[derive(Debug, Clone)]
pub struct StoredEnvelope<'a> {
    pub org_id: &'a str,
    pub credential_id: &'a str,
    pub version: i32,
    pub key_version: i32,
    pub ciphertext: &'a str,
    pub data_nonce: &'a str,
    pub data_tag: &'a str,
    pub wrapped_key: &'a str,
    pub wrap_nonce: &'a str,
    pub wrap_tag: &'a str,
}

impl CredentialMasterKeyRing {
    /// Boot-time probe matching Go's `AssertCredentialRootKeyUsable`.
    /// Returns `Ok(None)` when no key is configured (legacy env-ref-only mode).
    pub fn from_env_optional() -> Result<Option<Self>, SecretStoreError> {
        Self::load_optional(
            |k| std::env::var(k).ok(),
            |path| fs::read_to_string(path).ok(),
        )
    }

    pub fn load_optional<E, R>(getenv: E, read_file: R) -> Result<Option<Self>, SecretStoreError>
    where
        E: Fn(&str) -> Option<String>,
        R: Fn(&str) -> Option<String>,
    {
        let get_trimmed = |name: &str| getenv(name).unwrap_or_default().trim().to_owned();
        let inline = get_trimmed("JANUSLY_CREDENTIAL_MASTER_KEY");
        let file = get_trimmed("JANUSLY_CREDENTIAL_MASTER_KEY_FILE");
        let prev_inline = get_trimmed("JANUSLY_CREDENTIAL_PREVIOUS_MASTER_KEYS");
        let prev_file = get_trimmed("JANUSLY_CREDENTIAL_PREVIOUS_MASTER_KEYS_FILE");

        if inline.is_empty() && file.is_empty() {
            if !prev_inline.is_empty() || !prev_file.is_empty() {
                return Err(SecretStoreError::RootKeyMissing);
            }
            return Ok(None);
        }

        let current = if !inline.is_empty() {
            decode_root_key(&inline)?
        } else {
            let raw = read_file(&file).ok_or(SecretStoreError::RootKeyInvalid)?;
            decode_root_key(&raw)?
        };

        let previous = if !prev_inline.is_empty() {
            decode_key_list(&prev_inline)?
        } else if !prev_file.is_empty() {
            let raw = read_file(&prev_file).ok_or(SecretStoreError::RootKeyInvalid)?;
            decode_key_list(&raw)?
        } else {
            Vec::new()
        };

        Ok(Some(Self { current, previous }))
    }

    pub fn from_raw_keys(
        current_hex_or_b64: &str,
        previous: &[&str],
    ) -> Result<Self, SecretStoreError> {
        let current = decode_root_key(current_hex_or_b64)?;
        let mut prev_keys = Vec::with_capacity(previous.len());
        for raw in previous {
            prev_keys.push(decode_root_key(raw)?);
        }
        Ok(Self {
            current,
            previous: prev_keys,
        })
    }

    pub fn seal(
        &self,
        org_id: &str,
        credential_id: &str,
        version: i32,
        secret_value: &str,
    ) -> Result<SealedEnvelope, SecretStoreError> {
        let plaintext = secret_value.as_bytes();
        if plaintext.is_empty() || plaintext.len() > MAX_SECRET_BYTES {
            return Err(SecretStoreError::ValueInvalid);
        }

        let mut data_key = Zeroizing::new([0u8; DATA_KEY_BYTES]);
        OsRng.fill_bytes(&mut *data_key);

        let data_aad = aad("data", org_id, credential_id, version);
        let (sealed_data, data_nonce) = seal_aes_gcm(plaintext, &data_key, &data_aad)?;

        let wrap_aad = aad("wrap", org_id, credential_id, version);
        let (sealed_key, wrap_nonce) = seal_aes_gcm(&*data_key, &self.current, &wrap_aad)?;

        let (ciphertext, data_tag) = split_seal(&sealed_data)?;
        let (wrapped_key, wrap_tag) = split_seal(&sealed_key)?;

        Ok(SealedEnvelope {
            ciphertext: STANDARD.encode(ciphertext),
            data_nonce: STANDARD.encode(data_nonce),
            data_tag: STANDARD.encode(data_tag),
            wrapped_key: STANDARD.encode(wrapped_key),
            wrap_nonce: STANDARD.encode(wrap_nonce),
            wrap_tag: STANDARD.encode(wrap_tag),
            key_version: KEY_VERSION,
        })
    }

    pub fn open(&self, env: &StoredEnvelope<'_>) -> Result<Zeroizing<String>, SecretStoreError> {
        if env.key_version != KEY_VERSION {
            return Err(SecretStoreError::ResolutionUnavailable);
        }

        let mut wrapped = decode_b64(env.wrapped_key)?;
        wrapped.extend_from_slice(&decode_b64(env.wrap_tag)?);
        let wrap_nonce = decode_b64(env.wrap_nonce)?;
        let wrap_aad = aad("wrap", env.org_id, env.credential_id, env.version);

        let mut data_key_opt = open_aes_gcm(&wrapped, &self.current, &wrap_nonce, &wrap_aad).ok();
        if data_key_opt.is_none() {
            for prev in &self.previous {
                if let Ok(dk) = open_aes_gcm(&wrapped, prev, &wrap_nonce, &wrap_aad) {
                    data_key_opt = Some(dk);
                    break;
                }
            }
        }
        let data_key = Zeroizing::new(data_key_opt.ok_or(SecretStoreError::ResolutionUnavailable)?);
        if data_key.len() != DATA_KEY_BYTES {
            return Err(SecretStoreError::ResolutionUnavailable);
        }
        let mut dk_arr = Zeroizing::new([0u8; DATA_KEY_BYTES]);
        dk_arr.copy_from_slice(&data_key);

        let mut ct = decode_b64(env.ciphertext)?;
        ct.extend_from_slice(&decode_b64(env.data_tag)?);
        let data_nonce = decode_b64(env.data_nonce)?;
        let data_aad = aad("data", env.org_id, env.credential_id, env.version);

        let plaintext = Zeroizing::new(
            open_aes_gcm(&ct, &dk_arr, &data_nonce, &data_aad)
                .map_err(|_| SecretStoreError::ResolutionUnavailable)?,
        );
        let text = String::from_utf8(plaintext.to_vec())
            .map_err(|_| SecretStoreError::ResolutionUnavailable)?;
        Ok(Zeroizing::new(text))
    }
}

pub fn credential_secret_ref(id: &str) -> String {
    format!("{SECRET_REF_PREFIX}{id}")
}

pub fn parse_credential_secret_ref(secret_ref: &str) -> Option<&str> {
    let id = secret_ref.strip_prefix(SECRET_REF_PREFIX)?;
    if is_managed_uuid(id) { Some(id) } else { None }
}

pub fn is_managed_credential_secret_ref(secret_ref: &str) -> bool {
    parse_credential_secret_ref(secret_ref).is_some()
}

pub fn env_ref_allowed(name: &str) -> bool {
    env_ref_allowed_with_env(name, |k| std::env::var(k).ok())
}

pub fn env_ref_allowed_with_env<F>(name: &str, getenv: F) -> bool
where
    F: Fn(&str) -> Option<String>,
{
    let name = name.trim();
    if name.is_empty() || is_reserved_env_name(name) {
        return false;
    }
    let raw_allowlist = getenv(ALLOWLIST_ENV).unwrap_or_default();
    let allowlist: Vec<&str> = raw_allowlist
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if allowlist.is_empty() {
        return true;
    }
    allowlist.iter().any(|entry| match entry.strip_suffix('*') {
        Some(prefix) => name.starts_with(prefix),
        None => *entry == name,
    })
}

fn is_reserved_env_name(name: &str) -> bool {
    if name.starts_with(TENANT_CREDENTIAL_PREFIX) {
        return false;
    }
    if RESERVED_ENV_NAMES.contains(&name) {
        return true;
    }
    RESERVED_ENV_PREFIXES
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

fn is_managed_uuid(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (i, &b) in bytes.iter().enumerate() {
        match i {
            8 | 13 | 18 | 23 => {
                if b != b'-' {
                    return false;
                }
            }
            14 => {
                if !(b'1'..=b'8').contains(&b) {
                    return false;
                }
            }
            19 => {
                let lower = b.to_ascii_lowercase();
                if !matches!(lower, b'8' | b'9' | b'a' | b'b') {
                    return false;
                }
            }
            _ => {
                if !b.is_ascii_hexdigit() {
                    return false;
                }
            }
        }
    }
    true
}

fn aad(kind: &str, org_id: &str, credential_id: &str, version: i32) -> Vec<u8> {
    format!("janusly:credential:{kind}:v1:{org_id}:{credential_id}:{version}").into_bytes()
}

fn decode_root_key(raw: &str) -> Result<Zeroizing<[u8; ROOT_KEY_BYTES]>, SecretStoreError> {
    let trimmed = raw.trim();
    if let Ok(decoded) = STANDARD.decode(trimmed)
        && decoded.len() == ROOT_KEY_BYTES
    {
        let mut arr = Zeroizing::new([0u8; ROOT_KEY_BYTES]);
        arr.copy_from_slice(&decoded);
        return Ok(arr);
    }
    if let Ok(decoded) = STANDARD_NO_PAD.decode(trimmed.trim_end_matches('='))
        && decoded.len() == ROOT_KEY_BYTES
    {
        let mut arr = Zeroizing::new([0u8; ROOT_KEY_BYTES]);
        arr.copy_from_slice(&decoded);
        return Ok(arr);
    }
    if trimmed.len() == 64
        && trimmed.bytes().all(|b| b.is_ascii_hexdigit())
        && let Ok(decoded) = hex::decode(trimmed)
        && decoded.len() == ROOT_KEY_BYTES
    {
        let mut arr = Zeroizing::new([0u8; ROOT_KEY_BYTES]);
        arr.copy_from_slice(&decoded);
        return Ok(arr);
    }
    Err(SecretStoreError::RootKeyInvalid)
}

fn decode_key_list(raw: &str) -> Result<Vec<Zeroizing<[u8; ROOT_KEY_BYTES]>>, SecretStoreError> {
    let mut keys = Vec::new();
    for entry in raw.split([',', '\n', '\r', ' ', '\t']) {
        if entry.is_empty() {
            continue;
        }
        keys.push(decode_root_key(entry)?);
    }
    Ok(keys)
}

fn decode_b64(raw: &str) -> Result<Vec<u8>, SecretStoreError> {
    STANDARD
        .decode(raw)
        .map_err(|_| SecretStoreError::ResolutionUnavailable)
}

fn seal_aes_gcm(
    plaintext: &[u8],
    key: &[u8; 32],
    associated_data: &[u8],
) -> Result<(Vec<u8>, [u8; NONCE_BYTES]), SecretStoreError> {
    let cipher =
        Aes256Gcm::new_from_slice(key).map_err(|_| SecretStoreError::ResolutionUnavailable)?;
    let mut nonce_bytes = [0u8; NONCE_BYTES];
    OsRng.fill_bytes(&mut nonce_bytes);
    let nonce = Nonce::from_slice(&nonce_bytes);
    let sealed = cipher
        .encrypt(
            nonce,
            Payload {
                msg: plaintext,
                aad: associated_data,
            },
        )
        .map_err(|_| SecretStoreError::ResolutionUnavailable)?;
    Ok((sealed, nonce_bytes))
}

fn open_aes_gcm(
    ciphertext_and_tag: &[u8],
    key: &[u8; 32],
    nonce_bytes: &[u8],
    associated_data: &[u8],
) -> Result<Vec<u8>, SecretStoreError> {
    if nonce_bytes.len() != NONCE_BYTES || ciphertext_and_tag.len() < GCM_TAG_BYTES {
        return Err(SecretStoreError::ResolutionUnavailable);
    }
    let cipher =
        Aes256Gcm::new_from_slice(key).map_err(|_| SecretStoreError::ResolutionUnavailable)?;
    let nonce = Nonce::from_slice(nonce_bytes);
    cipher
        .decrypt(
            nonce,
            Payload {
                msg: ciphertext_and_tag,
                aad: associated_data,
            },
        )
        .map_err(|_| SecretStoreError::ResolutionUnavailable)
}

fn split_seal(sealed: &[u8]) -> Result<(&[u8], &[u8]), SecretStoreError> {
    if sealed.len() < GCM_TAG_BYTES {
        return Err(SecretStoreError::ResolutionUnavailable);
    }
    let boundary = sealed.len() - GCM_TAG_BYTES;
    Ok((&sealed[..boundary], &sealed[boundary..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_open_and_master_key_rotation_roundtrip() {
        let key_a = hex::encode([0xAAu8; 32]);
        let key_b = hex::encode([0xBBu8; 32]);
        let ring_a = CredentialMasterKeyRing::from_raw_keys(&key_a, &[]).unwrap();
        let sealed = ring_a
            .seal("org-1", "cred-1", 1, "super-secret-token")
            .unwrap();

        let stored = StoredEnvelope {
            org_id: "org-1",
            credential_id: "cred-1",
            version: 1,
            key_version: sealed.key_version,
            ciphertext: &sealed.ciphertext,
            data_nonce: &sealed.data_nonce,
            data_tag: &sealed.data_tag,
            wrapped_key: &sealed.wrapped_key,
            wrap_nonce: &sealed.wrap_nonce,
            wrap_tag: &sealed.wrap_tag,
        };
        assert_eq!(ring_a.open(&stored).unwrap().as_str(), "super-secret-token");

        // Rotated ring (current=key_b, previous=[key_a]) decrypts key_a-wrapped rows.
        let rotated = CredentialMasterKeyRing::from_raw_keys(&key_b, &[&key_a]).unwrap();
        assert_eq!(
            rotated.open(&stored).unwrap().as_str(),
            "super-secret-token"
        );

        // Wrong org AAD fails closed.
        let wrong_org = StoredEnvelope {
            org_id: "org-other",
            ..stored
        };
        assert!(rotated.open(&wrong_org).is_err());
    }

    #[test]
    fn env_ref_policy_blocks_reserved_and_allows_carveout() {
        let no_env = |_: &str| None;
        assert!(!env_ref_allowed_with_env("JANUSLY_DATABASE_URL", no_env));
        assert!(!env_ref_allowed_with_env(
            "SUPABASE_SERVICE_ROLE_KEY",
            no_env
        ));
        assert!(!env_ref_allowed_with_env("DATABASE_URL", no_env));
        assert!(env_ref_allowed_with_env("JANUSLY_CRED_SLACK_BOT", no_env));
        assert!(env_ref_allowed_with_env("CUSTOM_WEBHOOK_TOKEN", no_env));

        let with_allowlist = |k: &str| {
            (k == ALLOWLIST_ENV).then(|| "TENANT_*,EXACT_VAR,JANUSLY_API_SERVICE_TOKEN".to_owned())
        };
        assert!(env_ref_allowed_with_env("TENANT_KEY", with_allowlist));
        assert!(env_ref_allowed_with_env("EXACT_VAR", with_allowlist));
        assert!(!env_ref_allowed_with_env("OTHER_VAR", with_allowlist));
        // Reserved always wins even if allowlisted.
        assert!(!env_ref_allowed_with_env(
            "JANUSLY_API_SERVICE_TOKEN",
            with_allowlist
        ));
    }

    #[test]
    fn managed_secret_ref_uuid_validation() {
        let sample_id = uuid::Uuid::new_v4().to_string();
        let managed = credential_secret_ref(&sample_id);
        assert_eq!(
            parse_credential_secret_ref(&managed),
            Some(sample_id.as_str())
        );
        assert_eq!(
            parse_credential_secret_ref(&credential_secret_ref("not-a-uuid")),
            None
        );
        assert_eq!(parse_credential_secret_ref("MY_ENV_VAR"), None);
    }
}
