use std::io::Read;
use std::sync::atomic::Ordering;

use crate::{Ingestor, write_progress_line};

/// Common Crawl WAT (metadata) importer. Samples WAT files from a
/// crawl, extracting hostnames from URL fields. The full corpus is
/// petabytes; this is deliberately bounded by --max-files.
pub fn run(ingestor: &Ingestor, opts: &crate::Options) -> Result<(), String> {
    let crawl = opts
        .flags
        .get("crawl")
        .cloned()
        .unwrap_or_else(|| "CC-MAIN-2024-10".to_string());
    let max_files: usize = opts
        .flags
        .get("max-files")
        .and_then(|v| v.parse().ok())
        .unwrap_or(3);

    let client = reqwest::blocking::Client::builder()
        .user_agent("subscan-backfill/0.1")
        .timeout(std::time::Duration::from_secs(600))
        .build()
        .map_err(|e| e.to_string())?;

    let paths_url = format!("https://data.commoncrawl.org/crawl-data/{crawl}/wat.paths.gz");
    write_progress_line(format!("fetching {paths_url}"));

    let gz = client
        .get(&paths_url)
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("paths fetch failed: {e}"))?
        .bytes()
        .map_err(|e| e.to_string())?;

    let mut decoder = flate2::read::GzDecoder::new(&gz[..]);
    let mut paths = String::new();
    decoder
        .read_to_string(&mut paths)
        .map_err(|e| e.to_string())?;

    let chosen: Vec<&str> = paths.lines().take(max_files).collect();
    if chosen.is_empty() {
        return Err(format!("no WAT paths listed for {crawl}"));
    }

    for path in &chosen {
        let url = format!("https://data.commoncrawl.org/{path}");
        write_progress_line(format!("fetching {url}"));
        let gz = match client.get(&url).send() {
            Ok(r) => match r.error_for_status() {
                Ok(r) => match r.bytes() {
                    Ok(b) => b,
                    Err(e) => {
                        write_progress_line(format!("skip: {e}"));
                        continue;
                    }
                },
                Err(e) => {
                    write_progress_line(format!("skip: {e}"));
                    continue;
                }
            },
            Err(e) => {
                write_progress_line(format!("skip: {e}"));
                continue;
            }
        };

        let mut decoder = flate2::read::MultiGzDecoder::new(&gz[..]);
        let mut body = String::new();
        if decoder.read_to_string(&mut body).is_err() {
            write_progress_line("skip: decompress failed");
            continue;
        }

        let mut hosts = 0usize;
        for line in body.lines() {
            // WAT is JSONL; the "URL" field carries the source URL.
            let Some(pos) = line.find("\"URL\": \"") else {
                continue;
            };
            let rest = &line[pos + 8..];
            let Some(end) = rest.find('"') else { continue };
            let url_field = &rest[..end];
            let host = url_field
                .split("://")
                .nth(1)
                .and_then(|h| h.split(['/', '?', '#']).next())
                .unwrap_or("");
            if !host.is_empty() && ingestor.ingest(host) || !host.is_empty() {
                ingestor.ingest(host);
            }
            hosts += 1;
            if hosts % 100_000 == 0 {
                write_progress_line(format!(
                    "{hosts} URLs scanned, {} names so far",
                    ingestor.names.load(Ordering::Relaxed)
                ));
            }
        }
        write_progress_line(format!("{path}: {hosts} URLs"));
    }

    Ok(())
}
