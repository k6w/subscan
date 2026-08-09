use crate::{Ingestor, write_progress_line};

/// Bulk extraction of subdomains from crt.sh via its public JSON API.
///
/// Queries `crt.sh/?q=%.TLD` for every TLD in the built-in list (or a
/// custom --tlds file), extracts all unique dNSName values.
///
/// Flags:
///   --tlds FILE      File with one TLD per line (default: built-in top TLDs)
///   --politeness MS  Delay between requests (default: 1500)
const BUILT_IN_TLDS: &[&str] = &[
    "com", "net", "org", "de", "uk", "fr", "jp", "ru", "br", "in", "au", "nl", "it", "es", "ca",
    "pl", "se", "no", "dk", "fi", "cz", "at", "ch", "be", "ie", "nz", "za", "mx", "ar", "cl", "co",
    "ve", "pe", "ec", "io", "me", "tv", "cc", "ws", "app", "dev", "xyz", "top", "site", "online",
    "store", "tech", "space", "pro", "info", "biz", "name", "mobi", "aero", "asia", "cat", "coop",
    "int", "jobs", "museum", "post", "tel", "travel", "edu", "gov", "mil",
];

pub fn run(ingestor: &Ingestor, opts: &crate::Options) -> Result<(), String> {
    let politeness_ms: u64 = opts
        .flags
        .get("politeness")
        .and_then(|v| v.parse().ok())
        .unwrap_or(1500);

    let tlds = if let Some(path) = opts.flags.get("tlds") {
        std::fs::read_to_string(path)
            .map_err(|e| format!("failed to read --tlds: {e}"))?
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .collect::<Vec<_>>()
    } else {
        BUILT_IN_TLDS.iter().map(|s| s.to_string()).collect()
    };

    let client = reqwest::blocking::Client::builder()
        .user_agent("subscan-backfill/0.1")
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .map_err(|e| e.to_string())?;

    write_progress_line(format!("querying crt.sh for {} TLDs", tlds.len()));

    for (i, tld) in tlds.iter().enumerate() {
        let wildcard = format!("%.{}", tld);
        let url = format!(
            "https://crt.sh/?q={}&output=json",
            urlencoding::encode(&wildcard)
        );

        match client.get(&url).send() {
            Ok(resp) => {
                if !resp.status().is_success() {
                    write_progress_line(format!(
                        "[{}/{}] .{}: HTTP {}",
                        i + 1,
                        tlds.len(),
                        tld,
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
                                    for entry in arr {
                                        if let Some(name) =
                                            entry.get("name_value").and_then(|v| v.as_str())
                                        {
                                            for line in name.lines() {
                                                let name = line.trim();
                                                if !name.is_empty()
                                                    && !name.starts_with('*')
                                                    && name.contains('.')
                                                {
                                                    ingestor.ingest(name);
                                                    count += 1;
                                                }
                                            }
                                        }
                                    }
                                }
                                write_progress_line(format!(
                                    "[{}/{}] .{}: {count} names",
                                    i + 1,
                                    tlds.len(),
                                    tld
                                ));
                            }
                            Err(_) => {
                                write_progress_line(format!(
                                    "[{}/{}] .{}: invalid JSON response",
                                    i + 1,
                                    tlds.len(),
                                    tld
                                ));
                            }
                        }
                    }
                    Err(e) => {
                        write_progress_line(format!(
                            "[{}/{}] .{}: read error: {e}",
                            i + 1,
                            tlds.len(),
                            tld
                        ));
                    }
                }
            }
            Err(e) => {
                write_progress_line(format!(
                    "[{}/{}] .{}: request error: {e}",
                    i + 1,
                    tlds.len(),
                    tld
                ));
            }
        }

        std::thread::sleep(std::time::Duration::from_millis(politeness_ms));
    }

    Ok(())
}
