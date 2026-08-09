use std::io::{BufRead, BufReader};
use std::sync::atomic::Ordering;

use crate::{Ingestor, write_progress_line};

const BASE_URL: &str = "https://opendata.rapid7.com/sonar.fdns_v2";

/// Rapid7 Project Sonar FDNS bulk importer. Downloads the forward DNS
/// dataset (gzipped JSONL) and extracts all unique hostnames.
///
/// Flags:
///   --dataset FILENAME  Specific file (default: fdns_a.json.gz)
///   --all               Download all record types (A, AAAA, CNAME, TXT, MX, NS, CAA)
///   --max-bytes N       Stop after N bytes of input (default: unlimited)
pub fn run(ingestor: &Ingestor, opts: &crate::Options) -> Result<(), String> {
    let all = opts.flags.contains_key("all");
    let max_bytes: u64 = opts
        .flags
        .get("max-bytes")
        .and_then(|v| v.parse().ok())
        .unwrap_or(u64::MAX);

    let datasets = if all {
        vec![
            "fdns_a.json.gz".to_string(),
            "fdns_aaaa.json.gz".to_string(),
            "fdns_cname.json.gz".to_string(),
            "fdns_txt.json.gz".to_string(),
            "fdns_mx.json.gz".to_string(),
            "fdns_ns.json.gz".to_string(),
            "fdns_caa.json.gz".to_string(),
        ]
    } else {
        let ds = opts
            .flags
            .get("dataset")
            .cloned()
            .unwrap_or_else(|| "fdns_a.json.gz".to_string());
        vec![ds]
    };

    let client = reqwest::blocking::Client::builder()
        .user_agent("subscan-backfill/0.1")
        .timeout(std::time::Duration::from_secs(600))
        .build()
        .map_err(|e| e.to_string())?;

    for ds in &datasets {
        let url = format!("{BASE_URL}/{ds}");
        write_progress_line(format!("fetching {url}"));

        match client.get(&url).send() {
            Ok(resp) => {
                if !resp.status().is_success() {
                    write_progress_line(format!(
                        "{ds}: HTTP {} — you may need to register at opendata.rapid7.com",
                        resp.status()
                    ));
                    continue;
                }
                match resp.bytes() {
                    Ok(bytes) => {
                        let mut decoder = flate2::read::GzDecoder::new(bytes.as_ref());
                        let mut reader = BufReader::new(&mut decoder);
                        let mut lines_read = 0u64;
                        let mut bytes_read = 0u64;

                        let mut buf = String::new();
                        loop {
                            buf.clear();
                            match reader.read_line(&mut buf) {
                                Ok(0) => break,
                                Ok(_) => {
                                    bytes_read += buf.len() as u64;
                                    if bytes_read > max_bytes {
                                        write_progress_line(format!(
                                            "{ds}: reached --max-bytes limit"
                                        ));
                                        break;
                                    }
                                    let line = buf.trim();
                                    if line.is_empty() {
                                        continue;
                                    }
                                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(line)
                                    {
                                        if let Some(name) = val.get("name").and_then(|n| n.as_str())
                                        {
                                            ingestor.ingest(name);
                                        }
                                    }
                                    lines_read += 1;
                                    if lines_read % 1_000_000 == 0 {
                                        write_progress_line(format!(
                                            "{ds}: {lines_read} records, {} names",
                                            ingestor.names.load(Ordering::Relaxed)
                                        ));
                                    }
                                }
                                Err(e) => {
                                    write_progress_line(format!("{ds}: read error: {e}"));
                                    break;
                                }
                            }
                        }
                        write_progress_line(format!("{ds}: {lines_read} records processed"));
                    }
                    Err(e) => {
                        write_progress_line(format!("{ds}: download error: {e}"));
                    }
                }
            }
            Err(e) => {
                write_progress_line(format!("{ds}: request error: {e}"));
            }
        }
    }

    Ok(())
}
