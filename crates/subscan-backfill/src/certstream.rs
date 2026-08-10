use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::StreamExt;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;

use crate::{Ingestor, write_progress_line};

/// Real-time CertStream ingestion. Connects to a CertStream server
/// (self-hosted or public) and extracts subdomains from live certificates.
///
/// Flags:
///   --url URL  CertStream WebSocket URL (default: wss://certstream.calidog.io/)
///   --domains FILE  Only keep subdomains matching domains in this file
///
/// Runs until interrupted (Ctrl-C). Designed for long-running background
/// ingestion alongside the main CT log replay.
pub async fn run(ingestor: Arc<Ingestor>, opts: &crate::Options) -> Result<(), String> {
    let ws_url = opts
        .flags
        .get("url")
        .cloned()
        .unwrap_or_else(|| "wss://certstream.calidog.io/".to_string());

    let filter_domains = if let Some(path) = opts.flags.get("domains") {
        let content =
            std::fs::read_to_string(path).map_err(|e| format!("failed to read --domains: {e}"))?;
        let set: std::collections::HashSet<String> = content
            .lines()
            .map(|l| l.trim().to_lowercase())
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .collect();
        Some(set)
    } else {
        None
    };

    write_progress_line(format!("connecting to {ws_url}"));

    let (ws_stream, _) = connect_async(&ws_url)
        .await
        .map_err(|e| format!("websocket connect failed: {e}"))?;

    write_progress_line("connected; streaming certificates (Ctrl-C to stop)");

    let (_, mut read) = ws_stream.split();
    let running = Arc::new(AtomicBool::new(true));

    let ctrl_c_running = running.clone();
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        write_progress_line("shutting down...");
        ctrl_c_running.store(false, Ordering::Relaxed);
    });

    let mut count = 0u64;
    while running.load(Ordering::Relaxed) {
        match read.next().await {
            Some(Ok(Message::Text(text))) => {
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) {
                    if let Some(data) = val.get("data") {
                        if let Some(leaf_cert) = data.get("leaf_cert") {
                            if let Some(all_domains) =
                                leaf_cert.get("all_domains").and_then(|d| d.as_array())
                            {
                                for domain_entry in all_domains {
                                    if let Some(domain) = domain_entry.as_str() {
                                        let domain_lower = domain.to_lowercase();

                                        // Wildcard: extract base domain
                                        let effective = if let Some(stripped) =
                                            domain_lower.strip_prefix("*.")
                                        {
                                            stripped
                                        } else {
                                            &domain_lower
                                        };

                                        // Filter if domain list provided
                                        if let Some(ref filter) = filter_domains {
                                            if !filter.iter().any(|d| effective.ends_with(d)) {
                                                continue;
                                            }
                                        }

                                        ingestor.ingest(effective);
                                        count += 1;

                                        if count % 10_000 == 0 {
                                            write_progress_line(format!(
                                                "certstream: {count} certs, {} names",
                                                ingestor.names.load(Ordering::Relaxed)
                                            ));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Some(Ok(Message::Ping(data))) => {
                // Auto-pong handled by tungstenite
                let _ = data;
            }
            Some(Err(e)) => {
                write_progress_line(format!("websocket error: {e}"));
                break;
            }
            None => {
                write_progress_line("websocket closed by server");
                break;
            }
            _ => {}
        }
    }

    write_progress_line(format!(
        "certstream done: {count} certs processed, {} total names",
        ingestor.names.load(Ordering::Relaxed)
    ));
    Ok(())
}
