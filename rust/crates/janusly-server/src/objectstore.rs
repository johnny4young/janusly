//! Object store for generated files, sheets, email attachments and archives:
//! a local folder or an S3-compatible service, resolved from the environment on
//! every call. Callers assemble the tenant prefix of a key; nothing here throws.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use janusly_core::orgconfig::objectstore_configured;
use regex::Regex;
use reqwest::Method;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use url::Url;
use uuid::Uuid;

const NOT_CONFIGURED: &str =
    "Object store not configured. Set JANUSLY_OBJECT_STORE_PROVIDER=local|s3 and its settings.";
const S3_TIMEOUT: Duration = Duration::from_secs(30);
/// Holds the random id of a local store: a path alone cannot tell a mounted
/// volume from its empty mount point.
const IDENTITY_FILE: &str = ".janusly-store-id";
const IDENTITY_READS: usize = 10;
const IDENTITY_WAIT: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, Default)]
pub struct PutResult {
    pub ok: bool,
    pub provider: String,
    pub key: String,
    pub size_bytes: usize,
    pub url: String,
    pub error: String,
}

impl PutResult {
    fn failed(provider: &str, error: impl Into<String>) -> Self {
        Self {
            provider: provider.to_owned(),
            error: error.into(),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct GetResult {
    pub ok: bool,
    pub found: bool,
    pub body: Vec<u8>,
    pub error: String,
}

/// The run or the trigger event that a file is deleted with.
pub enum Owner<'a> {
    Run(&'a str),
    TriggerEvent(&'a str),
}

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_default()
}

pub fn configured() -> bool {
    objectstore_configured(&|name: &str| std::env::var(name).ok())
}

pub fn provider() -> &'static str {
    let set = |name: &str| !env(name).is_empty();
    match env("JANUSLY_OBJECT_STORE_PROVIDER")
        .to_ascii_lowercase()
        .as_str()
    {
        "s3" if set("JANUSLY_OBJECT_STORE_BUCKET") => "s3",
        "local" if set("JANUSLY_OBJECT_STORE_LOCAL_DIR") => "local",
        _ => "noop",
    }
}

/// A key is stored exactly as given: a normalized one can belong to another tenant.
pub fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && !key.contains("..")
        && !key.contains(['\\', '\0'])
        && key.split('/').all(|part| !part.is_empty() && part != ".")
}

pub async fn put(key: &str, body: &[u8], content_type: &str) -> PutResult {
    let provider = provider();
    if !valid_key(key) || body.is_empty() {
        return PutResult::failed(provider, "object store key or body invalid");
    }
    let content_type = if content_type.is_empty() {
        "application/octet-stream"
    } else {
        content_type
    };
    let stored = match provider {
        "local" => {
            let (key, body) = (key.to_owned(), body.to_vec());
            blocking(move || local_put(&key, &body)).await
        }
        "s3" => s3_put(key, body, content_type).await,
        _ => Err(NOT_CONFIGURED.to_owned()),
    };
    match stored {
        Ok(url) => PutResult {
            ok: true,
            provider: provider.to_owned(),
            key: key.to_owned(),
            size_bytes: body.len(),
            url,
            error: String::new(),
        },
        Err(error) => PutResult::failed(provider, error),
    }
}

/// Records the object before the upload, so retention can delete it with its
/// owner. `Err` means it could not be recorded and nothing was uploaded.
pub async fn put_owned(
    pool: &PgPool,
    org_id: &str,
    owner: Owner<'_>,
    key: &str,
    body: &[u8],
    content_type: &str,
) -> Result<PutResult, String> {
    if !configured() || body.is_empty() || !valid_key(key) {
        return Ok(put(key, body, content_type).await);
    }
    let location = locate(true).await.map_err(|(_, problem)| problem)?;
    let (run_id, event_id) = match owner {
        Owner::Run(id) => (Some(id), None),
        Owner::TriggerEvent(id) => (None, Some(id)),
    };
    janusly_db::trigger_ingest::insert_stored_object(
        pool,
        &Uuid::new_v4().to_string(),
        org_id,
        run_id,
        event_id,
        provider(),
        &location,
        key,
    )
    .await
    .map_err(|err| format!("stored object could not be recorded: {err}"))?;
    Ok(put(key, body, content_type).await)
}

pub async fn get(key: &str, max_bytes: usize) -> GetResult {
    let read = if valid_key(key) {
        match provider() {
            "local" => {
                let key = key.to_owned();
                blocking(move || local_get(&key, max_bytes)).await
            }
            "s3" => s3_get(key, max_bytes).await,
            _ => Err(NOT_CONFIGURED.to_owned()),
        }
    } else {
        Err("object store key invalid".to_owned())
    };
    match read {
        Ok(body) => GetResult {
            ok: true,
            found: body.is_some(),
            body: body.unwrap_or_default(),
            error: String::new(),
        },
        Err(error) => GetResult {
            error,
            ..GetResult::default()
        },
    }
}

/// Removes one object from the store that `location` names; one already gone is
/// a success. Errors never contain the key, because keys contain filenames.
pub async fn delete(location: &str, key: &str) -> Result<(), String> {
    match provider() {
        "noop" => Err("object store not configured".to_owned()),
        _ if !valid_key(key) => Err("object store key invalid".to_owned()),
        "s3" => s3_delete(key).await,
        _ => {
            let key = key.to_owned();
            blocking(move || local_delete(&key)).await?;
            // A missing file proves nothing in another folder, for example the
            // empty one that an unmounted volume leaves behind.
            match locate(false).await {
                Ok(active) if active == location => Ok(()),
                _ => Err("object store folder is not the one that holds the object".to_owned()),
            }
        }
    }
}

/// Names the active store without credentials. `create` gives a local folder
/// its identity on first use. When only that identity is missing, the error
/// carries the folder's prefix.
pub async fn locate(create: bool) -> Result<String, (String, String)> {
    let plain = |problem: String| (String::new(), problem);
    match provider() {
        "local" => {
            let located = tokio::task::spawn_blocking(move || local_location(create)).await;
            located.unwrap_or_else(|_| Err(plain("object store root unavailable".to_owned())))
        }
        "s3" => S3Config::load()
            .and_then(|cfg| cfg.location())
            .map_err(plain),
        _ => Err(plain("object store not configured".to_owned())),
    }
}

/* ------------------------------ Local folder ------------------------------ */

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|_| Err("object store task failed".to_owned()))
}

