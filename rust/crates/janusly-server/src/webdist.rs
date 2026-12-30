//! Single-binary static frontend handler (`web/dist`) with immutable `/assets/` cache headers,
//! `no-cache` SPA shell, `.br`/`.gz` pre-compressed sibling negotiation, ETag/304 handling,
//! and strict `/api`, `/internal`, `/v1` non-fallback boundaries.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Body;
use axum::http::header::{self, HeaderValue};
use axum::http::{HeaderMap, Method, Request, Response, StatusCode};
use janusly_core::system_ops::{etag_matches_if_none_match, negotiate_encoding, strong_etag};

include!(concat!(env!("OUT_DIR"), "/embedded_webdist.rs"));

#[derive(Clone)]
struct EncodedBlob {
    bytes: Arc<[u8]>,
    etag: String,
}

#[derive(Clone)]
struct IndexedAsset {
    identity: EncodedBlob,
    content_type: &'static str,
    br: Option<EncodedBlob>,
    gzip: Option<EncodedBlob>,
}

#[derive(Clone)]
pub struct WebDist {
    assets: Arc<HashMap<String, IndexedAsset>>,
}

fn pinned_content_type(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".html") {
        "text/html; charset=utf-8"
    } else if lower.ends_with(".js") || lower.ends_with(".mjs") {
        "text/javascript; charset=utf-8"
    } else if lower.ends_with(".css") {
        "text/css; charset=utf-8"
    } else if lower.ends_with(".json") || lower.ends_with(".map") {
        "application/json"
    } else if lower.ends_with(".svg") {
        "image/svg+xml"
    } else if lower.ends_with(".txt") {
        "text/plain; charset=utf-8"
    } else if lower.ends_with(".webmanifest") {
        "application/manifest+json"
    } else if lower.ends_with(".woff2") {
        "font/woff2"
    } else if lower.ends_with(".xml") {
        "text/xml; charset=utf-8"
    } else if lower.ends_with(".png") {
        "image/png"
    } else if lower.ends_with(".ico") {
        "image/x-icon"
    } else {
        "application/octet-stream"
    }
}

fn is_compressible(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [
        ".css",
        ".html",
        ".js",
        ".json",
        ".map",
        ".mjs",
        ".svg",
        ".txt",
        ".webmanifest",
        ".xml",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}

fn collect_files(root: &Path, dir: &Path, out: &mut HashMap<String, Vec<u8>>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(root, &path, out);
        } else if path.is_file()
            && let Ok(rel) = path.strip_prefix(root)
            && let Ok(bytes) = std::fs::read(&path)
        {
            let key = rel.to_string_lossy().replace('\\', "/");
            out.insert(key, bytes);
        }
    }
}

impl WebDist {
    /// Discovers and indexes `web/dist` (from explicit `JANUSLY_WEB_DIST_DIR`,
    /// compile-time embedded assets, `./web/dist`, or `../web/dist`).
    /// Returns `None` when no dist assets are available.
    pub fn load_from_env_or_default() -> Option<Self> {
        if let Ok(explicit) = std::env::var("JANUSLY_WEB_DIST_DIR") {
            let trimmed = explicit.trim();
            if !trimmed.is_empty() {
                let dir = PathBuf::from(trimmed);
                if dir.join("index.html").is_file() {
                    return Some(Self::from_dir(&dir));
                }
            }
        }

        if let Some(embedded) = Self::from_embedded() {
            return Some(embedded);
        }

        for dir in [PathBuf::from("web/dist"), PathBuf::from("../web/dist")] {
            if dir.join("index.html").is_file() {
                return Some(Self::from_dir(&dir));
            }
        }
        None
    }

    pub fn from_embedded() -> Option<Self> {
        if EMBEDDED_WEB_DIST.is_empty() {
            return None;
        }
        let mut raw_files: HashMap<String, Vec<u8>> =
            HashMap::with_capacity(EMBEDDED_WEB_DIST.len());
        for (name, bytes) in EMBEDDED_WEB_DIST {
            raw_files.insert((*name).to_owned(), (*bytes).to_vec());
        }
        if !raw_files.contains_key("index.html") {
            return None;
        }
        Some(Self::from_raw_map(raw_files))
    }

    pub fn from_dir(root: &Path) -> Self {
        let mut raw_files: HashMap<String, Vec<u8>> = HashMap::new();
        collect_files(root, root, &mut raw_files);
        Self::from_raw_map(raw_files)
    }

