use std::sync::atomic::Ordering;

use crate::{Ingestor, write_progress_line};

/// Replay retired RFC 6962 CT logs from Internet Archive snapshots of
/// their `get-entries` endpoints. Long-running and fully resumable:
/// progress per snapshot URL is persisted in the ingest cursor store.
pub async fn run(ingestor: &Ingestor, opts: &crate::Options) -> Result<(), String> {
    let log_url = opts
        .flags
        .get("log-url")
        .ok_or("missing --log-url (retired log base URL)")?
        .trim_end_matches('/')
        .to_string();
    let limit: u64 = opts
        .flags
        .get("limit")
        .and_then(|v| v.parse().ok())
        .unwrap_or(u64::MAX);

    let client = reqwest::Client::builder()
        .user_agent("subscan-backfill/0.1")
        .timeout(std::time::Duration::from_secs(180))
        .build()
        .map_err(|e| e.to_string())?;

    // 1. Ask the Wayback CDX API for every archived get-entries URL.
    let cdx = format!(
        "http://web.archive.org/cdx/search/cdx?url={}/ct/v1/get-entries*&output=json&fl=timestamp,original,statuscode&filter=statuscode:200&collapse=urlkey",
        urlenc(&log_url)
    );

    write_progress_line("querying Wayback CDX index");
    let body = client
        .get(&cdx)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("CDX query failed: {e}"))?
        .text()
        .await
        .map_err(|e| e.to_string())?;

    let rows: Vec<Vec<String>> =
        serde_json::from_str(&body).map_err(|e| format!("unexpected CDX response: {e}"))?;
    if rows.len() < 2 {
        write_progress_line("no archived snapshots found for this log");
        return Ok(());
    }
    let snapshots: Vec<(String, String)> = rows[1..]
        .iter()
        .filter_map(|r| Some((r.first()?.clone(), r.get(1)?.clone())))
        .take(limit as usize)
        .collect();
    write_progress_line(format!("{} snapshots to replay", snapshots.len()));

    // 2. Cursor store keyed by snapshot original URL.
    let cursors = subscan_ctlog::cursors::CursorStore::open(
        std::path::Path::new(&opts.data_dir).join("backfill-cursors.db"),
    )
    .map_err(|e| e.to_string())?;

    let mut done = 0usize;
    for (timestamp, original) in &snapshots {
        if let Ok(Some(_)) = cursors.get(original) {
            done += 1;
            continue;
        }

        let wayback = format!("https://web.archive.org/web/{timestamp}id_/{original}");
        write_progress_line(format!("fetching {wayback}"));

        match fetch_and_ingest(&client, ingestor, &wayback).await {
            Ok(count) => {
                let _ = cursors.set(
                    original,
                    subscan_ctlog::cursors::CursorKind::Rfc6962,
                    count,
                    now(),
                );
            }
            Err(e) => {
                write_progress_line(format!("snapshot failed ({e}); skipping"));
            }
        }

        done += 1;
        if done % 10 == 0 {
            write_progress_line(format!(
                "{done}/{} snapshots, {} names so far",
                snapshots.len(),
                ingestor.names.load(Ordering::Relaxed)
            ));
        }
        // Politeness: web.archive.org rate limits aggressively.
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    }

    write_progress_line(format!("replay complete: {done} snapshots processed"));
    Ok(())
}

async fn fetch_and_ingest(
    client: &reqwest::Client,
    ingestor: &Ingestor,
    wayback_url: &str,
) -> Result<u64, String> {
    let body = client
        .get(wayback_url)
        .header("accept", "application/json")
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("fetch: {e}"))?
        .text()
        .await
        .map_err(|e| e.to_string())?;

    // Archived get-entries responses are sometimes wrapped in HTML by
    // the archive; bail out cleanly when we don't see raw JSON.
    let trimmed = body.trim_start();
    if !trimmed.starts_with('{') {
        return Err("snapshot is not raw JSON".to_string());
    }

    let entries =
        subscan_ctlog::rfc6962::parse_get_entries(&body).map_err(|e| format!("parse: {e}"))?;

    let mut certs = 0u64;
    for entry in entries {
        let der = match entry {
            Ok(subscan_ctlog::rfc6962::LogEntryDer::Certificate(d)) => d,
            Ok(subscan_ctlog::rfc6962::LogEntryDer::PrecertTbs { tbs, .. }) => tbs,
            Err(_) => continue,
        };
        certs += 1;
        for name in subscan_parse::extract_names(&der).unwrap_or_default() {
            ingestor.ingest(&name);
        }
    }
    Ok(certs)
}

fn urlenc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
