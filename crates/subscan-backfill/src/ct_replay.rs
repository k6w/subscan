use std::sync::atomic::Ordering;

use crate::{Ingestor, write_progress_line};

const CHROME_LOG_LIST: &str = "https://www.gstatic.com/ct/log_list/v3/all_logs_list.json";

#[derive(serde::Deserialize)]
struct LogList {
    #[serde(default)]
    operators: Vec<Operator>,
}

#[derive(serde::Deserialize)]
struct Operator {
    #[serde(default)]
    logs: Vec<LogEntry>,
}

#[derive(serde::Deserialize)]
struct LogEntry {
    url: String,
    state: String,
}

struct LogInfo {
    url: String,
    state: String,
}

/// Bulk replay all retired RFC 6962 CT logs from the Chrome log list.
///
/// Fetches `all_logs_list.json`, extracts every log URL (active, retired,
/// rejected), then scrapes `get-entries` from each log. Active logs get
/// their full history; retired logs are replayed from index 0.
///
/// Flags:
///   --limit N        Max entries per log (default: all)
///   --active-only    Skip retired/rejected logs (faster, less coverage)
///   --politeness MS  Delay between get-entries requests (default: 250)
pub fn run(ingestor: &Ingestor, opts: &crate::Options) -> Result<(), String> {
    let limit: u64 = opts
        .flags
        .get("limit")
        .and_then(|v| v.parse().ok())
        .unwrap_or(u64::MAX);
    let active_only = opts.flags.contains_key("active-only");
    let politeness_ms: u64 = opts
        .flags
        .get("politeness")
        .and_then(|v| v.parse().ok())
        .unwrap_or(250);

    let client = reqwest::blocking::Client::builder()
        .user_agent("subscan-backfill/0.1")
        .timeout(std::time::Duration::from_secs(300))
        .build()
        .map_err(|e| e.to_string())?;

    write_progress_line(format!("fetching {CHROME_LOG_LIST}"));
    let body: LogList = client
        .get(CHROME_LOG_LIST)
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("log list fetch failed: {e}"))?
        .json()
        .map_err(|e| format!("log list parse failed: {e}"))?;

    let mut logs: Vec<LogInfo> = Vec::new();
    for op in &body.operators {
        for log in &op.logs {
            if active_only && log.state != "Usable" && log.state != "Qualified" {
                continue;
            }
            logs.push(LogInfo {
                url: log.url.trim_end_matches('/').to_string(),
                state: log.state.clone(),
            });
        }
    }

    write_progress_line(format!("{} logs to replay", logs.len()));

    for (i, log) in logs.iter().enumerate() {
        write_progress_line(format!(
            "[{}/{}] {} ({})",
            i + 1,
            logs.len(),
            log.url,
            log.state
        ));

        match replay_log(&client, ingestor, &log.url, limit, politeness_ms) {
            Ok(count) => {
                write_progress_line(format!("  -> {count} certs processed"));
            }
            Err(e) => {
                write_progress_line(format!("  -> FAILED: {e}"));
            }
        }
    }

    Ok(())
}

fn replay_log(
    client: &reqwest::blocking::Client,
    ingestor: &Ingestor,
    base_url: &str,
    limit: u64,
    politeness_ms: u64,
) -> Result<u64, String> {
    let sth_url = format!("{base_url}/ct/v1/get-sth");
    let sth: serde_json::Value = client
        .get(&sth_url)
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("get-sth failed: {e}"))?
        .json()
        .map_err(|e| format!("sth parse failed: {e}"))?;

    let tree_size: u64 = sth
        .get("tree_size")
        .and_then(|v| v.as_u64())
        .ok_or("missing tree_size in STH")?;

    let batch_size: u64 = 256;
    let mut processed = 0u64;
    let mut start = 0u64;

    while start < tree_size && start < limit {
        let end = (start + batch_size - 1).min(tree_size - 1).min(limit - 1);
        let entries_url = format!("{base_url}/ct/v1/get-entries?start={start}&end={end}");

        match client.get(&entries_url).send() {
            Ok(resp) => {
                if resp.status().as_u16() == 429 {
                    std::thread::sleep(std::time::Duration::from_millis(politeness_ms * 4));
                    continue;
                }
                match resp.error_for_status() {
                    Ok(r) => match r.json::<serde_json::Value>() {
                        Ok(val) => {
                            let entries = val
                                .get("entries")
                                .and_then(|e| e.as_array())
                                .cloned()
                                .unwrap_or_default();

                            for entry in &entries {
                                let leaf_b64 =
                                    match entry.get("leaf_input").and_then(|l| l.as_str()) {
                                        Some(b) => b,
                                        None => continue,
                                    };
                                let extra_b64 = entry.get("extra_data").and_then(|e| e.as_str());

                                if let Ok(leaf_bytes) = base64_decode(leaf_b64) {
                                    let der = extract_der_from_leaf(&leaf_bytes);
                                    let der = if der.is_empty() {
                                        extra_b64
                                            .and_then(|e| base64_decode(e).ok())
                                            .unwrap_or_default()
                                    } else {
                                        der
                                    };
                                    if !der.is_empty() {
                                        for name in
                                            subscan_parse::extract_names(&der).unwrap_or_default()
                                        {
                                            ingestor.ingest(&name);
                                        }
                                        processed += 1;
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            write_progress_line(format!("  entries parse error: {e}"));
                        }
                    },
                    Err(e) => {
                        write_progress_line(format!("  get-entries error: {e}"));
                    }
                }
            }
            Err(e) => {
                write_progress_line(format!("  get-entries request error: {e}"));
            }
        }

        start = end + 1;
        std::thread::sleep(std::time::Duration::from_millis(politeness_ms));

        if processed % 10_000 == 0 && processed > 0 {
            write_progress_line(format!(
                "  {processed} certs, {} names so far",
                ingestor.names.load(Ordering::Relaxed)
            ));
        }
    }

    Ok(processed)
}

/// Extract DER certificate from a MerkleTreeLeaf.
/// Layout: version(1) leaf_type(1) timestamp(8) sct_version(1) entry_type(1) ...
fn extract_der_from_leaf(data: &[u8]) -> Vec<u8> {
    if data.len() < 12 {
        return Vec::new();
    }
    let leaf_type = data[1];
    if leaf_type != 0 {
        return Vec::new(); // only pre-cert entries (type 0) carry DER
    }
    // TimestampedEntry starts at offset 10
    if data.len() < 18 {
        return Vec::new();
    }
    let entry_type = data[11];
    if entry_type == 0 {
        // x509_entry: 2-byte len prefix + DER
        if data.len() < 15 {
            return Vec::new();
        }
        let der_len = u16::from_be_bytes([data[12], data[13]]) as usize;
        let start = 14;
        if start + der_len <= data.len() {
            return data[start..start + der_len].to_vec();
        }
    } else if entry_type == 1 {
        // precert_entry: 2-byte len + tbs_certificate DER
        if data.len() < 15 {
            return Vec::new();
        }
        let tbs_len = u16::from_be_bytes([data[12], data[13]]) as usize;
        let start = 14;
        if start + tbs_len <= data.len() {
            return data[start..start + tbs_len].to_vec();
        }
    }
    Vec::new()
}

/// Minimal base64 decode (no dependency needed for this small use).
fn base64_decode(input: &str) -> Result<Vec<u8>, ()> {
    let input = input.trim_end_matches('=');
    let mut output = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits = 0u32;
    for &byte in input.as_bytes() {
        let val = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return Err(()),
        };
        buf = (buf << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            output.push((buf >> bits) as u8);
        }
    }
    Ok(output)
}
