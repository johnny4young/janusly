//! Tenant-scoped object store for `pdf.generate` and `sheet.append` (local filesystem
//! atomic store and S3 SigV4 HTTP client).

use std::path::{Component, Path, PathBuf};

use chrono::Utc;
use hmac::{Hmac, Mac};
use http::Method;
use sha2::{Digest, Sha256};
use url::Url;
use uuid::Uuid;

use crate::outbound_http::{FetchOptions, fetch_http_target};

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Clone)]
pub struct PutResult {
    pub ok: bool,
    pub provider: String,
    pub key: String,
    pub size_bytes: usize,
    pub url: String,
    pub error: String,
}

#[derive(Debug, Clone)]
pub struct GetResult {
    pub ok: bool,
    pub found: bool,
    pub body: Vec<u8>,
    pub error: String,
}

pub fn sanitize_key(key: &str) -> String {
    let normalized = key.replace('\\', "/");
    let mut parts = Vec::new();
    for seg in normalized.split('/') {
        let s = seg.trim();
        if s.is_empty() || s == "." || s == ".." {
            continue;
        }
        parts.push(s);
    }
    parts.join("/")
}

pub fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && !key.starts_with('/')
        && !key.contains("..")
        && !key.contains('\\')
        && !key.chars().any(|c| c.is_control())
}

fn resolve_provider(override_provider: &str) -> String {
    let raw = if !override_provider.trim().is_empty() {
        override_provider.trim().to_ascii_lowercase()
    } else {
        std::env::var("JANUSLY_OBJECT_STORE_PROVIDER")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
    };
    match raw.as_str() {
        "s3" | "r2" => "s3".to_owned(),
        "local" => "local".to_owned(),
        "" => {
            if !std::env::var("JANUSLY_S3_BUCKET")
                .unwrap_or_default()
                .trim()
                .is_empty()
            {
                "s3".to_owned()
            } else {
                "local".to_owned()
            }
        }
        _ => "local".to_owned(),
    }
}

fn local_root_dir() -> PathBuf {
    let configured = std::env::var("JANUSLY_OBJECT_STORE_LOCAL_DIR")
        .ok()
        .or_else(|| std::env::var("JANUSLY_LOCAL_OBJECT_STORE_DIR").ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    match configured {
        Some(dir) => PathBuf::from(dir),
        None => std::env::temp_dir().join("janusly-objects"),
    }
}

fn safe_local_path(root: &Path, key: &str) -> Option<PathBuf> {
    if !valid_key(key) {
        return None;
    }
    let mut dest = root.to_path_buf();
    for comp in Path::new(key).components() {
        match comp {
            Component::Normal(seg) => dest.push(seg),
            _ => return None,
        }
    }
    Some(dest)
}

pub async fn put(provider_override: &str, key: &str, body: &[u8], content_type: &str) -> PutResult {
    let key = sanitize_key(key);
    let provider = resolve_provider(provider_override);
    if !valid_key(&key) {
        return PutResult {
            ok: false,
            provider,
            key,
            size_bytes: 0,
            url: String::new(),
            error: "invalid object key".to_owned(),
        };
    }
    if provider == "s3" {
        return s3_put(&key, body, content_type).await;
    }
    let root = local_root_dir();
    let Some(dest) = safe_local_path(&root, &key) else {
        return PutResult {
            ok: false,
            provider,
            key,
            size_bytes: 0,
            url: String::new(),
            error: "object key escapes root".to_owned(),
        };
    };
    let body_owned = body.to_vec();
    let dest_clone = dest.clone();
    let write_res = tokio::task::spawn_blocking(move || -> Result<(), String> {
        if let Some(parent) = dest_clone.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("mkdir failed: {e}"))?;
        }
        let tmp = dest_clone.with_extension(format!("tmp-{}", Uuid::new_v4()));
        std::fs::write(&tmp, &body_owned).map_err(|e| format!("write failed: {e}"))?;
        std::fs::rename(&tmp, &dest_clone).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("rename failed: {e}")
        })?;
        Ok(())
    })
    .await;

    match write_res {
        Ok(Ok(())) => PutResult {
            ok: true,
            provider: "local".to_owned(),
            key: key.clone(),
            size_bytes: body.len(),
            url: format!("file://{}", dest.display()),
            error: String::new(),
        },
        Ok(Err(err)) => PutResult {
            ok: false,
            provider: "local".to_owned(),
            key,
            size_bytes: 0,
            url: String::new(),
            error: err,
        },
        Err(err) => PutResult {
            ok: false,
            provider: "local".to_owned(),
            key,
            size_bytes: 0,
            url: String::new(),
            error: format!("store task failed: {err}"),
        },
    }
}