fn local_root() -> Result<PathBuf, String> {
    std::path::absolute(env("JANUSLY_OBJECT_STORE_LOCAL_DIR"))
        .map_err(|_| "object store root unavailable".to_owned())
}

/// The real path of the key's folder; a symlink may not lead out of the root.
fn resolve_parent(root: &Path, key: &str) -> Result<Option<PathBuf>, String> {
    let root = root
        .canonicalize()
        .map_err(|_| "object store root unavailable".to_owned())?;
    let parent = root.join(key).parent().map(Path::canonicalize);
    match parent {
        Some(Ok(parent)) if parent.starts_with(&root) => Ok(Some(parent)),
        Some(Ok(_)) => Err("object store key escapes the root".to_owned()),
        Some(Err(err)) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        _ => Err("object store path unavailable".to_owned()),
    }
}

fn file_name(key: &str) -> &str {
    key.rsplit('/').next().unwrap_or(key)
}

fn local_put(key: &str, body: &[u8]) -> Result<String, String> {
    let root = local_root()?;
    if let Some(parent) = root.join(key).parent() {
        std::fs::create_dir_all(parent).map_err(|_| "object store mkdir failed".to_owned())?;
    }
    let parent =
        resolve_parent(&root, key)?.ok_or_else(|| "object store root unavailable".to_owned())?;
    let target = parent.join(file_name(key));
    atomic_write(&target, body).map_err(|_| "object store write failed".to_owned())?;
    Url::from_file_path(&target)
        .map(String::from)
        .map_err(|()| "object store root unavailable".to_owned())
}

