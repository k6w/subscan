use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::SystemTime;

use subscan_codec::{FrontZstd, RevAware};
use subscan_query::QueryIndex;

use crate::ratelimit::{RateDecision, RateLimiter};
use crate::stream::RecentFeed;

pub fn rate_headers(decision: &RateDecision, limiter: &RateLimiter) -> Vec<(&'static str, String)> {
    let limit = limiter.limit();
    let reset = limiter.reset_in_secs();
    let mut headers = vec![
        ("X-RateLimit-Limit", limit.to_string()),
        ("X-RateLimit-Reset", reset.to_string()),
    ];
    match decision {
        RateDecision::Allow { remaining } => {
            headers.push(("X-RateLimit-Remaining", remaining.to_string()));
        }
        RateDecision::Reject { reset_in_secs } => {
            headers.push(("X-RateLimit-Remaining", "0".to_string()));
            headers.push(("X-RateLimit-Reset", reset_in_secs.to_string()));
        }
    }
    headers
}

pub struct AppState {
    pub index: Arc<QueryIndex>,
    pub limiter: RateLimiter,
    pub trust_proxy: bool,
    pub recent: Arc<RecentFeed>,
    /// Apex -> subdomain count, loaded from the nightly `top.tsv`
    /// artifact, sorted descending by count.
    pub top: RwLock<Vec<(String, u64)>>,
    top_mtime: RwLock<Option<SystemTime>>,
    data_dir: PathBuf,
    /// Cumulative unique-name estimate from the ingest-side seen
    /// filter's meta file, when present.
    pub unique_names: RwLock<Option<u64>>,
}

impl AppState {
    pub fn open(
        data_dir: &str,
        rate_limit: u32,
        cache_items: u64,
        trust_proxy: bool,
    ) -> std::io::Result<Self> {
        // RevAware reader: decodes both legacy (id 1) and reversed-label
        // (id 4) frames, always serving original hostnames.
        let index = QueryIndex::open(data_dir, Box::new(RevAware::new(12)), cache_items)?;
        let recent = RecentFeed::open(Path::new(data_dir).join("recent.jsonl"))?;
        let top_path = Path::new(data_dir).join("top.tsv");
        let top_mtime = top_path.metadata().ok().and_then(|m| m.modified().ok());
        let top = match top_mtime {
            Some(mtime) => load_top_mtime(&top_path, mtime)?,
            None => Vec::new(),
        };
        let unique_names = RwLock::new(load_unique_names(
            &top_path.with_file_name("seen-meta.json"),
        ));
        Ok(Self {
            index: Arc::new(index),
            limiter: RateLimiter::new(rate_limit),
            trust_proxy,
            recent: Arc::new(recent),
            top: RwLock::new(top),
            top_mtime: RwLock::new(top_mtime),
            data_dir: data_dir.into(),
            unique_names,
        })
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// Re-scan for ingest appends. Called from the background reload
    /// loop; exposed so tests can trigger deterministically.
    pub fn reload_index(&self) -> usize {
        self.index.reload_all()
    }

    /// Refresh the recent-names feed and reload the top artifact if it
    /// changed. Cheap when nothing changed. Returns (new_names,
    /// top_reloaded).
    pub fn poll_sidecars(&self) -> std::io::Result<(usize, bool)> {
        let names = self.recent.poll()?;
        *self.unique_names.write().unwrap() =
            load_unique_names(&self.data_dir.join("seen-meta.json"));

        let top_path = self.data_dir.join("top.tsv");
        let mtime = top_path.metadata().ok().and_then(|m| m.modified().ok());

        let mut top_changed = false;
        {
            let mut known = self.top_mtime.write().unwrap();
            if mtime != *known {
                let fresh = match mtime {
                    Some(mtime) => load_top_mtime(&top_path, mtime)?,
                    None => Vec::new(),
                };
                *self.top.write().unwrap() = fresh;
                *known = mtime;
                top_changed = true;
            }
        }
        Ok((names, top_changed))
    }
}

fn load_unique_names(path: &Path) -> Option<u64> {
    let content = std::fs::read_to_string(path).ok()?;
    let v: serde_json::Value = serde_json::from_str(&content).ok()?;
    v.get("total_unique")?.as_u64()
}

fn load_top_mtime(path: &Path, mtime: SystemTime) -> std::io::Result<Vec<(String, u64)>> {
    let _ = mtime;
    let content = std::fs::read_to_string(path)?;
    let mut rows: Vec<(String, u64)> = content
        .lines()
        .filter_map(|line| {
            let (apex, count) = line.split_once('\t')?;
            Some((apex.to_string(), count.parse().ok()?))
        })
        .collect();
    rows.sort_unstable_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    Ok(rows)
}

/// Walk every frame and count subdomains per apex, writing a sorted
/// TSV artifact for `/v1/top`. Run off-peak (systemd timer / cron).
pub fn write_top_artifact(data_dir: &str) -> Result<usize, Box<dyn std::error::Error>> {
    let index = QueryIndex::open(data_dir, Box::new(FrontZstd::new(3)), 200_000)?;
    let apexes = index.known_apexes()?;
    let mut counts: Vec<(String, u64)> = Vec::with_capacity(apexes.len());
    for apex in &apexes {
        if let Ok(Some(names)) = index.lookup(apex) {
            counts.push((apex.clone(), names.len() as u64));
        }
    }
    counts.sort_unstable_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));

    let tmp_path = Path::new(data_dir).join("top.tsv.tmp");
    use std::io::Write;
    {
        let mut f = std::fs::File::create(&tmp_path)?;
        for (apex, count) in &counts {
            writeln!(f, "{apex}\t{count}")?;
        }
        f.sync_data()?;
    }
    std::fs::rename(&tmp_path, Path::new(data_dir).join("top.tsv"))?;
    Ok(counts.len())
}
