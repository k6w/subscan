use std::sync::atomic::Ordering;

use crate::{Ingestor, write_progress_line};

pub const DEFAULT_LIST: &str = "light";
const BASE: &str = "https://raw.githubusercontent.com/hagezi/dns-blocklists/main";

fn list_file(name: &str) -> String {
    // The repo serves wildcard-format lists (one "*.domain" per line).
    match name {
        "light" | "normal" | "pro" | "proplus" | "ultimate" => {
            format!("{BASE}/wildcard/{name}.txt")
        }
        "tif-medium" => format!("{BASE}/wildcard/tif-medium.txt"),
        other => format!("{BASE}/wildcard/{other}.txt"),
    }
}

/// Import HaGeZi domain blocklists. These are curated public lists of
/// real-world domains — a cheap, no-auth bulk source that exercises
/// the whole pipeline.
pub fn run(ingestor: &Ingestor, opts: &crate::Options) -> Result<(), String> {
    let list = opts
        .flags
        .get("list")
        .cloned()
        .unwrap_or_else(|| DEFAULT_LIST.to_string());
    let custom = opts.flags.get("url").cloned();
    let url = custom.unwrap_or_else(|| list_file(&list));

    let client = reqwest::blocking::Client::builder()
        .user_agent("subscan-backfill/0.1")
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .map_err(|e| e.to_string())?;

    write_progress_line(format!("fetching {url}"));
    let body = client
        .get(&url)
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("fetch failed: {e}"))?
        .text()
        .map_err(|e| e.to_string())?;

    let mut lines = 0usize;
    for line in body.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('!') {
            continue;
        }
        // Wildcard format: one "*.domain" per line.
        let host = line
            .split_whitespace()
            .next()
            .unwrap_or(line)
            .trim_start_matches("*.")
            .to_string();
        ingestor.ingest(&host);
        lines += 1;
        if lines % 50_000 == 0 {
            write_progress_line(format!(
                "{lines} lines processed, {} names so far",
                ingestor.names.load(Ordering::Relaxed)
            ));
        }
    }

    write_progress_line(format!("{list} list done: {lines} lines"));
    Ok(())
}
