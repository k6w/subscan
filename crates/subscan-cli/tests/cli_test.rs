use std::net::SocketAddr;
use std::process::Command;
use std::sync::Arc;

use subscan_api::{build_router, state::AppState};
use subscan_codec::FrontZstd;
use subscan_index::SegmentWriter;

async fn spawn_server(dir: &std::path::Path) -> SocketAddr {
    let state = Arc::new(AppState::open(dir.to_str().unwrap(), 5, 100, false).unwrap());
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
        w.add("clidemo.com", sub).unwrap();
    }
    w.flush().unwrap();
}

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_subscan")
}

#[tokio::test(flavor = "multi_thread")]
async fn cli_text_json_and_errors_end_to_end() {
    let dir = tempfile::TempDir::new().unwrap();
    seed(dir.path());
    let addr = spawn_server(dir.path()).await;
    let server = format!("http://{addr}");

    // text
    let out = Command::new(bin())
        .args(["search", "clidemo.com", "--server", &server])
        .output()
        .unwrap();
    if !out.status.success() || String::from_utf8_lossy(&out.stdout) != "api\nmail\nwww\n" {
        panic!(
            "status={:?} stdout={:?} stderr={:?}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // json
    let out = Command::new(bin())
        .args([
            "search",
            "clidemo.com",
            "--format",
            "json",
            "--server",
            &server,
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["total"], 3);

    // limit flag
    let out = Command::new(bin())
        .args(["search", "clidemo.com", "--limit", "1", "--server", &server])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "api\n");

    // subdomain rejected -> usage exit code
    let out = Command::new(bin())
        .args(["search", "www.clidemo.com", "--server", &server])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("eTLD+1"));

    // unknown apex -> success with empty output
    let out = Command::new(bin())
        .args(["search", "zzqx-not-a-real-domain.com", "--server", &server])
        .output()
        .unwrap();
    if !out.status.success() {
        panic!(
            "status={:?} stdout={:?} stderr={:?}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    assert!(out.stdout.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn cli_rate_limited_exit_code_and_output_file() {
    let dir = tempfile::TempDir::new().unwrap();
    seed(dir.path());
    let addr = spawn_server(dir.path()).await; // quota 5
    let server = format!("http://{addr}");

    let outfile = dir.path().join("out.txt");

    for _ in 0..5 {
        let st = Command::new(bin())
            .args([
                "search",
                "clidemo.com",
                "--server",
                &server,
                "--output",
                outfile.to_str().unwrap(),
            ])
            .status()
            .unwrap();
        assert!(st.success(), "calls within quota must exit 0");
    }

    let sixth = Command::new(bin())
        .args(["search", "clidemo.com", "--server", &server, "--verbose"])
        .output()
        .unwrap();
    assert_eq!(sixth.status.code(), Some(3), "rate limited must exit 3");
    assert!(
        String::from_utf8_lossy(&sixth.stderr).contains("rate limit"),
        "stderr explains the rate limit"
    );

    // output file written by the successful runs
    let content = std::fs::read_to_string(&outfile).unwrap();
    assert_eq!(content, "api\nmail\nwww\n");
}
