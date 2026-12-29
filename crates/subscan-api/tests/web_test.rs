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
    for i in 0..250 {
        w.add("webbysite.com", &format!("host{i:03}")).unwrap();
    }
    w.add("webbysite.com", "www").unwrap();
    w.flush().unwrap();
}

struct App {
    addr: SocketAddr,
}

impl App {
    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }
}

async fn start(dir: &std::path::Path) -> App {
    let state = Arc::new(AppState::open(dir.to_str().unwrap(), 1_000_000, 1000, false).unwrap());
    let addr = spawn_app(state).await;
    App { addr }
}

#[tokio::test]
async fn landing_page_shows_counter_and_form() {
    let dir = tempfile::TempDir::new().unwrap();
    seed(dir.path());
    let app = start(dir.path()).await;

    let body = reqwest::get(app.url("/")).await.unwrap();
    assert_eq!(body.status(), 200);
    let html = body.text().await.unwrap();
    assert!(html.contains("Every subdomain"));
    assert!(
        html.contains("index records"),
        "honest counter label present"
    );
    assert!(html.contains("apex-input"));
}

#[tokio::test]
async fn search_page_renders_paginated_results() {
    let dir = tempfile::TempDir::new().unwrap();
    seed(dir.path());
    let app = start(dir.path()).await;

    let body = reqwest::get(app.url("/search?q=webbysite.com"))
        .await
        .unwrap();
    assert_eq!(body.status(), 200);
    let html = body.text().await.unwrap();

    assert!(html.contains("<strong>251</strong> subdomains for"));
    assert!(
        html.contains("page 1/3"),
        "250 names + www at 100/page = 3 pages"
    );
    assert!(html.contains(">host000<"), "first page starts at host000");
    assert!(
        html.contains("href=\"https://host000.webbysite.com\""),
        "results include a safe open-host action"
    );
    assert!(
        !html.contains(">host100<"),
        "first page must not contain page-2 entries"
    );
    assert!(html.contains("page=2"), "next link present");
    assert!(
        html.contains("/v1/search?apex=webbysite.com&format=json"),
        "export links"
    );
}

#[tokio::test]
async fn search_page_second_page() {
    let dir = tempfile::TempDir::new().unwrap();
    seed(dir.path());
    let app = start(dir.path()).await;

    let html = reqwest::get(app.url("/search?q=webbysite.com&page=2"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(html.contains(">host100<"));
    assert!(html.contains(">host199<"));
    assert!(!html.contains(">host000<"));
    assert!(html.contains("page=3"));
}

#[tokio::test]
async fn search_page_error_states() {
    let dir = tempfile::TempDir::new().unwrap();
    let app = start(dir.path()).await;

    // subdomain input gets a helpful redirect hint
    let html = reqwest::get(app.url("/search?q=www.webbysite.com"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(html.contains("is a subdomain — search its apex"));

    // unknown suffix
    let html = reqwest::get(app.url("/search?q=host.notarealtldxyz"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(html.contains("public suffix"));

    // empty q redirects to landing
    let resp = reqwest::get(app.url("/search")).await.unwrap();
    assert_eq!(resp.url().as_str(), app.url("/"));
}

#[tokio::test]
async fn docs_robots_favicon_assets() {
    let dir = tempfile::TempDir::new().unwrap();
    let app = start(dir.path()).await;

    let docs = reqwest::get(app.url("/docs")).await.unwrap();
    assert_eq!(docs.status(), 200);
    assert!(docs.text().await.unwrap().contains("MCP for agent clients"));

    let robots = reqwest::get(app.url("/robots.txt")).await.unwrap();
    assert!(robots.text().await.unwrap().contains("User-agent"));

    let favicon = reqwest::get(app.url("/favicon.svg")).await.unwrap();
    assert!(
        favicon.headers()["content-type"]
            .to_str()
            .unwrap()
            .contains("svg+xml")
    );

    for (path, kind) in [
        ("/assets/earth.jpg", "image/jpeg"),
        ("/assets/app.webp", "image/webp"),
        ("/assets/tools.webp", "image/webp"),
        ("/assets/rivals.webp", "image/webp"),
    ] {
        let picture = reqwest::get(app.url(path)).await.unwrap();
        assert_eq!(picture.status(), 200);
        assert_eq!(picture.headers()["content-type"], kind);
    }

    let css = reqwest::get(app.url("/assets/style.css")).await.unwrap();
    assert!(css.text().await.unwrap().contains("--accent"));

    let js = reqwest::get(app.url("/assets/app.js")).await.unwrap();
    assert_eq!(js.status(), 200);

    let home = reqwest::get(app.url("/app")).await.unwrap();
    assert_eq!(home.status(), 200);
    assert!(home.text().await.unwrap().contains("Your domains"));
}

#[tokio::test]
async fn fonts_are_served_and_unknown_ones_are_404() {
    let dir = tempfile::TempDir::new().unwrap();
    let app = start(dir.path()).await;

    // Every face the stylesheet names must be compiled in.
    let css = reqwest::get(app.url("/assets/style.css")).await.unwrap();
    let css = css.text().await.unwrap();
    let mut faces = 0;
    for part in css
        .split("url(")
        .filter(|p| p.starts_with("/assets/fonts/"))
    {
        let path = part.split(')').next().unwrap();
        let font = reqwest::get(app.url(path)).await.unwrap();
        assert_eq!(font.status(), 200, "{path}");
        assert_eq!(font.headers()["content-type"], "font/woff2");
        assert_eq!(&font.bytes().await.unwrap()[..4], b"wOF2");
        faces += 1;
    }
    assert_eq!(faces, 2);

    let missing = reqwest::get(app.url("/assets/fonts/nope.woff2"))
        .await
        .unwrap();
    assert_eq!(missing.status(), 404);
}

#[tokio::test]
async fn not_found_page() {
    let dir = tempfile::TempDir::new().unwrap();
    let app = start(dir.path()).await;

    let resp = reqwest::get(app.url("/nonexistent-page")).await.unwrap();
    assert_eq!(resp.status(), 404);
    assert!(resp.text().await.unwrap().contains("404"));
}
