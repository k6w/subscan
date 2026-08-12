use crate::{Ingestor, write_progress_line};

const SEARCH_URL: &str = "https://api.bevigil.com/osint/search/domain";

/// BeVigil — mobile app OSINT. Extracts subdomains, URLs, S3 buckets,
/// and API keys from 1M+ Android app binaries.
///
/// Flags:
///   --domains FILE   File with one domain per line (default: built-in)
///   --politeness MS  Delay between requests (default: 1500)
///
/// Requires BEVIGIL_API_KEY (free from bevigil.com — 25 credits personal,
/// 200 credits business email).
const BUILT_IN_DOMAINS: &[&str] = &[
    "google.com",
    "facebook.com",
    "microsoft.com",
    "apple.com",
    "amazon.com",
    "github.com",
    "cloudflare.com",
    "twitter.com",
    "linkedin.com",
    "netflix.com",
    "reddit.com",
    "yahoo.com",
    "twitch.tv",
    "discord.com",
    "slack.com",
    "spotify.com",
    "shopify.com",
    "stripe.com",
    "paypal.com",
    "oracle.com",
];

pub fn run(ingestor: &Ingestor, opts: &crate::Options) -> Result<(), String> {
    let api_key = std::env::var("BEVIGIL_API_KEY")
        .ok()
        .filter(|k| !k.is_empty());

    let politeness_ms: u64 = opts
        .flags
        .get("politeness")
        .and_then(|v| v.parse().ok())
        .unwrap_or(1500);

    let domains = load_domains(opts)?;

    let client = reqwest::blocking::Client::builder()
        .user_agent("subscan-backfill/0.1")
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())?;

    write_progress_line(format!(
        "querying BeVigil for {} domains ({} auth)",
        domains.len(),
        if api_key.is_some() { "with" } else { "no" }
    ));

    for (i, domain) in domains.iter().enumerate() {
        let mut req = client.get(SEARCH_URL).query(&[("q", domain.as_str())]);
        if let Some(ref key) = api_key {
            req = req.header("X-API-KEY", key.as_str());
        }

        match req.send() {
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
                match resp.json::<serde_json::Value>() {
                    Ok(val) => {
                        let mut count = 0usize;
                        // subdomains array
                        if let Some(subs) = val.get("subdomains").and_then(|s| s.as_array()) {
                            for entry in subs {
                                if let Some(name) = entry.as_str() {
                                    ingestor.ingest(name);
                                    count += 1;
                                }
                            }
                        }
                        // urls array — extract hostnames
                        if let Some(urls) = val.get("urls").and_then(|u| u.as_array()) {
                            for entry in urls {
                                if let Some(url_str) = entry.as_str() {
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
                            "[{}/{}] {domain}: {count} entries",
                            i + 1,
                            domains.len()
                        ));
                    }
                    Err(e) => {
                        write_progress_line(format!(
                            "[{}/{}] {domain}: JSON error: {e}",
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
    Ok(())
}

fn load_domains(opts: &crate::Options) -> Result<Vec<String>, String> {
    if let Some(path) = opts.flags.get("domains") {
        Ok(std::fs::read_to_string(path)
            .map_err(|e| format!("failed to read --domains: {e}"))?
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .collect())
    } else {
        Ok(BUILT_IN_DOMAINS.iter().map(|s| s.to_string()).collect())
    }
}