    fn from_raw_map(raw_files: HashMap<String, Vec<u8>>) -> Self {
        let mut indexed: HashMap<String, IndexedAsset> = HashMap::new();
        for (name, bytes) in &raw_files {
            if name.ends_with(".br") || name.ends_with(".gz") {
                continue;
            }
            let identity = EncodedBlob {
                etag: strong_etag(bytes),
                bytes: Arc::from(bytes.as_slice()),
            };
            let (br, gzip) = if is_compressible(name) {
                let br = raw_files.get(&format!("{name}.br")).map(|b| EncodedBlob {
                    etag: strong_etag(b),
                    bytes: Arc::from(b.as_slice()),
                });
                let gz = raw_files.get(&format!("{name}.gz")).map(|b| EncodedBlob {
                    etag: strong_etag(b),
                    bytes: Arc::from(b.as_slice()),
                });
                (br, gz)
            } else {
                (None, None)
            };
            indexed.insert(
                name.clone(),
                IndexedAsset {
                    identity,
                    content_type: pinned_content_type(name),
                    br,
                    gzip,
                },
            );
        }

        Self {
            assets: Arc::new(indexed),
        }
    }

    pub fn serve(&self, req: &Request<Body>) -> Response<Body> {
        if *req.method() != Method::GET && *req.method() != Method::HEAD {
            return Response::builder()
                .status(StatusCode::METHOD_NOT_ALLOWED)
                .header(header::ALLOW, HeaderValue::from_static("GET, HEAD"))
                .body(Body::empty())
                .expect("405 response");
        }

        let path = req.uri().path();
        let trimmed = path.trim_start_matches('/');
        let name = if trimmed.is_empty() {
            "index.html"
        } else {
            trimmed
        };

        if let Some(asset) = self.assets.get(name) {
            let cache_control = if path.starts_with("/assets/") {
                "public, max-age=31536000, immutable"
            } else {
                "no-cache"
            };
            return serve_asset(req.method(), req.headers(), asset, cache_control);
        }

        // Undeclared API/internal namespaces must never fall back to the SPA HTML shell.
        let first_seg = name.split('/').next().unwrap_or("");
        if matches!(first_seg, "api" | "internal" | "v1") {
            return Response::builder()
                .status(StatusCode::NOT_FOUND)
                .header(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("text/plain; charset=utf-8"),
                )
                .body(Body::from("404 page not found\n"))
                .expect("404 response");
        }

        let Some(shell) = self.assets.get("index.html") else {
            return Response::builder()
                .status(StatusCode::NOT_FOUND)
                .body(Body::empty())
                .expect("404 response");
        };
        serve_asset(req.method(), req.headers(), shell, "no-cache")
    }
}

fn serve_asset(
    method: &Method,
    headers: &HeaderMap,
    asset: &IndexedAsset,
    cache_control: &'static str,
) -> Response<Body> {
    let mut available: Vec<&'static str> = Vec::new();
    if asset.br.is_some() {
        available.push("br");
    }
    if asset.gzip.is_some() {
        available.push("gzip");
    }
    let accept_enc = headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let chosen = negotiate_encoding(accept_enc, &available);

    let (blob, content_encoding) = match chosen {
        Some("br") => (asset.br.as_ref().unwrap_or(&asset.identity), Some("br")),
        Some("gzip") => (asset.gzip.as_ref().unwrap_or(&asset.identity), Some("gzip")),
        _ => (&asset.identity, None),
    };

    let if_none_match = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let mut builder = Response::builder()
        .header(
            header::CONTENT_TYPE,
            HeaderValue::from_static(asset.content_type),
        )
        .header(
            header::CACHE_CONTROL,
            HeaderValue::from_static(cache_control),
        )
        .header(
            header::ETAG,
            HeaderValue::from_str(&blob.etag).unwrap_or_else(|_| HeaderValue::from_static("\"\"")),
        );
    if !available.is_empty() {
        builder = builder.header(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    }
    if let Some(enc) = content_encoding {
        builder = builder.header(header::CONTENT_ENCODING, HeaderValue::from_static(enc));
    }

    if !if_none_match.is_empty() && etag_matches_if_none_match(if_none_match, &blob.etag) {
        return builder
            .status(StatusCode::NOT_MODIFIED)
            .body(Body::empty())
            .expect("304 response");
    }

    let body = if *method == Method::HEAD {
        Body::empty()
    } else {
        Body::from(blob.bytes.to_vec())
    };
    builder
        .status(StatusCode::OK)
        .header(header::CONTENT_LENGTH, HeaderValue::from(blob.bytes.len()))
        .body(body)
        .expect("200 static asset response")
}
