use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;

use subscan_api::{build_router, state::AppState};
use subscan_codec::FrontZstd;
use subscan_index::SegmentWriter;

async fn spawn_app(state: Arc<AppState>) -> SocketAddr {
    let app = build_router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    addr
}

fn seed(dir: &std::path::Path) {
    let mut w = SegmentWriter::with_frame_target(dir, Box::new(FrontZstd::new(1)), 1024).unwrap();
    for sub in ["www", "mail", "api"] {
        w.add("mcpdemo.com", sub).unwrap();
    }
    w.flush().unwrap();
}

async fn rpc(addr: SocketAddr, id: u64, method: &str, params: Value) -> Value {
    let body = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    });
    // MCP 2026-07-28 stateless clients attach protocol metadata per request.
    let resp = reqwest::Client::new()
        .post(format!("http://{addr}/mcp"))
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", "2025-11-25")
        .json(&body)
        .send()
        .await
        .unwrap();
    let resp_status = resp.status();
    let text = resp.text().await.unwrap();
    let parsed = if text.starts_with("event:") || text.contains("data:") {
        for line in text.lines() {
            if let Some(data) = line.strip_prefix("data: ") {
                return serde_json::from_str(data).unwrap_or(json!({}));
            }
        }
        json!({})
    } else {
        serde_json::from_str(&text).unwrap_or_else(|_| {
            panic!(
                "rpc {method} returned non-JSON body (status {}): {text}",
                resp_status
            )
        })
    };
    if parsed.get("error").is_none() && parsed.get("result").is_none() {
        panic!("rpc {method} malformed response (status {resp_status}): {text}");
    }
    parsed
}

#[tokio::test]
async fn full_mcp_conversation() {
    let dir = tempfile::TempDir::new().unwrap();
    seed(dir.path());
    let state = Arc::new(AppState::open(dir.path().to_str().unwrap(), 100, 100, false).unwrap());
    let addr = spawn_app(state).await;

    // initialize
    let init = rpc(
        addr,
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "subscan-test", "version": "0.1"}
        }),
    )
    .await;
    assert_eq!(init["result"]["serverInfo"]["name"], "subscan");

    // tools/list
    let list = rpc(addr, 2, "tools/list", json!({})).await;
    let tools = list["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "search");
    assert!(tools[0]["inputSchema"]["properties"]["apex"].is_object());

    // tools/call — happy path
    let call = rpc(
        addr,
        3,
        "tools/call",
        json!({
            "name": "search",
            "arguments": {"apex": "mcpdemo.com"}
        }),
    )
    .await;
    let text = call["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("total: 3"));
    assert!(text.contains("mail"));

    // tools/call — limit respected
    let limited = rpc(
        addr,
        4,
        "tools/call",
        json!({"name": "search", "arguments": {"apex": "mcpdemo.com", "limit": 1}}),
    )
    .await;
    assert!(
        limited["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("total: 3"),
    );

    // tools/call — validation error
    let bad = rpc(
        addr,
        5,
        "tools/call",
        json!({"name": "search", "arguments": {"apex": "www.mcpdemo.com"}}),
    )
    .await;
    assert!(bad["error"]["message"].as_str().unwrap().contains("eTLD+1"),);

    // unknown tool
    let unknown = rpc(
        addr,
        6,
        "tools/call",
        json!({"name": "nope", "arguments": {}}),
    )
    .await;
    assert!(
        unknown["error"]["message"]
            .as_str()
            .unwrap()
            .contains("unknown tool")
    );
}

#[tokio::test]
async fn mcp_shares_rate_limit_budget() {
    let dir = tempfile::TempDir::new().unwrap();
    seed(dir.path());
    // Tiny quota so the MCP budget exhausts quickly.
    let state = Arc::new(AppState::open(dir.path().to_str().unwrap(), 3, 100, false).unwrap());
    let addr = spawn_app(state).await;

    for id in 10..13u64 {
        let r = rpc(
            addr,
            id,
            "tools/call",
            json!({"name": "search", "arguments": {"apex": "mcpdemo.com"}}),
        )
        .await;
        assert!(r.get("result").is_some(), "calls within quota must succeed");
    }

    let exhausted = rpc(
        addr,
        20,
        "tools/call",
        json!({"name": "search", "arguments": {"apex": "mcpdemo.com"}}),
    )
    .await;
    assert!(
        exhausted["error"]["message"]
            .as_str()
            .unwrap()
            .contains("rate limit"),
        "quota exhaustion must surface as MCP error, got {exhausted}"
    );
}
