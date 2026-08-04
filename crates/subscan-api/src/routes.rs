use axum::Json;
use axum::body::Body;
use axum::extract::{ConnectInfo, Query as QueryParams, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::json;

use subscan_normalize::canonicalize;

use crate::ratelimit::{RateDecision, client_ip};
use crate::state::{AppState, rate_headers};

#[derive(serde::Deserialize)]
pub struct SearchParams {
    pub apex: Option<String>,
    pub format: Option<String>,
    pub limit: Option<usize>,
}

pub async fn search(
    State(state): State<std::sync::Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    QueryParams(params): QueryParams<SearchParams>,
) -> Response {
    let started = crate::ratelimit::Started::now();
    let ip = client_ip(addr, &headers, state.trust_proxy);

    let decision = state.limiter.check(&ip);
    metrics::counter!("subscan_requests_total").increment(1);

    if matches!(decision, RateDecision::Reject { .. }) {
        metrics::counter!("subscan_rate_limited_total").increment(1);
        let mut resp =
            (StatusCode::TOO_MANY_REQUESTS, "daily rate limit exceeded\n").into_response();
        for (k, v) in rate_headers(&decision, &state.limiter) {
            resp.headers_mut()
                .insert(k, HeaderValue::from_str(&v).unwrap());
        }
        if let RateDecision::Reject { reset_in_secs } = decision {
            resp.headers_mut()
                .insert("Retry-After", HeaderValue::from(reset_in_secs));
        }
        return resp;
    }

    let Some(apex_raw) = params.apex.as_deref() else {
        return bad_request("missing required parameter: apex\n", &decision, &state);
    };

    let candidate = match canonicalize(apex_raw) {
        Ok(c) => c,
        Err(e) => {
            return bad_request(&format!("invalid apex: {e}\n"), &decision, &state);
        }
    };

    let is_apex = subscan_normalize::split(&candidate)
        .map(|s| s.subdomain.is_none())
        .unwrap_or(false);
    if !is_apex {
        return bad_request(
            "apex must be an eTLD+1 (registrable domain), not a subdomain\n",
            &decision,
            &state,
        );
    }

    let apex = candidate.into_string();

    let names = match state.index.lookup(&apex) {
        Ok(Some(names)) => names,
        Ok(None) => Vec::new(),
        Err(e) => {
            metrics::counter!("subscan_errors_total").increment(1);
            tracing::error!(%apex, error = %e, "lookup failed");
            return internal_error();
        }
    };

    let total = names.len();
    let names = match params.limit {
        Some(limit) => &names[..limit.min(total)],
        None => &names[..],
    };

    let format = params.format.as_deref().unwrap_or("text");
    let mut resp = match format {
        "text" => text_response(names),
        "json" => json_response(&apex, total, names),
        "csv" => csv_response(names),
        _ => {
            return bad_request(
                "unsupported format: use text (default), json or csv\n",
                &decision,
                &state,
            );
        }
    };

    for (k, v) in rate_headers(&decision, &state.limiter) {
        resp.headers_mut()
            .insert(k, HeaderValue::from_str(&v).unwrap());
    }
    resp.headers_mut().insert(
        "X-Total-Count",
        HeaderValue::from_str(&total.to_string()).unwrap(),
    );

    metrics::histogram!("subscan_lookup_microseconds").record(started.elapsed_micros() as f64);
    resp
}

fn with_common_headers(mut resp: Response) -> Response {
    resp.headers_mut().insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    resp
}

fn text_response(names: &[String]) -> Response {
    // Stream one name per line so huge apexes never buffer fully in
    // memory beyond the lookup itself.
    let chunks: Vec<Result<String, std::io::Error>> = names
        .chunks(512)
        .map(|chunk| {
            Ok(chunk
                .iter()
                .map(|n| n.as_str())
                .collect::<Vec<_>>()
                .join("\n")
                + "\n")
        })
        .collect();
    let stream = futures::stream::iter(chunks);
    with_common_headers(
        Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
            .body(Body::from_stream(stream))
            .unwrap(),
    )
}

fn csv_response(names: &[String]) -> Response {
    let mut body = String::from("subdomain\n");
    for name in names {
        body.push_str(name);
        body.push('\n');
    }
    with_common_headers(
        (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/csv; charset=utf-8")],
            body,
        )
            .into_response(),
    )
}

fn json_response(apex: &str, total: usize, names: &[String]) -> Response {
    with_common_headers(
        Json(json!({
            "apex": apex,
            "total": total,
            "subdomains": names,
        }))
        .into_response(),
    )
}

fn bad_request(msg: &str, decision: &RateDecision, limiter: &crate::state::AppState) -> Response {
    let mut resp = (StatusCode::BAD_REQUEST, msg.to_string()).into_response();
    for (k, v) in rate_headers(decision, &limiter.limiter) {
        resp.headers_mut()
            .insert(k, HeaderValue::from_str(&v).unwrap());
    }
    with_common_headers(resp)
}

fn internal_error() -> Response {
    with_common_headers((StatusCode::INTERNAL_SERVER_ERROR, "internal error\n").into_response())
}

pub async fn healthz(State(state): State<std::sync::Arc<AppState>>) -> Response {
    Json(json!({
        "status": "ok",
        "index_records": state.index.total_index_records(),
        "unique_names_estimate": *state.unique_names.read().unwrap(),
    }))
    .into_response()
}

pub async fn openapi() -> Response {
    Json(json!({
        "openapi": "3.0.0",
        "info": {
            "title": "subscan",
            "version": "v1",
            "description": "Subdomain enumeration via Certificate Transparency"
        },
        "paths": {
            "/v1/search": {
                "get": {
                    "summary": "Search the subdomain index by apex domain",
                    "parameters": [
                        {"name": "apex", "in": "query", "required": true, "schema": {"type": "string"}, "description": "Registrable domain (eTLD+1)"},
                        {"name": "format", "in": "query", "required": false, "schema": {"type": "string", "enum": ["text", "json", "csv"]}},
                        {"name": "limit", "in": "query", "required": false, "schema": {"type": "integer"}}
                    ],
                    "responses": {
                        "200": {"description": "Subdomain list"},
                        "400": {"description": "Invalid apex or parameters"},
                        "429": {"description": "Daily rate limit exceeded"}
                    }
                }
            }
        }
    }))
    .into_response()
}
