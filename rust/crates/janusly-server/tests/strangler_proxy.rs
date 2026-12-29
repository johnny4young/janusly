use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::header;
use axum::http::{Method, Request, Response, StatusCode};
use axum::routing::get;
use axum::Router;
use bytes::Bytes;
use http_body_util::BodyExt;
use janusly_core::headers::{BrowserHeadersPolicy, ALLOW_HEADERS_VALUE, ALLOW_METHODS_VALUE, EXPOSE_HEADERS_VALUE, X_REQUEST_ID};
use janusly_server::proxy::ReverseProxy;
use janusly_server::routes::status_page::StatusPageCache;
use janusly_server::routes::system_ops::QueueHealthCache;
use janusly_server::stream_hub::StreamHub;
use janusly_server::{build_router, AppState, ReadinessProbe, DEFAULT_READINESS_TIMEOUT};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};
use tower::ServiceExt;
use url::Url;

fn test_state(
    headers_policy: BrowserHeadersPolicy,
    readiness_probe: Option<ReadinessProbe>,
    readiness_timeout: Duration,
    proxy: Option<ReverseProxy>,
) -> AppState {
    let (_tx, shutdown_rx) = watch::channel(false);
    AppState {
        headers_policy,
        readiness_probe,
        readiness_timeout,
        proxy,
        auth: None,
        master_keys: None,
        limiter: None,
        status_pages: StatusPageCache::new(),
        queue_health: QueueHealthCache::new(),
        stream_hub: StreamHub::new(),
        shutdown_rx,
        web_dist: None,
    }
}

fn dev_policy() -> BrowserHeadersPolicy {
    let empty: HashMap<String, String> = HashMap::new();
    BrowserHeadersPolicy::load(|k| empty.get(k).cloned())
}

fn prod_policy(pairs: &[(&str, &str)]) -> BrowserHeadersPolicy {
    let mut map: HashMap<String, String> = pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    map.insert("JANUSLY_ENV".to_owned(), "production".to_owned());
    BrowserHeadersPolicy::load(|k| map.get(k).cloned())
}