/// Neither a reader nor a crash can see a truncated object.
fn atomic_write(target: &Path, body: &[u8]) -> io::Result<()> {
    let parent = target.parent().unwrap_or(Path::new("."));
    let temporary = parent.join(format!(".janusly-object-{}", Uuid::new_v4()));
    let written = (|| {
        let mut file = std::fs::File::create_new(&temporary)?;
        io::Write::write_all(&mut file, body)?;
        file.sync_all()?;
        std::fs::rename(&temporary, target)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    } else if let Ok(folder) = std::fs::File::open(parent) {
        let _ = folder.sync_all();
    }
    written
}

fn local_get(key: &str, max_bytes: usize) -> Result<Option<Vec<u8>>, String> {
    let failed = |_: io::Error| "object store read failed".to_owned();
    let root = match local_root()?.canonicalize() {
        // The first write creates the folder.
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        other => other.map_err(|_| "object store root unavailable".to_owned())?,
    };
    let source = match root.join(key).canonicalize() {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        other => other.map_err(failed)?,
    };
    if !source.starts_with(&root) {
        return Err("object store key escapes the root".to_owned());
    }
    let file = std::fs::File::open(source).map_err(failed)?;
    let mut body = Vec::new();
    io::Read::read_to_end(&mut io::Read::take(file, max_bytes as u64 + 1), &mut body)
        .map_err(failed)?;
    if body.len() > max_bytes {
        return Err("object exceeds the read limit".to_owned());
    }
    Ok(Some(body))
}

fn local_delete(key: &str) -> Result<(), String> {
    let failed = || "object store delete failed".to_owned();
    let Some(parent) = resolve_parent(&local_root()?, key)? else {
        return Ok(());
    };
    let target = parent.join(file_name(key));
    match std::fs::symlink_metadata(&target) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Ok(info) if !info.is_dir() => {}
        _ => return Err(failed()),
    }
    match std::fs::remove_file(&target) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(failed()),
        _ => Ok(()),
    }
}

/// `<absolute folder>#<identity>`.
fn local_location(create: bool) -> Result<String, (String, String)> {
    let root = local_root().map_err(|problem| (String::new(), problem))?;
    let prefix = format!("{}#", root.display());
    let mut identity = read_identity(&root);
    if create && matches!(&identity, Err(err) if err.kind() == io::ErrorKind::NotFound) {
        identity = create_identity(&root).and_then(|()| read_identity(&root));
    }
    match identity {
        Ok(id) => Ok(format!("{prefix}{id}")),
        Err(err) => Err((
            prefix,
            format!("object store folder has no usable identity: {err}"),
        )),
    }
}

fn read_identity(root: &Path) -> io::Result<Uuid> {
    for read in 1.. {
        let raw = std::fs::read_to_string(root.join(IDENTITY_FILE))?;
        match Uuid::parse_str(raw.trim()) {
            Ok(id) => return Ok(id),
            // Another instance may still be writing it.
            Err(_) if read < IDENTITY_READS => std::thread::sleep(IDENTITY_WAIT),
            Err(_) => break,
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        format!("{IDENTITY_FILE} is empty or damaged and must be repaired"),
    ))
}

/// Never replaces an identity that another instance created first: files may
/// already be recorded under it.
fn create_identity(root: &Path) -> io::Result<()> {
    std::fs::create_dir_all(root)?;
    let candidate = Uuid::new_v4().to_string();
    let temporary = root.join(format!("{IDENTITY_FILE}-{candidate}"));
    atomic_write(&temporary, candidate.as_bytes())?;
    let identity = root.join(IDENTITY_FILE);
    let linked = std::fs::hard_link(&temporary, &identity);
    let _ = std::fs::remove_file(&temporary);
    let exists = |err: &io::Error| err.kind() == io::ErrorKind::AlreadyExists;
    match linked {
        Ok(()) => return Ok(()),
        Err(err) if exists(&err) => return Ok(()),
        Err(_) => {}
    }
    // Mounted filesystems without hard links.
    let mut file = match std::fs::File::create_new(&identity) {
        Err(err) if exists(&err) => return Ok(()),
        other => other?,
    };
    if let Err(err) = io::Write::write_all(&mut file, candidate.as_bytes()) {
        let _ = std::fs::remove_file(&identity);
        return Err(err);
    }
    file.sync_all()
}

