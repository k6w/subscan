use std::sync::atomic::Ordering;

use crate::{Ingestor, write_progress_line};

const CDX_URL: &str = "https://web.archive.org/cdx/search/cdx";

/// Wayback Machine CDX API importer. Queries the CDX index for archived
/// URLs and extracts unique hostnames.
///
/// Flags:
///   --tlds FILE     File with one TLD/domain per line (default: top 50 TLDs)
///   --limit N       Max results per query (default: 100000)
///   --politeness MS Delay between requests (default: 1100)
const BUILT_IN_DOMAINS: &[&str] = &[
    "google.com",
    "facebook.com",
    "youtube.com",
    "twitter.com",
    "instagram.com",
    "linkedin.com",
    "github.com",
    "amazon.com",
    "microsoft.com",
    "apple.com",
    "netflix.com",
    "reddit.com",
    "wikipedia.org",
    "yahoo.com",
    "twitch.tv",
    "tiktok.com",
    "discord.com",
    "slack.com",
    "zoom.us",
    "spotify.com",
    "cloudflare.com",
    "wordpress.org",
    "ubuntu.com",
    "debian.org",
    "apache.org",
    "mozilla.org",
    "w3.org",
    "ietf.org",
    "example.com",
    "test.com",
    "localhost.com",
];

pub fn run(ingestor: &Ingestor, opts: &crate::Options) -> Result<(), String> {
    let limit: u64 = opts
        .flags
        .get("limit")
        .and_then(|v| v.parse().ok())
        .unwrap_or(100_000);
    let politeness_ms: u64 = opts
        .flags
        .get("politeness")
        .and_then(|v| v.parse().ok())
        .unwrap_or(1100);

    let domains = if let Some(path) = opts.flags.get("tlds") {
        std::fs::read_to_string(path)
            .map_err(|e| format!("failed to read --tlds: {e}"))?
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .collect::<Vec<_>>()
    } else {
        BUILT_IN_DOMAINS.iter().map(|s| s.to_string()).collect()
    };

    let client = reqwest::blocking::Client::builder()
        .user_agent("subscan-backfill/0.1")
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .map_err(|e| e.to_string())?;

    write_progress_line(format!(
        "querying Wayback CDX for {} domains",
        domains.len()
    ));

    for (i, domain) in domains.iter().enumerate() {
        let params = [
            ("url", format!("*.{domain}")),
            ("matchType", "domain".to_string()),
            ("output", "json".to_string()),
            ("fl", "original".to_string()),
            ("collapse", "urlkey".to_string()),
            ("limit", limit.to_string()),
        ];

        match client.get(CDX_URL).query(&params).send() {
            Ok(resp) => {
                if !resp.status().is_success() {
                    write_progress_line(format!(
                        "[{}/{}] {domain}: HTTP {}",
                        i + 1,
                        domains.len(),
                        resp.status()
                    ));
                    continue;
                }
                match resp.text() {
                    Ok(body) => {
                        let parsed: Result<serde_json::Value, _> = serde_json::from_str(&body);
                        match parsed {
                            Ok(val) => {
                                let mut count = 0usize;
                                if let Some(arr) = val.as_array() {
                                    // First element is the header
                                    for entry in arr.iter().skip(1) {
                                        if let Some(url_str) = entry.as_str() {
                                            // Extract hostname from URL
                                            if let Some(host) = url_str
                                                .split("://")
                                                .nth(1)
                                                .and_then(|h| h.split(['/', '?', '#']).next())
                                            {
                                                if !host.is_empty() {
                                                    ingestor.ingest(host);
                                                    count += 1;
                                                }
                                            }
                                        }
                                    }
                                }
                                write_progress_line(format!(
                                    "[{}/{}] {domain}: {count} hostnames",
                                    i + 1,
                                    domains.len()
                                ));
                            }
                            Err(e) => {
                                write_progress_line(format!(
                                    "[{}/{}] {domain}: JSON parse error: {e}",
                                    i + 1,
                                    domains.len()
                                ));
                            }
                        }
                    }
                    Err(e) => {
                        write_progress_line(format!(
                            "[{}/{}] {domain}: read error: {e}",
                            i + 1,
                            domains.len()
                        ));
                    }
                }
            }
            Err(e) => {
                write_progress_line(format!(
                    "[{}/{}] {domain}: request error: {e}",
                    i + 1,
                    domains.len()
                ));
            }
        }

        std::thread::sleep(std::time::Duration::from_millis(politeness_ms));
    }

    write_progress_line(format!(
        "Wayback CDX done: {} total names",
        ingestor.names.load(Ordering::Relaxed)
    ));
    Ok(())
}
