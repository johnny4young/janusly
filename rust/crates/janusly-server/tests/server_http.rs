use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::http::header;
use axum::http::{Method, Request, Response, StatusCode};
use axum::routing::get;
use http_body_util::BodyExt;
use janusly_core::headers::{
    ALLOW_HEADERS_VALUE, ALLOW_METHODS_VALUE, BrowserHeadersPolicy, EXPOSE_HEADERS_VALUE,
    X_REQUEST_ID,
};
use janusly_server::routes::status_page::StatusPageCache;
use janusly_server::routes::system_ops::QueueHealthCache;
use janusly_server::stream_hub::StreamHub;
use janusly_server::{AppState, DEFAULT_READINESS_TIMEOUT, ReadinessProbe, build_router};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tower::ServiceExt;
use url::Url;

fn test_state(
    headers_policy: BrowserHeadersPolicy,
    readiness_probe: Option<ReadinessProbe>,
    readiness_timeout: Duration,
) -> AppState {
    let (_tx, shutdown_rx) = watch::channel(false);
    AppState {
        headers_policy,
        readiness_probe,
        readiness_timeout,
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
    ));

    for path in ["/healthz", "/readyz"] {
        let res = app
            .clone()
            .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(
            res.headers().get(header::CONTENT_TYPE).unwrap(),
            "application/json"
        );
        assert_eq!(
            res.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );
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
    ));
    let res = fail_app
        .oneshot(
            Request::builder()
                .uri("/readyz")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        res.headers().get(header::CACHE_CONTROL).unwrap(),
        "no-store"
    );
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&bytes[..], br#"{"ok":false}"#);

    // Missing probe fails closed.
    let closed_app = build_router(test_state(dev_policy(), None, DEFAULT_READINESS_TIMEOUT));
    let res = closed_app
        .oneshot(
            Request::builder()
                .uri("/readyz")
                .body(Body::empty())
                .unwrap(),
        )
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
    ));
    let started = Instant::now();
    let res = timeout_app
        .oneshot(
            Request::builder()
                .uri("/readyz")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(started.elapsed() < Duration::from_millis(300));
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&bytes[..], br#"{"ok":false}"#);
}

#[tokio::test]
async fn preflight_options_answers_204_with_exact_cors_dict() {
    let app = build_router(test_state(dev_policy(), None, DEFAULT_READINESS_TIMEOUT));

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
    assert_eq!(
        h.get(header::ACCESS_CONTROL_ALLOW_ORIGIN).unwrap(),
        "http://localhost:5173"
    );
    assert_eq!(
        h.get(header::ACCESS_CONTROL_ALLOW_CREDENTIALS).unwrap(),
        "true"
    );
    assert_eq!(
        h.get(header::ACCESS_CONTROL_ALLOW_METHODS).unwrap(),
        ALLOW_METHODS_VALUE
    );
    assert_eq!(
        h.get(header::ACCESS_CONTROL_ALLOW_HEADERS).unwrap(),
        ALLOW_HEADERS_VALUE
    );
    assert_eq!(
        h.get(header::ACCESS_CONTROL_EXPOSE_HEADERS).unwrap(),
        EXPOSE_HEADERS_VALUE
    );
    assert_eq!(h.get(header::VARY).unwrap(), "Origin");
    assert_eq!(h.get(&X_REQUEST_ID).unwrap(), "trace-preflight-1");
    assert!(h.get(header::STRICT_TRANSPORT_SECURITY).is_none());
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
                    assert_eq!(
                        req.headers().get(header::AUTHORIZATION).unwrap(),
                        "Bearer tok-1"
                    );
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
    assert!(
        verifier
            .verify(&redir_url, "srv-key", "tok-1")
            .await
            .is_none()
    );

    // Valid response lowercases email and caches across repeated lookups.
    let ok_url = format!("{}ok", base.as_str());
    let u1 = verifier.verify(&ok_url, "srv-key", "tok-1").await.unwrap();
    let u2 = verifier.verify(&ok_url, "srv-key", "tok-1").await.unwrap();
    assert_eq!(u1.user_id, "u-1");
    assert_eq!(u1.email, "alice@example.com");
    assert_eq!(u2.user_id, "u-1");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn supabase_lookup_survives_a_caller_that_goes_away() {
    use janusly_server::supabase::SupabaseVerifier;

    let slow = Router::new().route(
        "/auth/v1/user",
        get(|| async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            r#"{"id":"u-1","email":"a@example.com"}"#
        }),
    );
    let base = spawn_axum(slow).await;
    let verifier = SupabaseVerifier::new();
    let first = tokio::time::timeout(
        Duration::from_millis(50),
        verifier.verify(base.as_str(), "srv-key", "tok-1"),
    );
    assert!(first.await.is_err(), "the first caller gives up");
    let second = tokio::time::timeout(
        Duration::from_secs(5),
        verifier.verify(base.as_str(), "srv-key", "tok-1"),
    );
    let user = second.await.expect("the second caller hangs");
    assert_eq!(user.unwrap().user_id, "u-1");
}
