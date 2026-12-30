use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use http::Request;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use janusly_core::config::{ReaperConfig, ServerConfig};
use janusly_core::headers::BrowserHeadersPolicy;
use janusly_core::secretstore::CredentialMasterKeyRing;
use janusly_core::tokenhmac::SigningKeyRing;
use janusly_server::auth::{AuthConfig, AuthResolver};
use janusly_server::background_loops::{BackgroundSupervisor, SupervisorConfig};
use janusly_server::dag_engine::DagEngine;
use janusly_server::internal_server::{BuildIdentity, InternalServerState, build_internal_router};
use janusly_server::migrate;
use janusly_server::ratelimit::RateLimiter;
use janusly_server::routes::status_page::StatusPageCache;
use janusly_server::routes::system_ops::QueueHealthCache;
use janusly_server::seed;
use janusly_server::stream_hub::StreamHub;
use janusly_server::webdist::WebDist;
use janusly_server::{AppState, DEFAULT_READINESS_TIMEOUT, ReadinessProbe, build_router};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tracing_subscriber::EnvFilter;
use uuid::Uuid;

const READINESS_PROBE_CLI_TIMEOUT: Duration = Duration::from_secs(3);

#[tokio::main]
async fn main() {
    janusly_server::panics::install_hook();
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("provenance") => {
            let identity = BuildIdentity::from_env();
            if !identity.verified {
                eprintln!(
                    "fatal: build provenance is not verified (commit={}, tree={})",
                    identity.commit, identity.tree
                );
                std::process::exit(1);
            }
            match serde_json::to_string(&identity) {
                Ok(json) => {
                    println!("{json}");
                    std::process::exit(0);
                }
                Err(err) => {
                    eprintln!("fatal: encode provenance: {err}");
                    std::process::exit(1);
                }
            }
        }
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
        Some("seed") => {
            let code = match seed::run_seed_cli().await {
                Ok(()) => 0,
                Err(err) => {
                    eprintln!("{err}");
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
    janusly_server::metrics::mark_process_start();
    let cfg = ServerConfig::from_env().map_err(|e| e.to_string())?;
    let reaper = ReaperConfig::from_env().map_err(|e| e.to_string())?;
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
        tracing::info!(
            "credential root key not configured; managed secrets disabled (environment refs only)"
        );
    }

    let api_pool = janusly_db::connect_api_pool(&cfg.database_url, cfg.api_pool_size)
        .await
        .map_err(|e| format!("connect api database pool: {e}"))?;
    migrate::assert_migrated(&api_pool).await?;

    // Separate bounded PostgreSQL pool for background workers & sweeps.
    let worker_pool_size = env_usize("JANUSLY_WORKER_POOL_SIZE", 8, 2, 64) as u32;
    let worker_pool = janusly_db::connect_api_pool(&cfg.database_url, worker_pool_size)
        .await
        .map_err(|e| format!("connect worker database pool: {e}"))?;

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let stream_hub = StreamHub::new();

    // Supervise the PostgreSQL LISTEN loop so it drains before the DB pool closes.
    let listener_handle = {
        let db = api_pool.clone();
        let hub = stream_hub.clone();
        let rx = shutdown_rx.clone();
        tokio::spawn(async move {
            hub.run_listener(db, rx).await;
        })
    };

    let auth = AuthResolver::new(api_pool.clone(), auth_cfg, signing_keys.clone());
    let limiter = RateLimiter::new(api_pool.clone());
    let web_dist = WebDist::load_from_env_or_default();

    let readiness_probe: ReadinessProbe = {
        let db = api_pool.clone();
        Arc::new(move || {
            let db = db.clone();
            Box::pin(async move { janusly_db::ping(&db).await.map_err(|e| format!("db: {e}")) })
        })
    };

    let state = AppState {
        headers_policy,
        readiness_probe: Some(readiness_probe),
        readiness_timeout: DEFAULT_READINESS_TIMEOUT,
        auth: Some(auth),
        master_keys,
        limiter: Some(limiter.clone()),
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

    let engine = DagEngine::new(worker_pool.clone(), Some(state.clone()), signing_keys);
    let worker_concurrency = env_usize("JANUSLY_WORKER_CONCURRENCY", 4, 1, 64);
    let poll_interval = env_duration_ms("JANUSLY_POLL_INTERVAL_MS", 250, 50);
    let mcp_enabled = std::env::var("JANUSLY_MCP_HTTP_ENABLED").as_deref() == Ok("true");
    let supervisor = BackgroundSupervisor::start_all(
        api_pool.clone(),
        worker_pool.clone(),
        engine,
        SupervisorConfig {
            instance_id: instance_id.clone(),
            build_commit: identity.commit.clone(),
            worker_concurrency,
            poll_interval,
            enable_gate_hub: mcp_enabled,
            reaper,
            ..Default::default()
        },
    );

    let sweeps = supervisor.sweeps.clone();

    let internal_addr = parse_internal_bind_addr()?;
    let internal_listener = TcpListener::bind(internal_addr)
        .await
        .map_err(|e| format!("bind internal {internal_addr}: {e}"))?;
    let internal_app = build_internal_router(InternalServerState {
        identity: identity.clone(),
        instance_id: instance_id.clone(),
        api_pool: Some(api_pool.clone()),
        worker_pool: Some(worker_pool.clone()),
        limiter: Some(limiter),
        sweeps,
    });
    let mut int_shutdown = shutdown_rx.clone();
    tracing::info!(internal_listen = %internal_addr, "janusly internal observability listening");
    let internal_handle = tokio::spawn(async move {
        let _ = axum::serve(internal_listener, internal_app)
            .with_graceful_shutdown(async move {
                let _ = int_shutdown.changed().await;
            })
            .await;
    });

    let bind_addr = cfg.bind_addr();
    let listener = TcpListener::bind(bind_addr)
        .await
        .map_err(|e| format!("bind {bind_addr}: {e}"))?;

    tracing::info!(
        listen = %bind_addr,
        production = cfg.production,
        web_dist_loaded = state.web_dist.is_some(),
        "janusly server listening"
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

    // Signal background loops immediately so workers stop claiming new work
    // while internal listeners and in-flight work drain.
    supervisor.signal_shutdown();
    let drain_secs = env_usize("JANUSLY_SHUTDOWN_DRAIN_SECONDS", 30, 1, 300) as u64;
    let mut internal_handle = internal_handle;
    if tokio::time::timeout(Duration::from_secs(5), &mut internal_handle)
        .await
        .is_err()
    {
        internal_handle.abort();
    }
    supervisor
        .shutdown_with_timeout(Duration::from_secs(drain_secs))
        .await;
    let mut listener_handle = listener_handle;
    if tokio::time::timeout(Duration::from_secs(5), &mut listener_handle)
        .await
        .is_err()
    {
        listener_handle.abort();
    }
    worker_pool.close().await;
    api_pool.close().await;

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