/* ------------------------------- S3 SigV4 --------------------------------- */

/// The endpoint is operator configuration, not workflow input, so it may be
/// private. A signed request names one URL: a redirect must not replay it.
static S3_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(S3_TIMEOUT)
        .build()
        .expect("s3 client")
});

static S3_ERROR_CODE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("<Code>([A-Za-z0-9]{1,64})</Code>").unwrap());

struct S3Config {
    bucket: String,
    region: String,
    endpoint: String,
    public_base_url: String,
    access_key: String,
    secret_key: String,
    presign_ttl: u32,
}

impl S3Config {
    fn load() -> Result<Self, String> {
        let trimmed = |name: &str| env(name).trim_end_matches('/').to_owned();
        let cfg = Self {
            bucket: env("JANUSLY_OBJECT_STORE_BUCKET"),
            region: Some(env("JANUSLY_OBJECT_STORE_REGION"))
                .filter(|region| !region.is_empty())
                .unwrap_or_else(|| "us-east-1".to_owned()),
            endpoint: trimmed("JANUSLY_OBJECT_STORE_ENDPOINT"),
            public_base_url: trimmed("JANUSLY_OBJECT_STORE_PUBLIC_BASE_URL"),
            access_key: env("AWS_ACCESS_KEY_ID"),
            secret_key: env("AWS_SECRET_ACCESS_KEY"),
            presign_ttl: env("JANUSLY_OBJECT_STORE_PRESIGN_TTL_SECONDS")
                .parse()
                .ok()
                .filter(|ttl| (1..=604_800).contains(ttl))
                .unwrap_or(3600),
        };
        if cfg.access_key.is_empty() || cfg.secret_key.is_empty() {
            return Err(
                "S3 credentials missing: set AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY"
                    .to_owned(),
            );
        }
        Ok(cfg)
    }

    /// Origin, host and encoded path: path-style against a custom endpoint,
    /// virtual-host style against AWS.
    fn object_url(&self, key: &str) -> Result<(String, String, String), String> {
        if self.endpoint.is_empty() {
            let host = format!("{}.s3.{}.amazonaws.com", self.bucket, self.region);
            let path = uri_encode(&format!("/{key}"), false);
            return Ok((format!("https://{host}"), host, path));
        }
        let invalid = || "invalid object store endpoint".to_owned();
        let parsed = Url::parse(&self.endpoint).map_err(|_| invalid())?;
        let host = parsed.host_str().ok_or_else(invalid)?;
        let host = match parsed.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_owned(),
        };
        let path = uri_encode(&format!("/{}/{key}", self.bucket), false);
        Ok((format!("{}://{host}", parsed.scheme()), host, path))
    }

    /// AWS bucket names are global, so the region stays out.
    fn location(&self) -> Result<String, String> {
        if self.endpoint.is_empty() {
            return Ok(format!("amazonaws.com/{}", self.bucket));
        }
        let (_, host, _) = self.object_url("")?;
        Ok(format!("{}/{}", host.to_lowercase(), self.bucket))
    }

    fn scope(&self, at: DateTime<Utc>) -> String {
        format!("{}/{}/s3/aws4_request", at.format("%Y%m%d"), self.region)
    }

    fn sign(&self, at: DateTime<Utc>, canonical_request: &str) -> String {
        let to_sign = format!(
            "AWS4-HMAC-SHA256\n{}\n{}\n{}",
            amz_date(at),
            self.scope(at),
            hex::encode(Sha256::digest(canonical_request))
        );
        let date = at.format("%Y%m%d").to_string();
        let mut key = format!("AWS4{}", self.secret_key).into_bytes();
        for part in [&date, &self.region, "s3", "aws4_request", &to_sign] {
            key = hmac_sha256(&key, part.as_bytes());
        }
        hex::encode(key)
    }

    fn access_url(&self, key: &str, at: DateTime<Utc>) -> Result<String, String> {
        if !self.public_base_url.is_empty() {
            return Ok(format!(
                "{}/{}",
                self.public_base_url,
                uri_encode(key, false)
            ));
        }
        let (origin, host, path) = self.object_url(key)?;
        let query = [
            ("X-Amz-Algorithm", "AWS4-HMAC-SHA256".to_owned()),
            (
                "X-Amz-Credential",
                format!("{}/{}", self.access_key, self.scope(at)),
            ),
            ("X-Amz-Date", amz_date(at)),
            ("X-Amz-Expires", self.presign_ttl.to_string()),
            ("X-Amz-SignedHeaders", "host".to_owned()),
        ]
        .map(|(name, value)| format!("{name}={}", uri_encode(&value, true)))
        .join("&");
        let signature = self.sign(
            at,
            &format!("GET\n{path}\n{query}\nhost:{host}\n\nhost\nUNSIGNED-PAYLOAD"),
        );
        Ok(format!(
            "{origin}{path}?{query}&X-Amz-Signature={signature}"
        ))
    }
}

