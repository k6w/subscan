use crate::{Ingestor, write_progress_line};

const BASE_URL: &str = "https://jldc.me/anubis/subdomains";

/// Anubis DB / JLDC.me — community-aggregated passive DNS database.
/// No API key required; free REST API with 10K subdomain limit per domain.
///
/// Flags:
///   --domains FILE   File with one domain per line (default: built-in top 50)
///   --politeness MS  Delay between requests (default: 1100)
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
    "ubuntu.com",
    "debian.org",
    "redhat.com",
    "suse.com",
    "vmware.com",
    "salesforce.com",
    "adobe.com",
    " dropbox.com",
];

pub fn run(ingestor: &Ingestor, opts: &crate::Options) -> Result<(), String> {
    let politeness_ms: u64 = opts
        .flags
        .get("politeness")
        .and_then(|v| v.parse().ok())
        .unwrap_or(1100);

    let domains = load_domains(opts)?;

    let client = reqwest::blocking::Client::builder()
        .user_agent("subscan-backfill/0.1")
        .timeout(std::time::Duration::from_secs(60))
        .build()
        .map_err(|e| e.to_string())?;

    write_progress_line(format!("querying Anubis DB for {} domains", domains.len()));

    for (i, domain) in domains.iter().enumerate() {
        let url = format!("{BASE_URL}/{domain}");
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
                        if let Some(arr) = val.as_array() {
                            for entry in arr {
                                if let Some(name) = entry.as_str() {
                                    ingestor.ingest(name);
                                    count += 1;
                                }
                            }
                        }
                        write_progress_line(format!(
                            "[{}/{}] {domain}: {count} subdomains",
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
