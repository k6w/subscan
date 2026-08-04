use std::convert::Infallible;
use std::sync::Arc;

use axum::extract::{ConnectInfo, Query as QueryParams, State};
use axum::response::sse::{Event, KeepAlive, Sse};
use futures::stream::Stream;
use serde_json::json;
use std::time::Duration;

use crate::state::AppState;

#[derive(serde::Deserialize)]
pub struct StreamParams {
    pub replay: Option<u64>,
}

/// SSE feed of newly indexed names. Replays up to `replay` (default
/// 20, cap 500) most recent entries, then follows live.
pub async fn v1_stream(
    State(state): State<std::sync::Arc<AppState>>,
    QueryParams(params): QueryParams<StreamParams>,
) -> Result<
    Sse<impl Stream<Item = Result<Event, Infallible>>>,
    (axum::http::StatusCode, &'static str),
> {
    // Long-lived connections: bound them globally so streams can't be
    // used to exhaust server resources.
    let Ok(permit) = stream_permits().try_acquire_owned() else {
        metrics::counter!("subscan_stream_rejected_total").increment(1);
        return Err((
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "too many stream connections\n",
        ));
    };
    metrics::counter!("subscan_requests_total").increment(1);

    let replay = params.replay.unwrap_or(20).min(500);
    let latest = state.recent.latest_seq();
    let mut cursor = latest.saturating_sub(replay);

    let state = state.clone();
    let stream = async_stream::stream! {
        let _permit = permit;
        for entry in state.recent.after(cursor) {
            cursor = entry.seq;
            yield Ok::<_, Infallible>(name_event(&entry.seq.to_string(), &entry.name));
        }

        let mut idle_ticks: u64 = 0;
        loop {
            tokio::time::sleep(Duration::from_millis(700)).await;

            let fresh = state.recent.after(cursor);
            if fresh.is_empty() {
                idle_ticks += 1;
                if idle_ticks % 30 == 0 {
                    yield Ok(Event::default().comment("keepalive"));
                }
                continue;
            }
            idle_ticks = 0;
            for entry in fresh {
                cursor = entry.seq;
                yield Ok(name_event(&entry.seq.to_string(), &entry.name));
            }
        }
    };

    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

fn name_event(id: &str, name: &str) -> Event {
    Event::default()
        .id(id)
        .event("name")
        .data(json!({ "name": name }).to_string())
}

/// Ranked apexes by subdomain count, from the nightly artifact.
pub async fn v1_top(
    State(state): State<std::sync::Arc<AppState>>,
    QueryParams(params): QueryParams<TopParams>,
) -> axum::Json<serde_json::Value> {
    let n = params.n.unwrap_or(50).min(10_000);
    let table = state.top.read().unwrap();
    let rows: Vec<serde_json::Value> = table
        .iter()
        .take(n as usize)
        .map(|(apex, count)| serde_json::json!({"apex": apex, "count": count}))
        .collect();
    let total = table.len();
    axum::Json(serde_json::json!({"total": total, "results": rows}))
}

#[derive(serde::Deserialize)]
pub struct TopParams {
    pub n: Option<u64>,
}

#[derive(serde::Deserialize)]
pub struct FindParams {
    pub q: Option<String>,
    pub limit: Option<usize>,
}

static FIND_PERMITS: std::sync::OnceLock<tokio::sync::Semaphore> = std::sync::OnceLock::new();

fn find_permits() -> &'static tokio::sync::Semaphore {
    FIND_PERMITS.get_or_init(|| tokio::sync::Semaphore::new(2))
}

fn stream_permits() -> Arc<tokio::sync::Semaphore> {
    static CELL: std::sync::OnceLock<Arc<tokio::sync::Semaphore>> = std::sync::OnceLock::new();
    const MAX_STREAM_CONNECTIONS: usize = 100;
    CELL.get_or_init(|| Arc::new(tokio::sync::Semaphore::new(MAX_STREAM_CONNECTIONS)))
        .clone()
}

/// Substring search across all stored names. Free, shares the daily
/// quota; at most 2 scans run concurrently to protect /search latency.
pub async fn v1_find(
    State(state): State<std::sync::Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<std::net::SocketAddr>,
    headers: axum::http::HeaderMap,
    QueryParams(params): QueryParams<FindParams>,
) -> Result<axum::Json<serde_json::Value>, (axum::http::StatusCode, String)> {
    let ip = crate::ratelimit::client_ip(addr, &headers, state.trust_proxy);
    let decision = state.limiter.check(&ip);
    metrics::counter!("subscan_requests_total").increment(1);
    if matches!(decision, crate::ratelimit::RateDecision::Reject { .. }) {
        metrics::counter!("subscan_rate_limited_total").increment(1);
        return Err((
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            "daily rate limit exceeded\n".into(),
        ));
    }

    let Some(q) = params.q.as_deref().map(str::trim).filter(|q| !q.is_empty()) else {
        return Err((
            axum::http::StatusCode::BAD_REQUEST,
            "missing required parameter: q\n".into(),
        ));
    };
    if q.len() < 3 {
        return Err((
            axum::http::StatusCode::BAD_REQUEST,
            "query too short (min 3 chars)\n".into(),
        ));
    }

    let _permit = find_permits().acquire().await.unwrap();
    metrics::counter!("subscan_find_scans_total").increment(1);

    let cap = params.limit.unwrap_or(1000).min(5000);
    let q_owned = q.to_string();
    // Scans are CPU/IO heavy: run off the async reactor.
    let hits = tokio::task::spawn_blocking(move || state.index.find(&q_owned, cap))
        .await
        .map_err(|e| (axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| (axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(axum::Json(serde_json::json!({
        "query": q,
        "total": hits.len(),
        "results": hits,
    })))
}
