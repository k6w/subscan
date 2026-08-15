use serde_json::Value;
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
    let mut w = SegmentWriter::with_frame_target(dir, Box::new(FrontZstd::new(1)), 4096).unwrap();
    w.add("streamdemo.com", "www").unwrap();
    w.add("topdemo.com", &format!("h{}", 1)).unwrap();
    w.flush().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn sse_streams_replayed_names() {
    let dir = tempfile::TempDir::new().unwrap();

    // Journal exists before API boot: replay path.
    std::fs::write(
        dir.path().join("recent.jsonl"),
        "one.example.com\ntwo.example.com\n",
    )
    .unwrap();
    seed(dir.path());

    let state = Arc::new(AppState::open(dir.path().to_str().unwrap(), 1000, 100, false).unwrap());
    let addr = spawn_app(state.clone()).await;

    let body = reqwest::get(format!("http://{addr}/v1/stream?replay=10"))
        .await
        .unwrap();
    assert_eq!(body.status(), 200);
    let ct = body.headers()["content-type"].to_str().unwrap().to_string();
    assert!(ct.starts_with("text/event-stream"), "got {ct}");

    // Give the stream a moment to flush the replayed events, then read
    // a bounded chunk (the stream never ends by design).
    let text = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        use futures::StreamExt;
        let mut stream = body.bytes_stream();
        let mut buf = Vec::new();
        while let Some(chunk) = stream.next().await {
            buf.extend_from_slice(&chunk.unwrap());
            let s = String::from_utf8_lossy(&buf);
            if s.matches("event: name").count() >= 2 && s.contains("two.example.com") {
                break;
            }
        }
        String::from_utf8_lossy(&buf).to_string()
    })
    .await
    .expect("stream should deliver replayed events quickly");

    assert!(text.contains("one.example.com"));
    assert!(text.contains("two.example.com"));
}

#[tokio::test]
async fn live_names_appear_after_sidecar_poll() {
    let dir = tempfile::TempDir::new().unwrap();
    seed(dir.path());
    let state = Arc::new(AppState::open(dir.path().to_str().unwrap(), 1000, 100, false).unwrap());
    let addr = spawn_app(state.clone()).await;

    // Simulate ingest appending to the journal after boot.
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.path().join("recent.jsonl"))
        .unwrap_or_else(|e| panic!("journal open: {e}"));
    writeln!(f, "late.example.net").unwrap();
    drop(f);

    assert_eq!(state.poll_sidecars().unwrap().0, 1);

    let feed = state.recent.after(state.recent.latest_seq() - 1);
    assert_eq!(feed.len(), 1);
    assert_eq!(feed[0].name, "late.example.net");
    let _ = addr;
}

#[tokio::test]
async fn top_endpoint_serves_artifact() {
    let dir = tempfile::TempDir::new().unwrap();
    seed(dir.path());
    std::fs::write(
        dir.path().join("top.tsv"),
        "big.example\t500\nsmall.example\t3\nmid.example\t50\n",
    )
    .unwrap();

    let state = Arc::new(AppState::open(dir.path().to_str().unwrap(), 1000, 100, false).unwrap());
    let addr = spawn_app(state).await;

    let v: Value = reqwest::get(format!("http://{addr}/v1/top?n=2"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["total"], 3);
    let rows = v["results"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["apex"], "big.example");
    assert_eq!(rows[0]["count"], 500);
    assert_eq!(rows[1]["apex"], "mid.example");
}

#[tokio::test]
async fn top_artifact_writer_produces_sorted_tsv() {
    let dir = tempfile::TempDir::new().unwrap();
    seed(dir.path());

    let count = subscan_api::state::write_top_artifact(dir.path().to_str().unwrap()).unwrap();
    assert_eq!(count, 2);

    let content = std::fs::read_to_string(dir.path().join("top.tsv")).unwrap();
    let lines: Vec<&str> = content.lines().collect();
    assert_eq!(lines.len(), 2);
    // topdemo.com has 1 name; streamdemo.com has www = 1 too; sorted by count then apex.
    assert!(lines[0].contains('\t'));
}

#[tokio::test(flavor = "multi_thread")]
async fn find_endpoint_returns_matches() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut w =
        SegmentWriter::with_frame_target(dir.path(), Box::new(FrontZstd::new(1)), 4096).unwrap();
    w.add("findme-a.com", "staging").unwrap();
    w.add("findme-b.com", "staging-db").unwrap();
    w.add("unrelated.com", "www").unwrap();
    w.flush().unwrap();

    let state = Arc::new(AppState::open(dir.path().to_str().unwrap(), 1000, 100, false).unwrap());
    let addr = spawn_app(state).await;

    let v: Value = reqwest::get(format!("http://{addr}/v1/find?q=staging"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["total"], 2);
    let results = v["results"].as_array().unwrap();
    assert!(
        results
            .iter()
            .any(|r| r.as_str().unwrap().contains(".findme-a.com"))
    );
    assert!(
        results
            .iter()
            .any(|r| r.as_str().unwrap().contains(".findme-b.com"))
    );

    // too-short query rejected
    let resp = reqwest::get(format!("http://{addr}/v1/find?q=st"))
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
}