fn amz_date(at: DateTime<Utc>) -> String {
    at.format("%Y%m%dT%H%M%SZ").to_string()
}

fn hmac_sha256(key: &[u8], message: &[u8]) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("hmac key");
    mac.update(message);
    mac.finalize().into_bytes().to_vec()
}

fn uri_encode(value: &str, encode_slash: bool) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            b'/' if !encode_slash => out.push('/'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

async fn s3_send(
    cfg: &S3Config,
    method: Method,
    key: &str,
    body: &[u8],
    content_type: &str,
) -> Result<reqwest::Response, String> {
    let (origin, host, path) = cfg.object_url(key)?;
    let now = Utc::now();
    let payload_hash = hex::encode(Sha256::digest(body));
    let mut headers = vec![
        ("host", host),
        ("x-amz-content-sha256", payload_hash.clone()),
        ("x-amz-date", amz_date(now)),
    ];
    if !content_type.is_empty() {
        headers.insert(0, ("content-type", content_type.trim().to_owned()));
    }
    let canonical: String = headers.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
    let names: Vec<&str> = headers.iter().map(|(name, _)| *name).collect();
    let names = names.join(";");
    let signature = cfg.sign(
        now,
        &format!("{method}\n{path}\n\n{canonical}\n{names}\n{payload_hash}"),
    );
    // The path goes out as it was signed: a "?" or "%" in a filename would
    // otherwise address another key.
    let mut request = S3_CLIENT.request(method, format!("{origin}{path}"));
    for (name, value) in headers.into_iter().filter(|(name, _)| *name != "host") {
        request = request.header(name, value);
    }
    request
        .header(
            "authorization",
            format!(
                "AWS4-HMAC-SHA256 Credential={}/{}, SignedHeaders={names}, Signature={signature}",
                cfg.access_key,
                cfg.scope(now)
            ),
        )
        .body(body.to_vec())
        .send()
        .await
        .map_err(|err| {
            if err.is_timeout() {
                "timeout".to_owned()
            } else {
                "connection failed".to_owned()
            }
        })
}

async fn read_limited(response: &mut reqwest::Response, limit: usize) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    while body.len() < limit {
        match response.chunk().await {
            Ok(Some(chunk)) => body.extend_from_slice(&chunk),
            Ok(None) => break,
            Err(_) => return Err("s3 body read failed".to_owned()),
        }
    }
    body.truncate(limit);
    Ok(body)
}

/// The status and the S3 code only: a response body can repeat the key.
async fn s3_error_code(response: &mut reqwest::Response) -> String {
    let raw = read_limited(response, 4096).await.unwrap_or_default();
    S3_ERROR_CODE
        .captures(&String::from_utf8_lossy(&raw))
        .map_or_else(|| "no error code".to_owned(), |found| found[1].to_owned())
}

