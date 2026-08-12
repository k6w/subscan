use crate::{Ingestor, write_progress_line};

const SEARCH_URL: &str = "https://api.zoomeye.ai/host/search";

/// ZoomEye — Chinese cyberspace search engine. 10K points/month free.
///
/// Flags:
///   --domains FILE   File with one domain per line (default: built-in top 20)
///   --politeness MS  Delay between requests (default: 1100)
///
/// Requires ZOOMEYE_API_KEY (free from zoomeye.ai).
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
    "discord.com",
    "slack.com",
    "spotify.com",
    "shopify.com",
    "oracle.com",
    "ibm.com",
    "cisco.com",
    "samsung.com",
];

pub fn run(ingestor: &Ingestor, opts: &crate::Options) -> Result<(), String> {
    let api_key = std::env::var("ZOOMEYE_API_KEY")
        .ok()
        .filter(|k| !k.is_empty());

    if api_key.is_none() {
        write_progress_line("ZOOMEYE_API_KEY not set; skipping ZoomEye import");
        return Ok(());
    }

    let politeness_ms: u64 = opts
        .flags
        .get("politeness")
        .and_then(|v| v.parse().ok())
        .unwrap_or(1100);

    let domains = load_domains(opts)?;

    let client = reqwest::blocking::Client::builder()
        .user_agent("subscan-backfill/0.1")
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())?;

    write_progress_line(format!("querying ZoomEye for {} domains", domains.len()));

    for (i, domain) in domains.iter().enumerate() {
        let query = format!("hostname:\"{domain}\"");
        let mut req = client
            .get(SEARCH_URL)
            .query(&[("query", query.as_str()), ("page", "1")]);
        if let Some(ref key) = api_key {
            req = req.header("API-KEY", key.as_str());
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
                        if let Some(matches) = val.get("matches").and_then(|m| m.as_array()) {
                            for entry in matches {
                                if let Some(hostname) =
                                    entry.get("hostname").and_then(|h| h.as_str())
                                {
                                    ingestor.ingest(hostname);
                                    count += 1;
                                }
                                if let Some(site) = entry.get("site").and_then(|s| s.as_str()) {
                                    ingestor.ingest(site);
                                    count += 1;
                                }
                            }
                        }
                        write_progress_line(format!(
                            "[{}/{}] {domain}: {count} hosts",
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
