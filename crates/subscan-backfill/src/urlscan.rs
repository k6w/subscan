use crate::{Ingestor, write_progress_line};

const SEARCH_URL: &str = "https://urlscan.io/api/v1/search/";

/// URLScan.io importer. Searches for subdomains by querying URLScan's
/// search API for pages that reference a domain.
///
/// Flags:
///   --domains FILE   File with one domain per line (default: built-in top 50)
///   --limit N        Max results per query (default: 1000)
///   --politeness MS  Delay between requests (default: 1100)
///
/// Requires URLSCAN_API_KEY environment variable (free from urlscan.io).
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
    "wikipedia.org",
    "yahoo.com",
    "twitch.tv",
    "discord.com",
    "slack.com",
    "zoom.us",
    "spotify.com",
    "shopify.com",
    "stripe.com",
    "paypal.com",
    "ebay.com",
    "wordpress.org",
    "docker.com",
    "digitalocean.com",
    "heroku.com",
    "vercel.com",
    "netlify.com",
    "sentry.io",
    "firebase.google.com",
    "azure.microsoft.com",
    "aws.amazon.com",
    "cloud.google.com",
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
    "mozilla.org",
    "apache.org",
    "linux.org",
    "ubuntu.com",
    "debian.org",
    "redhat.com",
    "suse.com",
];

pub fn run(ingestor: &Ingestor, opts: &crate::Options) -> Result<(), String> {
    let api_key = std::env::var("URLSCAN_API_KEY")
        .ok()
        .filter(|k| !k.is_empty());

    let limit: usize = opts
        .flags
        .get("limit")
        .and_then(|v| v.parse().ok())
        .unwrap_or(1000);
    let politeness_ms: u64 = opts
        .flags
        .get("politeness")
        .and_then(|v| v.parse().ok())
        .unwrap_or(1100);

    let domains = if let Some(path) = opts.flags.get("domains") {
        std::fs::read_to_string(path)
            .map_err(|e| format!("failed to read --domains: {e}"))?
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .collect::<Vec<_>>()
    } else {
        BUILT_IN_DOMAINS.iter().map(|s| s.to_string()).collect()
    };

    let client = reqwest::blocking::Client::builder()
        .user_agent("subscan-backfill/0.1")
        .timeout(std::time::Duration::from_secs(60))
        .build()
        .map_err(|e| e.to_string())?;

    write_progress_line(format!("querying URLScan.io for {} domains", domains.len()));

    for (i, domain) in domains.iter().enumerate() {
        let params = [
            ("q", format!("page.domain:{domain}")),
            ("size", limit.to_string()),
        ];
        let mut req = client.get(SEARCH_URL).query(&params);
        if let Some(ref key) = api_key {
            req = req.header("API-Key", key.as_str());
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
                        if let Some(results) = val.get("results").and_then(|r| r.as_array()) {
                            for result in results {
                                // page.domain
                                if let Some(page_domain) = result
                                    .get("page")
                                    .and_then(|p| p.get("domain"))
                                    .and_then(|d| d.as_str())
                                {
                                    ingestor.ingest(page_domain);
                                    count += 1;
                                }
                                // task.apexDomain
                                if let Some(apex) = result
                                    .get("task")
                                    .and_then(|t| t.get("apexDomain"))
                                    .and_then(|d| d.as_str())
                                {
                                    ingestor.ingest(apex);
                                    count += 1;
                                }
                                // page.domain
                                if let Some(hostname) = result
                                    .get("page")
                                    .and_then(|p| p.get("hostname"))
                                    .and_then(|h| h.as_str())
                                {
                                    ingestor.ingest(hostname);
                                    count += 1;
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
