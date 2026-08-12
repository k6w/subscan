use crate::{Ingestor, write_progress_line};

const SEARCH_URL: &str = "https://search.fofa.info/api/v1/search/all";

/// FOFA (Fingerprint of All) — Chinese internet-wide scanning engine.
/// 10B+ indexed assets. Free tier with limited results.
///
/// Flags:
///   --domains FILE   File with one domain per line (default: built-in top 20)
///   --politeness MS  Delay between requests (default: 2000)
///
/// Requires FOFA_EMAIL and FOFA_KEY (free from en.fofa.info).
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
    let email = std::env::var("FOFA_EMAIL").ok().filter(|k| !k.is_empty());
    let key = std::env::var("FOFA_KEY").ok().filter(|k| !k.is_empty());

    if email.is_none() || key.is_none() {
        write_progress_line("FOFA_EMAIL/FOFA_KEY not set; skipping FOFA import");
        return Ok(());
    }

    let politeness_ms: u64 = opts
        .flags
        .get("politeness")
        .and_then(|v| v.parse().ok())
        .unwrap_or(2000);

    let domains = load_domains(opts)?;

    let client = reqwest::blocking::Client::builder()
        .user_agent("subscan-backfill/0.1")
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())?;

    write_progress_line(format!("querying FOFA for {} domains", domains.len()));

    for (i, domain) in domains.iter().enumerate() {
        let query = format!("domain=\"{domain}\"");
        let url = format!(
            "{SEARCH_URL}?email={}&key={}&qbase64={}&size=1000&fields=host",
            email.as_deref().unwrap_or(""),
            key.as_deref().unwrap_or(""),
            base64_simple(&query)
        );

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
                        if let Some(results) = val.get("results").and_then(|r| r.as_array()) {
                            for entry in results {
                                if let Some(host) = entry.as_str() {
                                    ingestor.ingest(host);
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

fn base64_simple(input: &str) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(input.as_bytes())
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
