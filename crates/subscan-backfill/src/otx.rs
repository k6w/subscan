use crate::{Ingestor, write_progress_line};

const BASE_URL: &str = "https://otx.alienvault.com/api/v1";

/// AlienVault OTX passive DNS importer. Queries the OTX API for
/// passive DNS records across high-value domains.
///
/// Flags:
///   --domains FILE   File with one domain per line (default: built-in top 100)
///   --politeness MS  Delay between requests (default: 100)
///
/// Requires OTX_API_KEY environment variable (free from otx.alienvault.com).
const BUILT_IN_DOMAINS: &[&str] = &[
    "google.com",
    "facebook.com",
    "microsoft.com",
    "apple.com",
    "amazon.com",
    "netflix.com",
    "github.com",
    "twitter.com",
    "linkedin.com",
    "cloudflare.com",
    "oracle.com",
    "ibm.com",
    "salesforce.com",
    "adobe.com",
    "vmware.com",
    "cisco.com",
    "intel.com",
    "nvidia.com",
    "amd.com",
    "qualcomm.com",
    "samsung.com",
    "sony.com",
    "huawei.com",
    "alibaba.com",
    "tencent.com",
    "baidu.com",
    "yahoo.com",
    "apache.org",
    "mozilla.org",
    "wordpress.org",
    "docker.com",
    "hashicorp.com",
    "digitalocean.com",
    "linode.com",
    "vultr.com",
    "heroku.com",
    "fastly.com",
    "akamai.com",
    "imperva.com",
    "sentry.io",
    "vercel.com",
    "netlify.com",
    "firebase.google.com",
    "azure.microsoft.com",
    "aws.amazon.com",
    "cloud.google.com",
    "instagram.com",
    "whatsapp.com",
    "reddit.com",
    "twitch.tv",
    "tiktok.com",
    "discord.com",
    "slack.com",
    "zoom.us",
    "spotify.com",
    "dropbox.com",
    "paypal.com",
    "stripe.com",
    "shopify.com",
    "ebay.com",
    "walmart.com",
    "target.com",
    "bestbuy.com",
    "costco.com",
    "homedepot.com",
    "lowes.com",
    "home depot.com",
    "cnn.com",
    "bbc.com",
    "nytimes.com",
    "washingtonpost.com",
    "reuters.com",
    "bloomberg.com",
    "wsj.com",
    "ft.com",
    "economist.com",
    "nature.com",
    "sciencedirect.com",
    "ieee.org",
    "acm.org",
    "springer.com",
    "wiley.com",
    "tandfonline.com",
    "mdpi.com",
    "arxiv.org",
    "pubmed.ncbi.nlm.nih.gov",
    "scholar.google.com",
    "researchgate.net",
    "academia.edu",
    "jstor.org",
    "steam.com",
    "epicgames.com",
    "ubisoft.com",
    "ea.com",
    "blizzard.com",
    "riotgames.com",
    "mojang.com",
    "stackoverflow.com",
    "stackexchange.com",
    "medium.com",
    "substack.com",
    "notion.so",
    "airtable.com",
    "figma.com",
];

pub fn run(ingestor: &Ingestor, opts: &crate::Options) -> Result<(), String> {
    let api_key = std::env::var("OTX_API_KEY")
        .ok()
        .filter(|k| !k.is_empty())
        .or_else(|| std::env::var("OTX_KEY").ok().filter(|k| !k.is_empty()));

    let politeness_ms: u64 = opts
        .flags
        .get("politeness")
        .and_then(|v| v.parse().ok())
        .unwrap_or(100);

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

    write_progress_line(format!(
        "querying OTX for {} domains ({} auth)",
        domains.len(),
        if api_key.is_some() {
            "with API key"
        } else {
            "no API key (limited)"
        }
    ));

    for (i, domain) in domains.iter().enumerate() {
        let url = format!("{BASE_URL}/indicators/domain/{domain}/passive_dns");
        let mut req = client.get(&url);
        if let Some(ref key) = api_key {
            req = req.header("X-OTX-API-KEY", key.as_str());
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
                        if let Some(records) = val.get("passive_dns").and_then(|r| r.as_array()) {
                            for record in records {
                                if let Some(hostname) =
                                    record.get("hostname").and_then(|h| h.as_str())
                                {
                                    ingestor.ingest(hostname);
                                    count += 1;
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