async fn spawn_axum(router: Router) -> Url {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
    let addr = listener.local_addr().expect("local addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    Url::parse(&format!("http://{addr}")).expect("valid url")
}

#[tokio::test]
async fn healthz_and_readyz_match_operational_contract() {
    let ok_probe: ReadinessProbe = Arc::new(|| Box::pin(async { Ok(()) }));
    let app = build_router(test_state(
        dev_policy(),
        Some(ok_probe),
        DEFAULT_READINESS_TIMEOUT,
        None,
    ));

    for path in ["/healthz", "/readyz"] {
        let res = app
            .clone()
            .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.headers().get(header::CONTENT_TYPE).unwrap(), "application/json");
        assert_eq!(res.headers().get(header::CACHE_CONTROL).unwrap(), "no-store");
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&bytes[..], br#"{"ok":true}"#);
    }

    // Failing probe stays opaque.
    let fail_probe: ReadinessProbe =
        Arc::new(|| Box::pin(async { Err("postgres secret topology".to_owned()) }));
    let fail_app = build_router(test_state(
        dev_policy(),
        Some(fail_probe),
        DEFAULT_READINESS_TIMEOUT,
        None,
    ));
    let res = fail_app
        .oneshot(Request::builder().uri("/readyz").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(res.headers().get(header::CACHE_CONTROL).unwrap(), "no-store");
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&bytes[..], br#"{"ok":false}"#);

    // Missing probe fails closed.
    let closed_app = build_router(test_state(
        dev_policy(),
        None,
        DEFAULT_READINESS_TIMEOUT,
        None,
    ));
    let res = closed_app
        .oneshot(Request::builder().uri("/readyz").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);

    // Slow probe times out cleanly.
    let slow_probe: ReadinessProbe = Arc::new(|| {
        Box::pin(async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            Ok(())
        })
    });
    let timeout_app = build_router(test_state(
        dev_policy(),
        Some(slow_probe),
        Duration::from_millis(20),
        None,
    ));
    let started = Instant::now();
    let res = timeout_app
        .oneshot(Request::builder().uri("/readyz").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert!(started.elapsed() < Duration::from_millis(300));
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&bytes[..], br#"{"ok":false}"#);
}

#[tokio::test]
async fn preflight_options_answers_204_with_exact_cors_dict() {
    let app = build_router(test_state(
        dev_policy(),
        None,
        DEFAULT_READINESS_TIMEOUT,
        None,
    ));

    let res = app
        .oneshot(
            Request::builder()
                .method(Method::OPTIONS)
                .uri("/v1/runs")
                .header(header::ORIGIN, "http://localhost:5173")
                .header("x-request-id", "trace-preflight-1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    let h = res.headers();
    assert_eq!(h.get(header::ACCESS_CONTROL_ALLOW_ORIGIN).unwrap(), "http://localhost:5173");
    assert_eq!(h.get(header::ACCESS_CONTROL_ALLOW_CREDENTIALS).unwrap(), "true");
    assert_eq!(h.get(header::ACCESS_CONTROL_ALLOW_METHODS).unwrap(), ALLOW_METHODS_VALUE);
    assert_eq!(h.get(header::ACCESS_CONTROL_ALLOW_HEADERS).unwrap(), ALLOW_HEADERS_VALUE);
    assert_eq!(h.get(header::ACCESS_CONTROL_EXPOSE_HEADERS).unwrap(), EXPOSE_HEADERS_VALUE);
    assert_eq!(h.get(header::VARY).unwrap(), "Origin");
    assert_eq!(h.get(&X_REQUEST_ID).unwrap(), "trace-preflight-1");
    assert!(h.get(header::STRICT_TRANSPORT_SECURITY).is_none());
}

#[tokio::test]
async fn proxy_strips_duplicate_upstream_cors_and_forwards_request_id_and_cookies() {
    // Upstream simulates the Go binary wrapped in WithBrowserHeaders.
    let upstream = Router::new().route(
        "/v1/workflows",
        get(|req: Request<Body>| async move {
            let req_id = req
                .headers()
                .get("x-request-id")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            let host = req
                .headers()
                .get(header::HOST)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            let query = req.uri().query().unwrap_or("").to_owned();

            let body = serde_json::json!({
                "apiVersion": "v1",
                "requestId": req_id,
                "data": { "host": host, "query": query }
            });

            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/json")
                // Deliberately duplicate Go's CORS and security headers to prove stripping.
                .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "http://localhost:5173")
                .header(header::ACCESS_CONTROL_ALLOW_CREDENTIALS, "true")
                .header(header::VARY, "Origin")
                .header(header::X_FRAME_OPTIONS, "DENY")
                .header("x-janusly-truncated", "true")
                .header(header::SET_COOKIE, "janusly_session=tok1; Path=/; HttpOnly")
                .body(Body::from(body.to_string()))
                .unwrap()
        }),
    );

    let upstream_url = spawn_axum(upstream).await;
    let app = build_router(test_state(
        dev_policy(),
        None,
        DEFAULT_READINESS_TIMEOUT,
        Some(ReverseProxy::new(upstream_url)),
    ));

    let res = app
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/v1/workflows?limit=25")
                .header(header::HOST, "app.janusly.local:3001")
                .header(header::ORIGIN, "http://localhost:5173")
                .header("x-request-id", "trace-proxy-42")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(res.status(), StatusCode::OK);
    let h = res.headers();
    assert_eq!(h.get_all(header::ACCESS_CONTROL_ALLOW_ORIGIN).iter().count(), 1);
    assert_eq!(h.get_all(header::ACCESS_CONTROL_ALLOW_CREDENTIALS).iter().count(), 1);
    assert_eq!(h.get_all(header::VARY).iter().count(), 1);
    assert_eq!(h.get_all(header::X_FRAME_OPTIONS).iter().count(), 1);
    assert_eq!(h.get(&X_REQUEST_ID).unwrap(), "trace-proxy-42");
    assert_eq!(h.get("x-janusly-truncated").unwrap(), "true");
    assert_eq!(
        h.get(header::SET_COOKIE).unwrap(),
        "janusly_session=tok1; Path=/; HttpOnly"
    );

    let payload: serde_json::Value =
        serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(payload["requestId"], "trace-proxy-42");
    assert_eq!(payload["data"]["host"], "app.janusly.local:3001");
    assert_eq!(payload["data"]["query"], "limit=25");
}

#[tokio::test]
async fn proxy_streams_sse_frames_without_buffering() {
    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(4);
    let rx_slot = Arc::new(tokio::sync::Mutex::new(Some(rx)));

    let upstream = Router::new().route(
        "/runs/run-1/stream",
        get(move || {
            let rx_slot = Arc::clone(&rx_slot);
            async move {
                let mut guard = rx_slot.lock().await;
                let rx = guard.take().expect("single stream test call");
                let stream = async_stream_body(rx);
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .header(header::CACHE_CONTROL, "no-cache")
                    .body(stream)
                    .unwrap()
            }
        }),
    );

    let upstream_url = spawn_axum(upstream).await;
    let front_door_url = spawn_axum(build_router(test_state(
        prod_policy(&[("JANUSLY_WEB_BASE_URL", "https://app.janusly.example")]),
        None,
        DEFAULT_READINESS_TIMEOUT,
        Some(ReverseProxy::new(upstream_url)),
    )))
    .await;

    tx.send(Ok(Bytes::from_static(b"retry: 3000\n\n")))
        .await
        .unwrap();

    // Connect over real HTTP/1.1 to verify streaming delivery BEFORE upstream closes.
    let client: hyper_util::client::legacy::Client<_, Body> =
        hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new())
            .build(hyper_util::client::legacy::connect::HttpConnector::new());
    let req = Request::builder()
        .method(Method::GET)
        .uri(format!("{front_door_url}runs/run-1/stream"))
        .header(header::ORIGIN, "https://app.janusly.example")
        .body(Body::empty())
        .unwrap();

    let mut res = tokio::time::timeout(Duration::from_secs(3), client.request(req))
        .await
        .expect("headers should arrive while stream is still open")
        .unwrap();

    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        res.headers().get(header::STRICT_TRANSPORT_SECURITY).unwrap(),
        "max-age=31536000; includeSubDomains"
    );

    let first = tokio::time::timeout(Duration::from_secs(2), res.body_mut().frame())
        .await
        .expect("first SSE chunk must arrive before stream closes")
        .unwrap()
        .unwrap()
        .into_data()
        .unwrap();
    assert_eq!(&first[..], b"retry: 3000\n\n");

    tx.send(Ok(Bytes::from_static(b"event: run-event\ndata: {\"seq\":1}\n\n")))
        .await
        .unwrap();
    drop(tx);

    let second = tokio::time::timeout(Duration::from_secs(2), res.body_mut().frame())
        .await
        .expect("second SSE chunk must stream through")
        .unwrap()
        .unwrap()
        .into_data()
        .unwrap();
    assert_eq!(&second[..], b"event: run-event\ndata: {\"seq\":1}\n\n");
}

