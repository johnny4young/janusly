use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::body::Body;
use axum::http::header::{AUTHORIZATION, COOKIE, LOCATION};
use axum::http::{HeaderMap, Response, StatusCode};
use axum::routing::get;
use janusly_core::ssrf::OutboundHttpError;
use janusly_server::outbound_http::{FetchOptions, OutboundPolicy, fetch_http_target_with_policy};
use tokio::net::TcpListener;

async fn spawn_test_server(router: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    format!("http://{addr}")
}

fn strict_policy() -> OutboundPolicy {
    OutboundPolicy {
        allow_private: false,
        resolver: Box::new(|_, _| Box::pin(async { Ok(Vec::new()) })),
    }
}

fn allow_private_policy() -> OutboundPolicy {
    OutboundPolicy {
        allow_private: true,
        resolver: Box::new(|_, _| Box::pin(async { Ok(Vec::new()) })),
    }
}

#[tokio::test]
async fn blocks_private_and_loopback_targets_when_private_disallowed() {
    let policy = strict_policy();
    for url in [
        "http://127.0.0.1:8080/health",
        "http://localhost:3001/health",
        "http://169.254.169.254/latest/meta-data/",
        "http://[::1]:8080/",
        "ftp://example.com/file",
    ] {
        let err = fetch_http_target_with_policy(url, FetchOptions::default(), &policy)
            .await
            .expect_err("must block");
        assert!(
            err.is_target_blocked(),
            "expected TargetBlocked for {url}, got {err:?}"
        );
    }
}

