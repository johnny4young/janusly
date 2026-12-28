use std::collections::HashSet;
use std::time::Duration;

use axum::body::Body;
use axum::http::header::{self, HeaderName, HeaderValue};
use axum::http::{HeaderMap, Request, Response, StatusCode, Uri};
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use janusly_core::headers::X_REQUEST_ID;
use url::Url;

const HOP_BY_HOP_HEADERS: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailers",
    "transfer-encoding",
    "upgrade",
];

#[derive(Clone)]
pub struct ReverseProxy {
    client: Client<HttpConnector, Body>,
    upstream_base: Url,
}

impl ReverseProxy {
    pub fn new(upstream_base: Url) -> Self {
        let mut connector = HttpConnector::new();
        connector.enforce_http(true);
        connector.set_nodelay(true);
        connector.set_connect_timeout(Some(Duration::from_secs(5)));

        let client = Client::builder(TokioExecutor::new())
            .pool_idle_timeout(Duration::from_secs(90))
            .build(connector);

        Self {
            client,
            upstream_base,
        }
    }

    pub async fn probe_readyz(&self) -> Result<(), String> {
        let uri = self.build_upstream_uri("/readyz", None)?;
        let req = Request::builder()
            .method(http::Method::GET)
            .uri(uri)
            .body(Body::empty())
            .map_err(|e| format!("build readyz request: {e}"))?;
        let res = self
            .client
            .request(req)
            .await
            .map_err(|e| format!("upstream readyz: {e}"))?;
        if res.status() == StatusCode::OK {
            Ok(())
        } else {
            Err(format!("upstream readyz returned {}", res.status()))
        }
    }

    pub async fn forward(&self, req: Request<Body>, request_id: &str) -> Response<Body> {
        let path_and_query = req.uri().path_and_query();
        let path = path_and_query.map(|pq| pq.path()).unwrap_or("/");
        let query = path_and_query.and_then(|pq| pq.query());
        let is_v1 = path.starts_with("/v1/");

        let upstream_uri = match self.build_upstream_uri(path, query) {
            Ok(uri) => uri,
            Err(_) => return opaque_upstream_error(is_v1, request_id),
        };

        let (mut parts, body) = req.into_parts();
        strip_hop_by_hop_headers(&mut parts.headers);
        if let Ok(val) = HeaderValue::from_str(request_id) {
            parts.headers.insert(X_REQUEST_ID.clone(), val);
        }
        parts.uri = upstream_uri;
        // HTTP/1.1 loopback proxy: clear HTTP/2 pseudo-version if any.
        parts.version = http::Version::HTTP_11;

        let upstream_req = Request::from_parts(parts, body);
        let upstream_res = match self.client.request(upstream_req).await {
            Ok(res) => res,
            Err(err) => {
                tracing::warn!(error = %err, request_id = %request_id, "upstream proxy request failed");
                return opaque_upstream_error(is_v1, request_id);
            }
        };

        let (mut res_parts, incoming_body) = upstream_res.into_parts();
        strip_hop_by_hop_headers(&mut res_parts.headers);

        // Stream the upstream body directly without buffering so SSE and long-polls stay live.
        Response::from_parts(res_parts, Body::new(incoming_body))
    }

    fn build_upstream_uri(&self, path: &str, query: Option<&str>) -> Result<Uri, String> {
        let scheme = self.upstream_base.scheme();
        let host = self
            .upstream_base
            .host_str()
            .ok_or_else(|| "upstream missing host".to_owned())?;
        let authority = match self.upstream_base.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_owned(),
        };
        let normalized_path = if path.starts_with('/') {
            path.to_owned()
        } else {
            format!("/{path}")
        };
        let full = match query {
            Some(q) => format!("{scheme}://{authority}{normalized_path}?{q}"),
            None => format!("{scheme}://{authority}{normalized_path}"),
        };
        full.parse::<Uri>()
            .map_err(|e| format!("invalid upstream uri: {e}"))
    }
}

fn strip_hop_by_hop_headers(headers: &mut HeaderMap) {
    let mut dynamic_hop: HashSet<String> = HashSet::new();
    for val in headers.get_all(header::CONNECTION) {
        if let Ok(raw) = val.to_str() {
            for token in raw.split(',') {
                let name = token.trim().to_ascii_lowercase();
                if !name.is_empty() {
                    dynamic_hop.insert(name);
                }
            }
        }
    }

    for name in HOP_BY_HOP_HEADERS {
        headers.remove(*name);
    }
    for name in dynamic_hop {
        if let Ok(header_name) = HeaderName::from_bytes(name.as_bytes()) {
            headers.remove(header_name);
        }
    }
}

fn opaque_upstream_error(is_v1: bool, request_id: &str) -> Response<Body> {
    let payload = if is_v1 {
        serde_json::json!({
            "apiVersion": "v1",
            "requestId": request_id,
            "error": {
                "code": "upstream_unavailable",
                "message": "Upstream unavailable"
            }
        })
    } else {
        serde_json::json!({
            "error": {
                "code": "upstream_unavailable",
                "message": "Upstream unavailable"
            }
        })
    };

    Response::builder()
        .status(StatusCode::BAD_GATEWAY)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from(payload.to_string()))
        .expect("static 502 response must build")
}
