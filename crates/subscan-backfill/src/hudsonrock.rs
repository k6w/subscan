use crate::{Ingestor, write_progress_line};

const API_URL: &str = "https://cavalier.hudsonrock.com/api/json/v2/osint-tools/urls-by-domain";

/// Hudson Rock / Cavalier — infostealer-derived subdomain data.
/// No API key required; ~1 req/sec rate limit.
///
/// Flags:
///   --domains FILE   File with one domain per line (default: built-in top 30)
///   --politeness MS  Delay between requests (default: 1200)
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
    "ibm.com",
    "cisco.com",
    "intel.com",
    "nvidia.com",
    "samsung.com",
    "sony.com",
    "huawei.com",
    "alibaba.com",
    "tencent.com",
    "baidu.com",
];

pub fn run(ingestor: &Ingestor, opts: &crate::Options) -> Result<(), String> {
    let politeness_ms: u64 = opts
        .flags
        .get("politeness")
        .and_then(|v| v.parse().ok())
        .unwrap_or(1200);

    let domains = load_domains(opts)?;

    let client = reqwest::blocking::Client::builder()
        .user_agent("subscan-backfill/0.1")
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())?;

    write_progress_line(format!(
        "querying Hudson Rock for {} domains",
        domains.len()
    ));

    for (i, domain) in domains.iter().enumerate() {
        let url = format!("{API_URL}?domain={domain}");
        match client.get(&url).send() {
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
                        if let Some(urls) = val.get("urls").and_then(|u| u.as_array()) {
                            for entry in urls {
                                if let Some(url_str) = entry.get("url").and_then(|u| u.as_str()) {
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
                            "[{}/{}] {domain}: {count} URLs from infostealer data",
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