pub async fn get(provider_override: &str, key: &str, max_bytes: usize) -> GetResult {
    let key = sanitize_key(key);
    if !valid_key(&key) {
        return GetResult {
            ok: false,
            found: false,
            body: Vec::new(),
            error: "invalid object key".to_owned(),
        };
    }
    let provider = resolve_provider(provider_override);
    if provider == "s3" {
        return s3_get(&key, max_bytes).await;
    }
    let root = local_root_dir();
    let Some(dest) = safe_local_path(&root, &key) else {
        return GetResult {
            ok: false,
            found: false,
            body: Vec::new(),
            error: "object key escapes root".to_owned(),
        };
    };
    let read_res = tokio::task::spawn_blocking(move || match std::fs::read(&dest) {
        Ok(bytes) => {
            if max_bytes > 0 && bytes.len() > max_bytes {
                Err(format!("object exceeds {max_bytes} bytes"))
            } else {
                Ok(Some(bytes))
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(format!("read failed: {err}")),
    })
    .await;

    match read_res {
        Ok(Ok(Some(body))) => GetResult {
            ok: true,
            found: true,
            body,
            error: String::new(),
        },
        Ok(Ok(None)) => GetResult {
            ok: true,
            found: false,
            body: Vec::new(),
            error: String::new(),
        },
        Ok(Err(error)) => GetResult {
            ok: false,
            found: false,
            body: Vec::new(),
            error,
        },
        Err(err) => GetResult {
            ok: false,
            found: false,
            body: Vec::new(),
            error: format!("read task failed: {err}"),
        },
    }
}

/* ------------------------------- S3 SigV4 --------------------------------- */

struct S3Cfg {
    endpoint: String,
    bucket: String,
    region: String,
    access_key: String,
    secret_key: String,
}

fn load_s3_cfg() -> Result<S3Cfg, String> {
    let bucket = std::env::var("JANUSLY_S3_BUCKET")
        .unwrap_or_default()
        .trim()
        .to_owned();
    let access_key = std::env::var("JANUSLY_S3_ACCESS_KEY_ID")
        .or_else(|_| std::env::var("AWS_ACCESS_KEY_ID"))
        .unwrap_or_default()
        .trim()
        .to_owned();
    let secret_key = std::env::var("JANUSLY_S3_SECRET_ACCESS_KEY")
        .or_else(|_| std::env::var("AWS_SECRET_ACCESS_KEY"))
        .unwrap_or_default()
        .trim()
        .to_owned();
    if bucket.is_empty() || access_key.is_empty() || secret_key.is_empty() {
        return Err("S3 object store not configured".to_owned());
    }
    let region = std::env::var("JANUSLY_S3_REGION")
        .or_else(|_| std::env::var("AWS_REGION"))
        .unwrap_or_else(|_| "us-east-1".to_owned())
        .trim()
        .to_owned();
    let endpoint = std::env::var("JANUSLY_S3_ENDPOINT")
        .unwrap_or_else(|_| format!("https://s3.{region}.amazonaws.com"))
        .trim()
        .trim_end_matches('/')
        .to_owned();
    Ok(S3Cfg {
        endpoint,
        bucket,
        region,
        access_key,
        secret_key,
    })
}

fn hmac_sha256(key: &[u8], msg: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("hmac key");
    mac.update(msg);
    mac.finalize().into_bytes().to_vec()
}

fn sigv4_headers(
    cfg: &S3Cfg,
    method: &str,
    url_str: &str,
    body: &[u8],
    content_type: Option<&str>,
) -> Result<Vec<(String, String)>, String> {
    let parsed = Url::parse(url_str).map_err(|e| format!("invalid s3 url: {e}"))?;
    let host = parsed
        .host_str()
        .map(|h| match parsed.port() {
            Some(p) => format!("{h}:{p}"),
            None => h.to_owned(),
        })
        .ok_or_else(|| "s3 url missing host".to_owned())?;
    let now = Utc::now();
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let date_stamp = now.format("%Y%m%d").to_string();
    let payload_hash = hex::encode(Sha256::digest(body));

    let canonical_uri = parsed.path();
    let mut signed = vec![
        ("host".to_owned(), host.clone()),
        ("x-amz-content-sha256".to_owned(), payload_hash.clone()),
        ("x-amz-date".to_owned(), amz_date.clone()),
    ];
    if let Some(ct) = content_type {
        signed.push(("content-type".to_owned(), ct.to_owned()));
    }
    signed.sort_by(|a, b| a.0.cmp(&b.0));

    let canonical_headers: String = signed
        .iter()
        .map(|(k, v)| format!("{k}:{}\n", v.trim()))
        .collect();
    let signed_headers: String = signed
        .iter()
        .map(|(k, _)| k.as_str())
        .collect::<Vec<_>>()
        .join(";");
    let canonical_request = format!(
        "{method}\n{canonical_uri}\n\n{canonical_headers}\n{signed_headers}\n{payload_hash}"
    );
    let scope = format!("{date_stamp}/{}/s3/aws4_request", cfg.region);
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        hex::encode(Sha256::digest(canonical_request.as_bytes()))
    );
    let k_date = hmac_sha256(
        format!("AWS4{}", cfg.secret_key).as_bytes(),
        date_stamp.as_bytes(),
    );
    let k_region = hmac_sha256(&k_date, cfg.region.as_bytes());
    let k_service = hmac_sha256(&k_region, b"s3");
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    let signature = hex::encode(hmac_sha256(&k_signing, string_to_sign.as_bytes()));
    let auth = format!(
        "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
        cfg.access_key
    );

    let mut out = vec![
        ("Authorization".to_owned(), auth),
        ("x-amz-date".to_owned(), amz_date),
        ("x-amz-content-sha256".to_owned(), payload_hash),
    ];
    if let Some(ct) = content_type {
        out.push(("Content-Type".to_owned(), ct.to_owned()));
    }
    Ok(out)
}

async fn s3_put(key: &str, body: &[u8], content_type: &str) -> PutResult {
    let cfg = match load_s3_cfg() {
        Ok(c) => c,
        Err(err) => {
            return PutResult {
                ok: false,
                provider: "s3".to_owned(),
                key: key.to_owned(),
                size_bytes: 0,
                url: String::new(),
                error: err,
            };
        }
    };
    let url = format!("{}/{}/{key}", cfg.endpoint, cfg.bucket);
    let headers = match sigv4_headers(&cfg, "PUT", &url, body, Some(content_type)) {
        Ok(h) => h,
        Err(err) => {
            return PutResult {
                ok: false,
                provider: "s3".to_owned(),
                key: key.to_owned(),
                size_bytes: 0,
                url: String::new(),
                error: err,
            };
        }
    };
    match fetch_http_target(
        &url,
        FetchOptions {
            method: Method::PUT,
            headers,
            body: Some(body.to_vec()),
            timeout_ms: Some(15_000),
            max_response_bytes: Some(64 * 1024),
            max_redirects: Some(0),
            disable_redirects: true,
            discard_body: true,
            extra_sensitive_headers: vec!["authorization".to_owned()],
            dispatched: None,
        },
    )
    .await
    {
        Ok(res) if (200..300).contains(&res.status_code) => PutResult {
            ok: true,
            provider: "s3".to_owned(),
            key: key.to_owned(),
            size_bytes: body.len(),
            url,
            error: String::new(),
        },
        Ok(res) => PutResult {
            ok: false,
            provider: "s3".to_owned(),
            key: key.to_owned(),
            size_bytes: 0,
            url: String::new(),
            error: format!("S3 PUT returned HTTP {}", res.status_code),
        },
        Err(err) => PutResult {
            ok: false,
            provider: "s3".to_owned(),
            key: key.to_owned(),
            size_bytes: 0,
            url: String::new(),
            error: format!("S3 PUT failed: {err}"),
        },
    }
}

async fn s3_get(key: &str, max_bytes: usize) -> GetResult {
    let cfg = match load_s3_cfg() {
        Ok(c) => c,
        Err(err) => {
            return GetResult {
                ok: false,
                found: false,
                body: Vec::new(),
                error: err,
            };
        }
    };
    let url = format!("{}/{}/{key}", cfg.endpoint, cfg.bucket);
    let headers = match sigv4_headers(&cfg, "GET", &url, &[], None) {
        Ok(h) => h,
        Err(err) => {
            return GetResult {
                ok: false,
                found: false,
                body: Vec::new(),
                error: err,
            };
        }
    };
    match fetch_http_target(
        &url,
        FetchOptions {
            method: Method::GET,
            headers,
            body: None,
            timeout_ms: Some(15_000),
            max_response_bytes: Some(max_bytes.max(1)),
            max_redirects: Some(0),
            disable_redirects: true,
            discard_body: false,
            extra_sensitive_headers: vec!["authorization".to_owned()],
            dispatched: None,
        },
    )
    .await
    {
        Ok(res) if res.status_code == 404 => GetResult {
            ok: true,
            found: false,
            body: Vec::new(),
            error: String::new(),
        },
        Ok(res) if (200..300).contains(&res.status_code) => GetResult {
            ok: true,
            found: true,
            body: res.body_bytes,
            error: String::new(),
        },
        Ok(res) => GetResult {
            ok: false,
            found: false,
            body: Vec::new(),
            error: format!("S3 GET returned HTTP {}", res.status_code),
        },
        Err(err) => GetResult {
            ok: false,
            found: false,
            body: Vec::new(),
            error: format!("S3 GET failed: {err}"),
        },
    }
}