#[tokio::test]
async fn dns_resolution_to_private_ip_is_blocked_and_rebinding_never_consults_dns_twice() {
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = calls.clone();
    let policy = OutboundPolicy {
        allow_private: false,
        resolver: Box::new(move |_host, _port| {
            let n = calls_ref.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                if n == 0 {
                    Ok(vec![IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254))])
                } else {
                    Ok(vec![IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34))])
                }
            })
        }),
    };

    let err = fetch_http_target_with_policy(
        "http://rebind.example.test/status",
        FetchOptions::default(),
        &policy,
    )
    .await
    .expect_err("private DNS result must block");
    assert!(err.is_target_blocked());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn redirect_cross_origin_strips_credentials_and_enforces_hop_limit() {
    let target_app = Router::new().route(
        "/land",
        get(|headers: HeaderMap| async move {
            let auth = headers
                .get(AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            let cookie = headers
                .get(COOKIE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            let custom = headers
                .get("x-api-key")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            format!("auth={auth}|cookie={cookie}|key={custom}")
        }),
    );
    let target_base = spawn_test_server(target_app).await;

    let hop_dest = format!("{target_base}/land");
    let start_app = Router::new()
        .route(
            "/cross",
            get(move || {
                let dest = hop_dest.clone();
                async move {
                    Response::builder()
                        .status(StatusCode::FOUND)
                        .header(LOCATION, dest)
                        .body(Body::empty())
                        .unwrap()
                }
            }),
        )
        .route(
            "/same",
            get(|| async {
                Response::builder()
                    .status(StatusCode::FOUND)
                    .header(LOCATION, "/echo")
                    .body(Body::empty())
                    .unwrap()
            }),
        )
        .route(
            "/echo",
            get(|headers: HeaderMap| async move {
                headers
                    .get(AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned()
            }),
        )
        .route(
            "/loop",
            get(|| async {
                Response::builder()
                    .status(StatusCode::FOUND)
                    .header(LOCATION, "/loop")
                    .body(Body::empty())
                    .unwrap()
            }),
        );
    let start_base = spawn_test_server(start_app).await;

    let policy = allow_private_policy();
    let headers = vec![
        ("Authorization".to_owned(), "Bearer top-secret".to_owned()),
        ("Cookie".to_owned(), "sid=abc".to_owned()),
        ("X-Api-Key".to_owned(), "secret-key".to_owned()),
    ];

    // Cross-origin (same host, different port): all sensitive headers stripped.
    let cross = fetch_http_target_with_policy(
        &format!("{start_base}/cross"),
        FetchOptions {
            headers: headers.clone(),
            extra_sensitive_headers: vec!["X-Api-Key".to_owned()],
            ..FetchOptions::default()
        },
        &policy,
    )
    .await
    .expect("cross-origin redirect succeeds");
    assert_eq!(cross.body, "auth=|cookie=|key=");

    // Same-origin: Authorization preserved.
    let same = fetch_http_target_with_policy(
        &format!("{start_base}/same"),
        FetchOptions {
            headers,
            ..FetchOptions::default()
        },
        &policy,
    )
    .await
    .expect("same-origin redirect succeeds");
    assert_eq!(same.body, "Bearer top-secret");

    // Redirect budget exceeded.
    let err = fetch_http_target_with_policy(
        &format!("{start_base}/loop"),
        FetchOptions {
            max_redirects: Some(2),
            ..FetchOptions::default()
        },
        &policy,
    )
    .await
    .expect_err("loop must hit redirect limit");
    assert!(matches!(
        err,
        OutboundHttpError::RedirectLimitExceeded { .. }
    ));
}

#[tokio::test]
async fn response_byte_cap_and_discard_body_work() {
    let app = Router::new().route("/big", get(|| async { "x".repeat(2048) }));
    let base = spawn_test_server(app).await;
    let policy = allow_private_policy();

    let err = fetch_http_target_with_policy(
        &format!("{base}/big"),
        FetchOptions {
            max_response_bytes: Some(512),
            ..FetchOptions::default()
        },
        &policy,
    )
    .await
    .expect_err("must enforce max_response_bytes");
    assert!(matches!(
        err,
        OutboundHttpError::ResponseTooLarge { cap: 512, .. }
    ));

    let discarded = fetch_http_target_with_policy(
        &format!("{base}/big"),
        FetchOptions {
            max_response_bytes: Some(512),
            discard_body: true,
            ..FetchOptions::default()
        },
        &policy,
    )
    .await
    .expect("discard_body ignores byte cap");
    assert!(discarded.ok);
    assert!(discarded.body.is_empty());
}

#[tokio::test]
async fn trailing_dot_hostname_uses_pinned_dns_and_binary_body_is_lossless() {
    // 1. Trailing-dot host must use the pinned override rather than falling back to system DNS.
    // An unresolvable `.invalid.` host pinned to a public IP must fail on connect/timeout, not DNS.
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_c = Arc::clone(&calls);
    let policy = OutboundPolicy {
        allow_private: false,
        resolver: Box::new(move |_host, _port| {
            calls_c.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(vec![IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34))]) })
        }),
    };
    let err = fetch_http_target_with_policy(
        "http://nonexistent-trailing-dot.invalid.:1/",
        FetchOptions {
            timeout_ms: Some(250),
            ..FetchOptions::default()
        },
        &policy,
    )
    .await
    .expect_err("connection to port 1 must fail");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(
        !matches!(err, OutboundHttpError::DnsFailure(_)),
        "trailing-dot hostname bypassed pinned DNS override and fell back to system DNS: {err:?}"
    );

    // 2. Binary payloads survive fetch_http_target_with_policy without UTF-8 loss.
    let raw_bytes: Vec<u8> = vec![0x25, 0x50, 0x44, 0x46, 0xff, 0x00, 0xfe, 0x80];
    let payload = raw_bytes.clone();
    let app = Router::new().route(
        "/bin",
        get(move || {
            let p = payload.clone();
            async move {
                Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "application/octet-stream")
                    .body(Body::from(p))
                    .unwrap()
            }
        }),
    );
    let base = spawn_test_server(app).await;
    let res = fetch_http_target_with_policy(
        &format!("{base}/bin"),
        FetchOptions::default(),
        &allow_private_policy(),
    )
    .await
    .expect("binary fetch succeeds");
    assert_eq!(res.body_bytes, raw_bytes);
}