async fn s3_put(key: &str, body: &[u8], content_type: &str) -> Result<String, String> {
    let cfg = S3Config::load()?;
    let mut response = s3_send(&cfg, Method::PUT, key, body, content_type)
        .await
        .map_err(|problem| format!("s3 put failed: {problem}"))?;
    if !response.status().is_success() {
        let status = response.status().as_u16();
        let code = s3_error_code(&mut response).await;
        return Err(format!("s3 put status {status}: {code}"));
    }
    cfg.access_url(key, Utc::now())
}

async fn s3_get(key: &str, max_bytes: usize) -> Result<Option<Vec<u8>>, String> {
    let cfg = S3Config::load()?;
    let mut response = s3_send(&cfg, Method::GET, key, &[], "")
        .await
        .map_err(|problem| format!("s3 get failed: {problem}"))?;
    if !response.status().is_success() {
        let status = response.status().as_u16();
        let code = s3_error_code(&mut response).await;
        // A missing bucket also answers 404, and a sheet must not restart empty.
        if status == 404 && code != "NoSuchBucket" {
            return Ok(None);
        }
        return Err(format!("s3 get status {status}: {code}"));
    }
    let body = read_limited(&mut response, max_bytes + 1).await?;
    if body.len() > max_bytes {
        return Err("object exceeds the read limit".to_owned());
    }
    Ok(Some(body))
}

async fn s3_delete(key: &str) -> Result<(), String> {
    let cfg = S3Config::load()?;
    let mut response = s3_send(&cfg, Method::DELETE, key, &[], "")
        .await
        .map_err(|problem| format!("s3 delete failed: {problem}"))?;
    if response.status().is_success() {
        return Ok(());
    }
    let status = response.status().as_u16();
    match s3_error_code(&mut response).await.as_str() {
        "NoSuchKey" if status == 404 => Ok(()),
        code => Err(format!("s3 delete status {status}: {code}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_never_normalized() {
        for key in ["orgs/a/pdf/x.pdf", "a", "orgs/a/año 1?.pdf"] {
            assert!(valid_key(key), "{key}");
        }
        for key in ["", "/a", "a//b", "a/", "a/./b", "a/../b", "a\\b"] {
            assert!(!valid_key(key), "{key}");
        }
    }

    #[test]
    fn presigned_urls_match_the_aws_reference() {
        // The GET object example of the AWS Signature Version 4 documentation.
        let cfg = S3Config {
            bucket: "examplebucket".to_owned(),
            region: "us-east-1".to_owned(),
            endpoint: "https://examplebucket.s3.amazonaws.com".to_owned(),
            public_base_url: String::new(),
            access_key: "AKIAIOSFODNN7EXAMPLE".to_owned(),
            secret_key: ["wJalrXUtnFEMI", "K7MDENG", "bPxRfiCYEXAMPLEKEY"].join("/"),
            presign_ttl: 86_400,
        };
        let at = DateTime::parse_from_rfc3339("2013-05-24T00:00:00Z")
            .unwrap()
            .to_utc();
        let request = "GET\n/test.txt\nX-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKIAIOSFODNN7EXAMPLE%2F20130524%2Fus-east-1%2Fs3%2Faws4_request&X-Amz-Date=20130524T000000Z&X-Amz-Expires=86400&X-Amz-SignedHeaders=host\nhost:examplebucket.s3.amazonaws.com\n\nhost\nUNSIGNED-PAYLOAD";
        assert_eq!(
            cfg.sign(at, request),
            "aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404"
        );
        let url = cfg.access_url("a b?.pdf", at).unwrap();
        assert!(
            url.starts_with("https://examplebucket.s3.amazonaws.com/examplebucket/a%20b%3F.pdf?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKIAIOSFODNN7EXAMPLE%2F20130524%2Fus-east-1"),
            "{url}"
        );
    }
}