struct ChannelBody {
    rx: mpsc::Receiver<Result<Bytes, std::io::Error>>,
}

impl hyper::body::Body for ChannelBody {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<hyper::body::Frame<Self::Data>, Self::Error>>> {
        match self.rx.poll_recv(cx) {
            std::task::Poll::Ready(Some(Ok(bytes))) => {
                std::task::Poll::Ready(Some(Ok(hyper::body::Frame::data(bytes))))
            }
            std::task::Poll::Ready(Some(Err(err))) => std::task::Poll::Ready(Some(Err(err))),
            std::task::Poll::Ready(None) => std::task::Poll::Ready(None),
            std::task::Poll::Pending => std::task::Poll::Pending,
        }
    }
}

fn async_stream_body(rx: mpsc::Receiver<Result<Bytes, std::io::Error>>) -> Body {
    Body::new(ChannelBody { rx })
}

#[tokio::test]
async fn supabase_verifier_refuses_redirects_and_caches_valid_users() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use janusly_server::supabase::SupabaseVerifier;

    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&hits);

    let mock_supabase = Router::new()
        .route(
            "/ok/auth/v1/user",
            get(move |req: Request<Body>| {
                let hits = Arc::clone(&hits_clone);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    assert_eq!(req.headers().get("apikey").unwrap(), "srv-key");
                    assert_eq!(req.headers().get(header::AUTHORIZATION).unwrap(), "Bearer tok-1");
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(r#"{"id":"u-1","email":"Alice@Example.com"}"#))
                        .unwrap()
                }
            }),
        )
        .route(
            "/redir/auth/v1/user",
            get(|| async {
                Response::builder()
                    .status(StatusCode::FOUND)
                    .header(header::LOCATION, "https://attacker.example/steal")
                    .body(Body::empty())
                    .unwrap()
            }),
        );

    let base = spawn_axum(mock_supabase).await;
    let verifier = SupabaseVerifier::new();

    // Redirects must be rejected outright without following Location.
    let redir_url = format!("{}redir", base.as_str());
    assert!(verifier.verify(&redir_url, "srv-key", "tok-1").await.is_none());

    // Valid response lowercases email and caches across repeated lookups.
    let ok_url = format!("{}ok", base.as_str());
    let u1 = verifier.verify(&ok_url, "srv-key", "tok-1").await.unwrap();
    let u2 = verifier.verify(&ok_url, "srv-key", "tok-1").await.unwrap();
    assert_eq!(u1.user_id, "u-1");
    assert_eq!(u1.email, "alice@example.com");
    assert_eq!(u2.user_id, "u-1");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}
