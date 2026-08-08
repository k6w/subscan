use crate::{Ingestor, write_progress_line};

/// ProjectDiscovery Chaos dataset importer. Requires CHAOS_API_KEY;
/// skips cleanly when absent.
pub fn run(ingestor: &Ingestor, opts: &crate::Options) -> Result<(), String> {
    let Some(key) = std::env::var("CHAOS_API_KEY")
        .ok()
        .filter(|k| !k.is_empty())
    else {
        write_progress_line("CHAOS_API_KEY not set; skipping Chaos import");
        return Ok(());
    };

    let program = opts
        .flags
        .get("program")
        .ok_or("missing --program <chaos-program-identifier>")?;

    let client = reqwest::blocking::Client::builder()
        .user_agent("subscan-backfill/0.1")
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .map_err(|e| e.to_string())?;

    let url = format!("https://chaos.projectdiscovery.io/api/v1/datasets/{program}");
    let body: serde_json::Value = client
        .get(&url)
        .header("Authorization", &key)
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("chaos api failed: {e}"))?
        .json()
        .map_err(|e| e.to_string())?;

    let domains = body
        .get("domains")
        .and_then(|d| d.as_array())
        .ok_or("unexpected chaos response shape")?;

    let mut count = 0usize;
    for d in domains {
        if let Some(name) = d.as_str() {
            ingestor.ingest(name);
            count += 1;
            if count % 50_000 == 0 {
                write_progress_line(format!("{count} entries processed"));
            }
        }
    }
    write_progress_line(format!("chaos/{program}: {count} entries"));
    Ok(())
}
