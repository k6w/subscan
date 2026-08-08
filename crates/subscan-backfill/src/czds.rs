use std::io::Read;
use std::sync::atomic::Ordering;

use crate::{Ingestor, write_progress_line};

const AUTH_URL: &str = "https://account-api.icann.org/api/authenticate";
const ZONES_URL: &str = "https://czds-api.icann.org/czds/requests/zones";
const DOWNLOAD_URL: &str = "https://czds-api.icann.org/czds/downloads";

fn creds() -> Option<(String, String)> {
    let username = std::env::var("CZDS_USERNAME").ok()?;
    let password = std::env::var("CZDS_PASSWORD").ok()?;
    if username.is_empty() || password.is_empty() {
        None
    } else {
        Some((username, password))
    }
}

/// ICANN CZDS zone-file importer. Requires credentials; skips cleanly
/// when absent. Zone owner names and NS targets both feed the index.
pub fn run(ingestor: &Ingestor, _opts: &crate::Options) -> Result<(), String> {
    let Some((username, password)) = creds() else {
        write_progress_line("CZDS_USERNAME/CZDS_PASSWORD not set; skipping CZDS import");
        return Ok(());
    };

    let client = reqwest::blocking::Client::builder()
        .user_agent("subscan-backfill/0.1")
        .timeout(std::time::Duration::from_secs(300))
        .build()
        .map_err(|e| e.to_string())?;

    write_progress_line("authenticating with ICANN");
    let token: String = client
        .post(AUTH_URL)
        .json(&serde_json::json!({
            "username": username,
            "password": password,
        }))
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("auth failed: {e}"))?
        .json::<serde_json::Value>()
        .map_err(|e| e.to_string())?
        .get("accessToken")
        .and_then(|t| t.as_str().map(str::to_string))
        .ok_or("no accessToken in auth response")?;

    let zones: Vec<serde_json::Value> = client
        .get(ZONES_URL)
        .header("Authorization", format!("Bearer {token}"))
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("zone list failed: {e}"))?
        .json()
        .map_err(|e| e.to_string())?;

    let tlds: Vec<String> = zones
        .iter()
        .filter_map(|z| z.get("tld").and_then(|t| t.as_str()).map(str::to_string))
        .collect();
    write_progress_line(format!("{} authorized TLDs", tlds.len()));

    for tld in &tlds {
        let url = format!("{DOWNLOAD_URL}/{tld}.zone");
        write_progress_line(format!("downloading zone {tld}"));
        let resp = match client
            .get(&url)
            .header("Authorization", format!("Bearer {token}"))
            .send()
        {
            Ok(r) => r,
            Err(e) => {
                write_progress_line(format!("skip {tld}: {e}"));
                continue;
            }
        };
        if !resp.status().is_success() {
            write_progress_line(format!("skip {tld}: HTTP {}", resp.status()));
            continue;
        }
        let bytes = match resp.bytes() {
            Ok(b) => b,
            Err(e) => {
                write_progress_line(format!("skip {tld}: {e}"));
                continue;
            }
        };

        // Zone downloads are usually gzip-compressed.
        let mut decoder = flate2::read::MultiGzDecoder::new(&bytes[..]);
        let mut body = String::new();
        if decoder.read_to_string(&mut body).is_err() {
            body = String::from_utf8_lossy(&bytes).to_string();
        }

        let mut records = 0usize;
        for line in body.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with(';') || line.starts_with('$') {
                continue;
            }
            let owner = match line.split_whitespace().next() {
                Some(o) => o,
                None => continue,
            };
            if owner == "@" {
                continue;
            }
            let fqdn = owner.strip_suffix('.').unwrap_or(owner);
            let full = if fqdn.contains('.') && !is_sub_of(fqdn, tld) {
                fqdn.to_string()
            } else {
                format!("{fqdn}.{tld}")
            };
            ingestor.ingest(&full);

            // NS record targets are hostnames worth indexing too.
            if let Some(pos) = line.find(" NS ") {
                let target = line[pos + 4..].trim();
                if !target.is_empty() {
                    ingestor.ingest(target.trim_end_matches('.'));
                }
            }

            records += 1;
            if records % 500_000 == 0 {
                write_progress_line(format!(
                    "{tld}: {records} records, {} names so far",
                    ingestor.names.load(Ordering::Relaxed)
                ));
            }
        }
        write_progress_line(format!("{tld}: {records} records"));
    }

    Ok(())
}

fn is_sub_of(name: &str, tld: &str) -> bool {
    name.ends_with(&format!(".{tld}"))
}
