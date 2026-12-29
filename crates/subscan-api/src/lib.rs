pub mod mcp;
pub mod ratelimit;
pub mod routes;
pub mod routes_stream;
pub mod state;
pub mod stream;
pub mod web;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::routing::get;
use tower_http::cors::CorsLayer;
use tower_http::timeout::TimeoutLayer;

use crate::state::AppState;

static PROMETHEUS_HANDLE: std::sync::OnceLock<metrics_exporter_prometheus::PrometheusHandle> =
    std::sync::OnceLock::new();
struct Config {
    listen: SocketAddr,
    data_dir: String,
    rate_limit: u32,
    cache_items: u64,
    trust_proxy: bool,
    reload_secs: u64,
}

fn config_from(args: &[String]) -> Result<Config, String> {
    let mut cfg = Config {
        listen: "0.0.0.0:8080".parse().unwrap(),
        data_dir: String::new(),
        rate_limit: 100,
        cache_items: 2_000_000,
        trust_proxy: false,
        reload_secs: 2,
    };

    let env = |k: &str| std::env::var(k).ok();

    let mut i = 0;
    while i < args.len() {
        let (key, inline_value) = match args[i].split_once('=') {
            Some((k, v)) => (k.to_string(), Some(v.to_string())),
            None => (args[i].clone(), None),
        };

        let value = match inline_value {
            Some(v) => v,
            None => {
                i += 1;
                match args.get(i) {
                    Some(v) => v.clone(),
                    None => return Err(format!("missing value for {key}")),
                }
            }
        };
        match key.as_str() {
            "--listen" => {
                cfg.listen = value
                    .parse()
                    .map_err(|_| format!("invalid --listen: {value}"))?
            }
            "--data-dir" => cfg.data_dir = value,
            "--rate-limit" => {
                cfg.rate_limit = value
                    .parse()
                    .map_err(|_| format!("invalid --rate-limit: {value}"))?
            }
            "--cache-items" => {
                cfg.cache_items = value
                    .parse()
                    .map_err(|_| format!("invalid --cache-items: {value}"))?
            }
            "--trust-proxy" => cfg.trust_proxy = value == "true" || value == "1",
            "--reload-secs" => {
                cfg.reload_secs = value
                    .parse()
                    .map_err(|_| format!("invalid --reload-secs: {value}"))?
            }
            other => return Err(format!("unknown argument: {other}")),
        }
        i += 1;
    }

    if let Some(v) = env("SUBSCAN_DATA_DIR") {
        cfg.data_dir = v;
    }
    if let Some(v) = env("SUBSCAN_RATE_LIMIT") {
        cfg.rate_limit = v.parse().map_err(|_| "invalid SUBSCAN_RATE_LIMIT")?;
    }
    if let Some(v) = env("SUBSCAN_LISTEN") {
        cfg.listen = v.parse().map_err(|_| "invalid SUBSCAN_LISTEN")?;
    }
    if let Some(v) = env("SUBSCAN_TRUST_PROXY") {
        cfg.trust_proxy = v == "true" || v == "1";
    }

    if cfg.data_dir.is_empty() {
        return Err("missing --data-dir or SUBSCAN_DATA_DIR".to_string());
    }

    Ok(cfg)
}

async fn reload_loop(state: Arc<AppState>, secs: u64) {
    loop {
        tokio::time::sleep(Duration::from_secs(secs)).await;
        let picked = state.reload_index();
        if picked > 0 {
            tracing::info!(picked, "index reloaded with new records");
        }
        match state.poll_sidecars() {
            Ok((names, top)) if names > 0 || top => {
                tracing::debug!(names, top, "sidecars refreshed");
            }
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "sidecar poll failed"),
        }
        state.limiter.sweep();
    }
}

pub fn build_router(state: Arc<AppState>) -> Router {
    if PROMETHEUS_HANDLE.get().is_none() {
        if let Ok(handle) = metrics_exporter_prometheus::PrometheusBuilder::new().install_recorder()
        {
            let _ = PROMETHEUS_HANDLE.set(handle);
        }
    }
    let state_for_mcp = state.clone();
    let mcp_service = rmcp::transport::streamable_http_server::tower::StreamableHttpService::new(
        move || {
            Ok(mcp::SubscanMcp {
                state: state_for_mcp.clone(),
            })
        },
        rmcp::transport::streamable_http_server::session::local::LocalSessionManager::default()
            .into(),
        rmcp::transport::streamable_http_server::StreamableHttpServerConfig::default()
            .with_stateful_mode(false)
            .with_json_response(true),
    );

    Router::new()
        .nest_service("/mcp", mcp_service)
        .route("/", get(web::landing))
        .route("/search", get(web::search_page))
        .route("/app", get(web::app_page))
        .route("/docs", get(web::docs_page))
        .route("/robots.txt", get(web::robots))
        .route("/favicon.svg", get(web::favicon))
        .route("/assets/style.css", get(web::style_css))
        .route("/assets/app.js", get(web::app_js))
        .route("/assets/earth.jpg", get(web::earth))
        .route("/assets/app.webp", get(web::app_shot))
        .route("/assets/tools.webp", get(web::tools_shot))
        .route("/assets/rivals.webp", get(web::rivals))
        .route("/assets/fonts/{file}", get(web::font))
        .route("/v1/search", get(routes::search))
        .route("/v1/stream", get(routes_stream::v1_stream))
        .route("/v1/top", get(routes_stream::v1_top))
        .route("/v1/find", get(routes_stream::v1_find))
        .route("/healthz", get(routes::healthz))
        .route("/openapi.json", get(routes::openapi))
        .route(
            "/metrics",
            get(|| async {
                PROMETHEUS_HANDLE
                    .get()
                    .map(|h| h.render())
                    .unwrap_or_default()
            }),
        )
        .layer(CorsLayer::very_permissive())
        .layer(TimeoutLayer::with_status_code(
            axum::http::StatusCode::GATEWAY_TIMEOUT,
            Duration::from_secs(30),
        ))
        .fallback(web::not_found)
        .with_state(state)
}

pub async fn run() {
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "subscan_api=info,tower_http=warn".into()),
        )
        .init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let cfg = match config_from(&args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!(
                "usage: subscan-api --data-dir <dir> [--listen addr:port] [--rate-limit N] \
                 [--cache-items N] [--trust-proxy true|false] [--reload-secs N]\nerror: {e}"
            );
            std::process::exit(2);
        }
    };

    let state = Arc::new(
        AppState::open(
            &cfg.data_dir,
            cfg.rate_limit,
            cfg.cache_items,
            cfg.trust_proxy,
        )
        .expect("opening index"),
    );

    tracing::info!(
        records = state.index.total_index_records(),
        %cfg.listen,
        rate_limit = cfg.rate_limit,
        "starting subscan-api"
    );

    tokio::spawn(reload_loop(state.clone(), cfg.reload_secs.max(1)));

    let app: Router = build_router(state);
    let listener = tokio::net::TcpListener::bind(cfg.listen)
        .await
        .expect("bind");
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await
    .expect("server run");
}

async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c().await.expect("ctrl-c handler");
    };
    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("SIGTERM handler")
            .recv()
            .await;
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    tracing::info!("shutting down");
}
