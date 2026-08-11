use crate::{Ingestor, write_progress_line};

const GITHUB_SEARCH_URL: &str = "https://api.github.com/search/code";
const GITLAB_SEARCH_URL: &str = "https://gitlab.com/api/v4/search";

/// GitHub/GitLab/SourceGraph code search importer. Searches for
/// subdomains leaked in public code repositories.
///
/// Flags:
///   --domains FILE  File with one domain per line (default: built-in)
///   --github-token TOKEN  GitHub personal access token (optional, higher rate)
///   --politeness MS       Delay between requests (default: 2500)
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
];

pub fn run(ingestor: &Ingestor, opts: &crate::Options) -> Result<(), String> {
    let github_token = std::env::var("GITHUB_TOKEN")
        .ok()
        .filter(|k| !k.is_empty())
        .or_else(|| opts.flags.get("github-token").cloned());

    let politeness_ms: u64 = opts
        .flags
        .get("politeness")
        .and_then(|v| v.parse().ok())
        .unwrap_or(2500);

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

    let queries = [
        "filename:.env",
        "filename:config",
        "filename:docker-compose",
        "filename:nginx",
        "filename:hosts",
        "filename:yaml",
        "filename:json",
        "filename:properties",
        "filename:toml",
    ];

    write_progress_line(format!(
        "code-search: {} domains × {} patterns",
        domains.len(),
        queries.len()
    ));

    // --- GitHub ---
    for domain in &domains {
        for pattern in &queries {
            let query = format!("{pattern} *.{domain}");
            let mut req = client
                .get(GITHUB_SEARCH_URL)
                .query(&[("q", &query), ("per_page", &"100".to_string())])
                .header("Accept", "application/vnd.github.v3+json");
            if let Some(ref token) = github_token {
                req = req.header("Authorization", format!("token {token}"));
            }

            if let Ok(resp) = req.send() {
                if resp.status().as_u16() == 403 {
                    // Rate limited — wait longer
                    write_progress_line("GitHub rate limited, sleeping 60s".to_string());
                    std::thread::sleep(std::time::Duration::from_secs(60));
                    continue;
                }
                if !resp.status().is_success() {
                    continue;
                }
                if let Ok(val) = resp.json::<serde_json::Value>() {
                    if let Some(items) = val.get("items").and_then(|i| i.as_array()) {
                        for item in items {
                            // Extract subdomains from text_matches fragments
                            if let Some(matches) =
                                item.get("text_matches").and_then(|t| t.as_array())
                            {
                                for m in matches {
                                    if let Some(fragment) =
                                        m.get("fragment").and_then(|f| f.as_str())
                                    {
                                        extract_and_ingest(ingestor, fragment, domain);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(politeness_ms));
        }
    }

    // --- GitLab ---
    for domain in &domains {
        for pattern in &queries[0..3] {
            // fewer patterns for GitLab (stricter rate limits)
            let query = format!("{pattern} *.{domain}");
            let resp = client
                .get(GITLAB_SEARCH_URL)
                .query(&[("scope", "blobs"), ("search", &query), ("per_page", "20")])
                .send();

            match resp {
                Ok(r) if r.status().is_success() => {
                    if let Ok(items) = r.json::<serde_json::Value>() {
                        if let Some(arr) = items.as_array() {
                            for item in arr {
                                if let Some(data) = item.get("data").and_then(|d| d.as_str()) {
                                    extract_and_ingest(ingestor, data, domain);
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
            std::thread::sleep(std::time::Duration::from_millis(politeness_ms));
        }
    }

    // --- SourceGraph (unauthenticated) ---
    for domain in &domains {
        let body = format!("context:global type:file *.{domain}");
        let resp = client
            .post("https://sourcegraph.com/.api/search/stream")
            .header("Content-Type", "text/plain")
            .body(body)
            .send();

        if let Ok(r) = resp {
            if r.status().is_success() {
                // SourceGraph returns SSE; parse lines
                if let Ok(text) = r.text() {
                    for line in text.lines() {
                        if let Some(data) = line.strip_prefix("data:") {
                            if let Ok(val) = serde_json::from_str::<serde_json::Value>(data) {
                                if let Some(repo) = val
                                    .get("repository")
                                    .and_then(|r| r.get("name"))
                                    .and_then(|n| n.as_str())
                                {
                                    ingestor.ingest(&format!("sourcegraph:{repo}"));
                                }
                            }
                        }
                    }
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(politeness_ms));
    }

    Ok(())
}

fn extract_and_ingest(ingestor: &Ingestor, text: &str, domain: &str) {
    let pattern = format!(".{domain}");
    let mut start = 0;
    while let Some(pos) = text[start..].find(&pattern) {
        let abs = start + pos;
        // Walk backwards to find the start of the hostname
        let before = &text[..abs];
        let host_start = before
            .rfind(|c: char| !c.is_ascii_alphanumeric() && c != '.' && c != '-' && c != '_')
            .map(|p| p + 1)
            .unwrap_or(0);
        let host = &text[host_start..abs + domain.len()];
        if host.contains('.') && host.len() < 253 {
            ingestor.ingest(host);
        }
        start = abs + pattern.len();
    }
}
