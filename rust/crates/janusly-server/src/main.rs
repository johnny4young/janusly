use std::net::{IpAddr, SocketAddr};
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
use janusly_server::background_loops::{BackgroundSupervisor, SupervisorConfig, SweepHealthRegistry};
use janusly_server::dag_engine::DagEngine;
use janusly_server::internal_server::{
    build_internal_router, BuildIdentity, InternalServerState,
};
use janusly_server::migrate;
use janusly_server::proxy::ReverseProxy;
use janusly_server::ratelimit::RateLimiter;
use janusly_server::routes::status_page::StatusPageCache;
use janusly_server::routes::system_ops::QueueHealthCache;
use janusly_server::stream_hub::StreamHub;
use janusly_server::webdist::WebDist;
use janusly_server::{build_router, AppState, ReadinessProbe, DEFAULT_READINESS_TIMEOUT};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tracing_subscriber::EnvFilter;
use uuid::Uuid;

const READINESS_PROBE_CLI_TIMEOUT: Duration = Duration::from_secs(3);

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("readyz") => {
            let code = match run_readyz_cli().await {
                Ok(()) => 0,
                Err(err) => {
                    eprintln!("fatal: {err}");
                    1
                }
            };
            std::process::exit(code);
        }
        Some("migrate") => {
            init_tracing();
            let code = match run_migrate_cli().await {
                Ok(()) => {
                    tracing::info!("migrations applied");
                    0
                }
                Err(err) => {
                    eprintln!("fatal: {err}");
                    1
                }
            };
            std::process::exit(code);
        }
        _ => {}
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

async fn run_migrate_cli() -> Result<(), String> {
    let cfg = ServerConfig::from_env().map_err(|e| e.to_string())?;
    migrate::run_migrations(&cfg.database_url).await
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

fn parse_internal_bind_addr() -> Result<SocketAddr, String> {
    let host_raw = std::env::var("JANUSLY_INTERNAL_HOST")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "127.0.0.1".to_owned());
    let port: u16 = std::env::var("JANUSLY_INTERNAL_PORT")
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(9464);
    let ip: IpAddr = host_raw
        .parse()
        .map_err(|_| format!("invalid JANUSLY_INTERNAL_HOST: {host_raw}"))?;
    Ok(SocketAddr::new(ip, port))
}

fn env_usize(key: &str, default: usize, min: usize, max: usize) -> usize {
    std::env::var(key)
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok())
        .map(|v| v.clamp(min, max))
        .unwrap_or(default)
}

fn env_duration_ms(key: &str, default_ms: u64, min_ms: u64) -> Duration {
    let ms = std::env::var(key)
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(|v| v.max(min_ms))
        .unwrap_or(default_ms);
    Duration::from_millis(ms)
}

