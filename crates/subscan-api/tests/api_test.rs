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

fn seed(dir: &std::path::Path, apexes: &[(&str, Vec<&str>)]) {
    let mut w = SegmentWriter::with_frame_target(dir, Box::new(FrontZstd::new(1)), 1024).unwrap();
    for (apex, subs) in apexes {
        for s in subs {
            w.add(apex, s).unwrap();
        }
    }
    w.flush().unwrap();
}

struct App {
    addr: SocketAddr,
    state: Arc<AppState>,
}

impl App {
    async fn start_with_limit(dir: &std::path::Path, limit: u32) -> Self {
        let state = Arc::new(AppState::open(dir.to_str().unwrap(), limit, 1000, false).unwrap());
        let addr = spawn_app(state.clone()).await;
        Self { addr, state }
    }

    async fn start(dir: &std::path::Path) -> Self {
        Self::start_with_limit(dir, 1_000_000).await
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }
}

#[tokio::test]
async fn text_format_streams_all_names() {
    let dir = tempfile::TempDir::new().unwrap();
    seed(
        dir.path(),
        &[("sampledomain.com", vec!["www", "mail", "api", "zzz-last"])],
    );
    let app = App::start(dir.path()).await;

    let body = reqwest::get(app.url("/v1/search?apex=sampledomain.com"))
        .await
        .unwrap();
    assert_eq!(body.status(), 200);
    assert!(
        body.headers()
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("text/plain")
    );
    assert_eq!(body.headers().get("x-total-count").unwrap(), "4");

    let text = body.text().await.unwrap();
    assert_eq!(text, "api\nmail\nwww\nzzz-last\n");
}

#[tokio::test]
async fn limit_truncates_results() {
    let dir = tempfile::TempDir::new().unwrap();
    seed(
        dir.path(),
        &[("sampledomain.com", vec!["a", "b", "c", "d", "e"])],
    );
    let app = App::start(dir.path()).await;

    let body = reqwest::get(app.url("/v1/search?apex=sampledomain.com&limit=2"))
        .await
        .unwrap();
    assert_eq!(body.headers().get("x-total-count").unwrap(), "5");
    assert_eq!(body.text().await.unwrap(), "a\nb\n");
}

#[tokio::test]
async fn json_format_shape() {
    let dir = tempfile::TempDir::new().unwrap();
    seed(dir.path(), &[("jsonysite.net", vec!["one"])]);
    let app = App::start(dir.path()).await;

    let body = reqwest::get(app.url("/v1/search?apex=jsonysite.net&format=json"))
        .await
        .unwrap();
    let v: serde_json::Value = body.json().await.unwrap();
    assert_eq!(v["apex"], "jsonysite.net");
    assert_eq!(v["total"], 1);
    assert_eq!(v["subdomains"][0], "one");
}

#[tokio::test]
async fn csv_format_shape() {
    let dir = tempfile::TempDir::new().unwrap();
    seed(dir.path(), &[("csvsite.com", vec!["x", "y"])]);
    let app = App::start(dir.path()).await;

    let body = reqwest::get(app.url("/v1/search?apex=csvsite.com&format=csv"))
        .await
        .unwrap();
    assert_eq!(body.text().await.unwrap(), "subdomain\nx\ny\n");
}

#[tokio::test]
async fn unknown_apex_is_empty_200() {
    let dir = tempfile::TempDir::new().unwrap();
    let app = App::start(dir.path()).await;

    let resp = reqwest::get(app.url("/v1/search?apex=never-heard-of.info"))
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.text().await.unwrap(), "");
}

#[tokio::test]
async fn bad_requests_rejected() {
    let dir = tempfile::TempDir::new().unwrap();
    let app = App::start(dir.path()).await;

    let missing = reqwest::get(app.url("/v1/search")).await.unwrap();
    assert_eq!(missing.status(), 400);

    let garbage = reqwest::get(app.url("/v1/search?apex=%20%20"))
        .await
        .unwrap();
    assert_eq!(garbage.status(), 400);

    let not_apex = reqwest::get(app.url("/v1/search?apex=mail.csvsite.com"))
        .await
        .unwrap();
    assert_eq!(not_apex.status(), 400);

    let bad_format = reqwest::get(app.url("/v1/search?apex=sampledomain.com&format=xml"))
        .await
        .unwrap();
    assert_eq!(bad_format.status(), 400);
}

#[tokio::test]
async fn rate_limit_enforced_with_headers() {
    let dir = tempfile::TempDir::new().unwrap();
    seed(dir.path(), &[("rllimitsite.com", vec!["a"])]);
    let app = App::start_with_limit(dir.path(), 3).await;

    let client = reqwest::Client::new();
    let mut last = None;
    for _ in 0..3 {
        last = Some(
            client
                .get(app.url("/v1/search?apex=rllimitsite.com"))
                .send()
                .await
                .unwrap(),
        );
    }
    let third = last.unwrap();
    assert_eq!(third.headers().get("x-ratelimit-limit").unwrap(), "3");
    assert_eq!(third.headers().get("x-ratelimit-remaining").unwrap(), "0");

    let fourth = client
        .get(app.url("/v1/search?apex=rllimitsite.com"))
        .send()
        .await
        .unwrap();
    assert_eq!(fourth.status(), 429);
    assert!(fourth.headers().get("retry-after").is_some());

    let health = client.get(app.url("/healthz")).send().await.unwrap();
    assert_eq!(health.status(), 200);
}

#[tokio::test]
async fn live_reload_visible_without_restart() {
    let dir = tempfile::TempDir::new().unwrap();
    seed(dir.path(), &[("livesite.net", vec!["first"])]);

    let mut writer =
        SegmentWriter::with_frame_target(dir.path(), Box::new(FrontZstd::new(1)), 1024).unwrap();

    let app = App::start(dir.path()).await;
    let client = reqwest::Client::new();

    assert_eq!(
        client
            .get(app.url("/v1/search?apex=livesite.net"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        "first\n"
    );

    writer.add("livesite.net", "second").unwrap();
    writer.add("freshsite.org", "only").unwrap();
    writer.flush().unwrap();

    assert!(app.state.reload_index() > 0);

    let updated = client
        .get(app.url("/v1/search?apex=livesite.net"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(updated, "first\nsecond\n");

    let fresh = client
        .get(app.url("/v1/search?apex=freshsite.org"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(fresh, "only\n");
}

#[tokio::test]
async fn metrics_and_health_endpoints() {
    let dir = tempfile::TempDir::new().unwrap();
    seed(dir.path(), &[("metricssite.dev", vec!["a"])]);
    let app = App::start(dir.path()).await;

    let client = reqwest::Client::new();
    client
        .get(app.url("/v1/search?apex=metricssite.dev"))
        .send()
        .await
        .unwrap();

    let health: serde_json::Value = client
        .get(app.url("/healthz"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["status"], "ok");
    assert!(health["index_records"].as_u64().unwrap() > 0);

    let spec = client.get(app.url("/openapi.json")).send().await.unwrap();
    assert_eq!(spec.status(), 200);

    let metrics = client
        .get(app.url("/metrics"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        metrics.contains("subscan_requests_total"),
        "metrics must expose request counter"
    );
}
