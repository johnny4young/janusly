use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use http::Request;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use janusly_core::config::ServerConfig;
use janusly_core::headers::BrowserHeadersPolicy;
use janusly_core::secretstore::CredentialMasterKeyRing;
use janusly_core::tokenhmac::SigningKeyRing;
use janusly_server::auth::{AuthConfig, AuthResolver};
use janusly_server::proxy::ReverseProxy;
use janusly_server::ratelimit::RateLimiter;
use janusly_server::routes::status_page::StatusPageCache;
use janusly_server::routes::system_ops::QueueHealthCache;
use janusly_server::stream_hub::StreamHub;
use janusly_server::{build_router, AppState, ReadinessProbe, DEFAULT_READINESS_TIMEOUT};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tracing_subscriber::EnvFilter;

const READINESS_PROBE_CLI_TIMEOUT: Duration = Duration::from_secs(3);

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("readyz") {
        let code = match run_readyz_cli().await {
            Ok(()) => 0,
            Err(err) => {
                eprintln!("fatal: {err}");
                1
            }
        };
        std::process::exit(code);
    }

    init_tracing();

    if let Err(err) = run_server().await {
        eprintln!("fatal: {err}");
        std::process::exit(1);
    }
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .json()
        .with_target(false)
        .init();
}

async fn run_readyz_cli() -> Result<(), String> {
    let cfg = ServerConfig::from_env().map_err(|e| e.to_string())?;
    let host = if cfg.http_host == "::1" {
        "[::1]"
    } else {
        "127.0.0.1"
    };
    let uri: http::Uri = format!("http://{host}:{}/readyz", cfg.port)
        .parse()
        .map_err(|e| format!("invalid readyz uri: {e}"))?;

    let mut connector = HttpConnector::new();
    connector.enforce_http(true);
    let client: Client<HttpConnector, Body> =
        Client::builder(TokioExecutor::new()).build(connector);

    let req = Request::builder()
        .method(http::Method::GET)
        .uri(uri)
        .body(Body::empty())
        .map_err(|e| format!("readyz request: {e}"))?;

    let res = tokio::time::timeout(READINESS_PROBE_CLI_TIMEOUT, client.request(req))
        .await
        .map_err(|_| "readyz: timed out".to_owned())?
        .map_err(|e| format!("readyz: {e}"))?;

    if res.status() == http::StatusCode::OK {
        Ok(())
    } else {
        Err(format!("readyz: {}", res.status()))
    }
}

async fn run_server() -> Result<(), String> {
    let cfg = ServerConfig::from_env().map_err(|e| e.to_string())?;
    let headers_policy = BrowserHeadersPolicy::from_env();

    let signing_keys = SigningKeyRing::from_env().map_err(|e| e.to_string())?;
    SigningKeyRing::validate_listener(|k| std::env::var(k).ok(), &cfg.http_host)
        .map_err(|e| e.to_string())?;

    let auth_cfg = AuthConfig::from_env();
    auth_cfg.boot_error()?;

    let master_keys = CredentialMasterKeyRing::from_env_optional()
        .map_err(|e| format!("credential root key: {e}"))?;
    if master_keys.is_none() {
        tracing::info!("credential root key not configured; managed secrets disabled (environment refs only)");
    }

    let proxy_only = std::env::var("JANUSLY_PROXY_ONLY").as_deref() == Ok("true");
    if cfg.production && proxy_only {
        return Err("JANUSLY_PROXY_ONLY must not be set when JANUSLY_ENV=production".to_owned());
    }

    let pool = if proxy_only {
        None
    } else {
        Some(
            janusly_db::connect_api_pool(&cfg.database_url, cfg.api_pool_size)
                .await
                .map_err(|e| format!("connect database: {e}"))?,
        )
    };

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let stream_hub = StreamHub::new();

    // Supervise the PostgreSQL LISTEN loop so it drains before the DB pool closes.
    let listener_handle = pool.clone().map(|db| {
        let hub = stream_hub.clone();
        let rx = shutdown_rx.clone();
        tokio::spawn(async move {
            hub.run_listener(db, rx).await;
        })
    });

    let auth = pool
        .clone()
        .map(|db| AuthResolver::new(db, auth_cfg, signing_keys));
    let limiter = pool.clone().map(RateLimiter::new);

    let proxy = cfg.upstream_url.clone().map(ReverseProxy::new);

    let readiness_probe: Option<ReadinessProbe> = match (pool.clone(), proxy.clone()) {
        (Some(db), Some(up)) => Some(Arc::new(move || {
            let db = db.clone();
            let up = up.clone();
            Box::pin(async move {
                let (db_res, up_res) = tokio::join!(janusly_db::ping(&db), up.probe_readyz());
                db_res.map_err(|e| format!("db: {e}"))?;
                up_res?;
                Ok(())
            })
        })),
        (Some(db), None) => Some(Arc::new(move || {
            let db = db.clone();
            Box::pin(async move { janusly_db::ping(&db).await.map_err(|e| format!("db: {e}")) })
        })),
        (None, Some(up)) => Some(Arc::new(move || {
            let up = up.clone();
            Box::pin(async move { up.probe_readyz().await })
        })),
        (None, None) => None,
    };

    let state = AppState {
        headers_policy,
        readiness_probe,
        readiness_timeout: DEFAULT_READINESS_TIMEOUT,
        proxy,
        auth,
        master_keys,
        limiter,
        status_pages: StatusPageCache::new(),
        queue_health: QueueHealthCache::new(),
        stream_hub,
        shutdown_rx: shutdown_rx.clone(),
    };

    let bind_addr = cfg.bind_addr();
    let listener = TcpListener::bind(bind_addr)
        .await
        .map_err(|e| format!("bind {bind_addr}: {e}"))?;

    tracing::info!(
        listen = %bind_addr,
        upstream = %cfg.upstream_url.as_ref().map(|u| u.as_str()).unwrap_or("none"),
        production = cfg.production,
        proxy_only = proxy_only,
        native_routes = state.auth.is_some(),
        "janusly rust front-door listening"
    );

    let app = build_router(state);
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            let _ = shutdown_tx.send(true);
        })
        .await
        .map_err(|e| format!("serve: {e}"))?;

    if let Some(handle) = listener_handle {
        let _ = tokio::time::timeout(Duration::from_secs(5), handle).await;
    }

    if let Some(db) = pool {
        db.close().await;
    }

    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    tracing::info!("shutdown signal received");
}