async fn run_server() -> Result<(), String> {
    let cfg = ServerConfig::from_env().map_err(|e| e.to_string())?;
    let identity = BuildIdentity::from_env();
    if cfg.production && !identity.verified {
        return Err(
            "production requires verified build provenance (JANUSLY_BUILD_COMMIT and JANUSLY_BUILD_TREE)"
                .to_owned(),
        );
    }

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

    let proxy = cfg.upstream_url.clone().map(ReverseProxy::new);
    let standalone = !proxy_only && proxy.is_none();

    let api_pool = if proxy_only {
        None
    } else {
        let p = janusly_db::connect_api_pool(&cfg.database_url, cfg.api_pool_size)
            .await
            .map_err(|e| format!("connect api database pool: {e}"))?;
        if standalone {
            migrate::assert_migrated(&p).await?;
        }
        Some(p)
    };

    // Standalone mode opens a separate bounded PostgreSQL pool for background workers & sweeps.
    let worker_pool = if standalone {
        let worker_pool_size = env_usize("JANUSLY_WORKER_POOL_SIZE", 8, 2, 64) as u32;
        Some(
            janusly_db::connect_api_pool(&cfg.database_url, worker_pool_size)
                .await
                .map_err(|e| format!("connect worker database pool: {e}"))?,
        )
    } else {
        None
    };

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let stream_hub = StreamHub::new();

    // Supervise the PostgreSQL LISTEN loop so it drains before the DB pool closes.
    let listener_handle = api_pool.clone().map(|db| {
        let hub = stream_hub.clone();
        let rx = shutdown_rx.clone();
        tokio::spawn(async move {
            hub.run_listener(db, rx).await;
        })
    });

    let auth = api_pool
        .clone()
        .map(|db| AuthResolver::new(db, auth_cfg, signing_keys.clone()));
    let limiter = api_pool.clone().map(RateLimiter::new);
    let web_dist = if standalone {
        WebDist::load_from_env_or_default()
    } else {
        None
    };

    let readiness_probe: Option<ReadinessProbe> = match (api_pool.clone(), proxy.clone()) {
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
        limiter: limiter.clone(),
        status_pages: StatusPageCache::new(),
        queue_health: QueueHealthCache::new(),
        stream_hub,
        shutdown_rx: shutdown_rx.clone(),
        web_dist,
    };

    let instance_id = std::env::var("JANUSLY_INSTANCE_ID")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("janusly-{}", Uuid::new_v4()));

    // Start all 12 supervised background loops ONLY in standalone mode (never concurrently with Go).
    let supervisor = if let (Some(api_db), Some(work_db)) = (api_pool.clone(), worker_pool.clone())
    {
        let engine = DagEngine::new(work_db.clone(), Some(state.clone()), signing_keys);
        let worker_concurrency = env_usize("JANUSLY_WORKER_CONCURRENCY", 4, 1, 64);
        let poll_interval = env_duration_ms("JANUSLY_POLL_INTERVAL_MS", 250, 50);
        let mcp_enabled = std::env::var("JANUSLY_MCP_HTTP_ENABLED").as_deref() == Ok("true");
        Some(BackgroundSupervisor::start_all(
            api_db,
            work_db,
            engine,
            SupervisorConfig {
                instance_id: instance_id.clone(),
                build_commit: identity.commit.clone(),
                worker_concurrency,
                poll_interval,
                enable_gate_hub: mcp_enabled,
                ..Default::default()
            },
        ))
    } else {
        None
    };

    let sweeps = supervisor
        .as_ref()
        .map(|s| s.sweeps.clone())
        .unwrap_or_else(SweepHealthRegistry::default);

    // Start the internal observability server (/build, /metrics) in standalone mode.
    let internal_handle = if standalone {
        let internal_addr = parse_internal_bind_addr()?;
        let internal_listener = TcpListener::bind(internal_addr)
            .await
            .map_err(|e| format!("bind internal {internal_addr}: {e}"))?;
        let internal_app = build_internal_router(InternalServerState {
            identity: identity.clone(),
            instance_id: instance_id.clone(),
            api_pool: api_pool.clone(),
            worker_pool: worker_pool.clone(),
            limiter,
            sweeps,
        });
        let mut int_shutdown = shutdown_rx.clone();
        tracing::info!(internal_listen = %internal_addr, "janusly internal observability listening");
        Some(tokio::spawn(async move {
            let _ = axum::serve(internal_listener, internal_app)
                .with_graceful_shutdown(async move {
                    let _ = int_shutdown.changed().await;
                })
                .await;
        }))
    } else {
        None
    };

    let bind_addr = cfg.bind_addr();
    let listener = TcpListener::bind(bind_addr)
        .await
        .map_err(|e| format!("bind {bind_addr}: {e}"))?;

    tracing::info!(
        listen = %bind_addr,
        upstream = %cfg.upstream_url.as_ref().map(|u| u.as_str()).unwrap_or("none"),
        standalone = standalone,
        production = cfg.production,
        proxy_only = proxy_only,
        native_routes = state.auth.is_some(),
        web_dist_loaded = state.web_dist.is_some(),
        "janusly rust server listening"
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

    if let Some(handle) = internal_handle {
        let _ = tokio::time::timeout(Duration::from_secs(5), handle).await;
    }
    if let Some(sup) = supervisor {
        let _ = tokio::time::timeout(Duration::from_secs(15), sup.shutdown()).await;
    }
    if let Some(handle) = listener_handle {
        let _ = tokio::time::timeout(Duration::from_secs(5), handle).await;
    }
    if let Some(db) = worker_pool {
        db.close().await;
    }
    if let Some(db) = api_pool {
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
