mod journal;

use journal::JournalWriter;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use subscan_query::QueryIndex;

use subscan_codec::FrontZstdRev;
use subscan_ctlog::checkpoint::parse_checkpoint;
use subscan_ctlog::cursors::{CursorKind, CursorStore};
use subscan_ctlog::loglist::{LogDescriptor, is_tailable, parse_log_list};
use subscan_ctlog::namestile::parse_names_tile;
use subscan_ctlog::rfc6962::{SthResponse, parse_get_entries};
use subscan_ctlog::staticct::{data_tile_path, names_tile_path, parse_data_tile};
use subscan_index::SegmentWriter;
use subscan_parse::extract_names;

const CHROME_LOG_LIST: &str = "https://www.gstatic.com/ct/log_list/v3/log_list.json";
const APPLE_LOG_LIST: &str = "https://valid.apple.com/ct/log_list/current_log_list.json";
const RFC6962_BATCH: u64 = 64;
const STATS_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Default)]
struct Stats {
    certs_seen: AtomicU64,
    names_found: AtomicU64,
    names_indexed: AtomicU64,
    tiles_fetched: AtomicU64,
    rescued: AtomicU64,
}

impl Stats {
    fn snapshot(&self) -> (u64, u64, u64, u64) {
        (
            self.certs_seen.load(Ordering::Relaxed),
            self.names_found.load(Ordering::Relaxed),
            self.names_indexed.load(Ordering::Relaxed),
            self.tiles_fetched.load(Ordering::Relaxed),
        )
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Exponential backoff capped at 15 minutes.
fn backoff_delay(consecutive_failures: u32) -> Duration {
    let secs = 30u64.saturating_mul(1 << consecutive_failures.min(5));
    Duration::from_secs(secs.min(900))
}

fn print_stats(stats: &Stats) {
    let (certs, found, indexed, tiles) = stats.snapshot();
    let rescued = stats.rescued.load(Ordering::Relaxed);
    println!(
        "[stats] certs={certs} names_found={found} names_indexed={indexed} tiles={tiles} rescued={rescued}"
    );
}

fn open_verifier(data_dir: &str) -> Arc<QueryIndex> {
    Arc::new(
        QueryIndex::open(data_dir, Box::new(subscan_codec::RevAware::new(3)), 200_000)
            .expect("verifier index"),
    )
}

struct Shared {
    writer: Mutex<SegmentWriter>,
    cursors: Mutex<CursorStore>,
    journal: Mutex<JournalWriter>,
    /// Read-side of the same index, used to confirm bloom hits before
    /// dropping a name — makes dedup lossless.
    index_verify: Arc<QueryIndex>,
    stats: Stats,
}

impl Shared {
    fn get_cursor(&self, url: &str) -> Option<u64> {
        let store = self.cursors.lock().unwrap();
        store.get(url).ok().flatten().map(|c| c.tree_size)
    }

    fn set_cursor(&self, url: &str, kind: CursorKind, tree_size: u64) {
        let store = self.cursors.lock().unwrap();
        let _ = store.set(url, kind, tree_size, now());
    }
}

fn normalize_into(shared: &Shared, raw: &str) {
    if let Ok(Some(split)) = subscan_normalize::normalize(raw) {
        shared.stats.names_found.fetch_add(1, Ordering::Relaxed);
        if let Some(sub) = &split.subdomain {
            // Scope the writer guard: the verified-dedup path calls
            // insert_forced which must re-lock.
            let indexed_now = {
                let mut guard = shared.writer.lock().unwrap();
                match guard.add(&split.apex, sub) {
                    Ok(true) => true,
                    Ok(false) => {
                        // Bloom hint says seen — confirm before dropping
                        // so false positives never cost us a name.
                        let known = shared
                            .index_verify
                            .lookup(&split.apex)
                            .ok()
                            .flatten()
                            .is_some_and(|names| names.iter().any(|n| n == sub));
                        if known {
                            false
                        } else {
                            guard.insert_forced(&split.apex, sub).is_ok()
                        }
                    }
                    Err(_) => false,
                }
            };
            if indexed_now {
                shared.stats.names_indexed.fetch_add(1, Ordering::Relaxed);
                let mut j = shared.journal.lock().unwrap();
                let _ = j.append(&format!("{sub}.{}", split.apex));
            }
        }
    }
}

async fn fetch_text(client: &reqwest::Client, url: &str) -> reqwest::Result<String> {
    let resp = client
        .get(url)
        .timeout(Duration::from_secs(60))
        .header("Accept-Encoding", "gzip, identity")
        .send()
        .await?
        .error_for_status()?;
    let text = resp.text().await?;
    Ok(text)
}

async fn probe_supports(client: &reqwest::Client, base: &str, path: &str) -> bool {
    client
        .get(format!("{base}{path}"))
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map(|r| r.status().is_success())
        .unwrap_or(false)
}

async fn load_log_list(client: &reqwest::Client) -> reqwest::Result<Vec<LogDescriptor>> {
    let mut all = Vec::new();
    for url in [CHROME_LOG_LIST, APPLE_LOG_LIST] {
        match fetch_text(client, url).await {
            Ok(body) => match parse_log_list(&body) {
                Ok(mut logs) => {
                    println!("log list {url}: {} logs", logs.len());
                    all.append(&mut logs);
                }
                Err(e) => eprintln!("log list {url}: parse error: {e}"),
            },
            Err(e) => eprintln!("log list {url}: fetch error: {e}"),
        }
    }
    all.dedup_by(|a, b| a.url == b.url);
    Ok(all)
}

async fn tail_static_log(client: reqwest::Client, shared: Arc<Shared>, log: LogDescriptor) {
    let url = log.url.clone();
    let mut failures: u32 = 0;
    loop {
        let body = match fetch_text(&client, &format!("{url}/checkpoint")).await {
            Ok(b) => b,
            Err(e) => {
                failures += 1;
                eprintln!(
                    "[{}] checkpoint fetch failed (x{failures}): {e}",
                    log.description
                );
                tokio::time::sleep(backoff_delay(failures)).await;
                continue;
            }
        };
        let cp = match parse_checkpoint(&body) {
            Ok(cp) => cp,
            Err(e) => {
                failures += 1;
                eprintln!(
                    "[{}] unparseable checkpoint (x{failures}): {e}",
                    log.description
                );
                tokio::time::sleep(backoff_delay(failures)).await;
                continue;
            }
        };
        failures = 0;

        let start = shared.get_cursor(&url).unwrap_or(0);

        if cp.size <= start {
            tokio::time::sleep(Duration::from_secs(15)).await;
            continue;
        }

        let full_tiles = cp.size / 256;
        let has_partial = cp.size % 256 != 0;

        for tile in start / 256..full_tiles + u64::from(has_partial) {
            let is_last_partial = has_partial && tile == full_tiles;
            let width = if is_last_partial {
                Some(cp.size % 256)
            } else {
                None
            };

            // Names tile first: tiny JSONL instead of full cert bundles.
            let names_url = format!("{url}{}", names_tile_path(tile, width));
            let mut handled = false;

            if let Ok(body) = fetch_text(&client, &names_url).await {
                for entry in parse_names_tile(&body) {
                    for name in &entry {
                        normalize_into(&shared, name);
                    }
                }
                shared.stats.tiles_fetched.fetch_add(1, Ordering::Relaxed);
                handled = true;
            }

            if !handled {
                let data_url = format!("{url}{}", data_tile_path(tile, width));
                match fetch_bytes_gz(&client, &data_url).await {
                    Ok(bytes) => match parse_data_tile(&bytes) {
                        Ok(leaves) => {
                            for (leaf, _) in leaves {
                                shared.stats.certs_seen.fetch_add(1, Ordering::Relaxed);
                                let der = match leaf {
                                    subscan_ctlog::staticct::TileLeafDer::Certificate(d) => d,
                                    subscan_ctlog::staticct::TileLeafDer::PrecertTbs {
                                        tbs,
                                        ..
                                    } => tbs,
                                };
                                for name in extract_names(&der).unwrap_or_default() {
                                    normalize_into(&shared, &name);
                                }
                            }
                            shared.stats.tiles_fetched.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(e) => eprintln!("[{}] tile {tile} decode error: {e}", log.description),
                    },
                    Err(e) => {
                        eprintln!("[{}] data tile {tile} fetch failed: {e}", log.description);
                        break;
                    }
                }
            }

            shared.set_cursor(
                &url,
                CursorKind::StaticCt,
                if is_last_partial {
                    cp.size
                } else {
                    (tile + 1) * 256
                },
            );

            if shared.stats.names_indexed.load(Ordering::Relaxed) % 50_000 == 0 {
                let _ = shared.writer.lock().unwrap().flush();
            }

            tokio::task::yield_now().await;
        }

        tokio::time::sleep(Duration::from_secs(10)).await;
    }
}

async fn fetch_bytes_gz(client: &reqwest::Client, url: &str) -> reqwest::Result<Vec<u8>> {
    let resp = client
        .get(url)
        .timeout(Duration::from_secs(120))
        .header("Accept-Encoding", "gzip, identity")
        .send()
        .await?
        .error_for_status()?;
    let bytes = resp.bytes().await?;
    Ok(bytes.to_vec())
}

async fn tail_rfc6962_log(client: reqwest::Client, shared: Arc<Shared>, log: LogDescriptor) {
    let url = log.url.clone();
    let mut failures: u32 = 0;
    loop {
        let sth_body = match fetch_text(&client, &format!("{url}/ct/v1/get-sth")).await {
            Ok(b) => b,
            Err(e) => {
                failures += 1;
                eprintln!("[{}] get-sth failed (x{failures}): {e}", log.description);
                tokio::time::sleep(backoff_delay(failures)).await;
                continue;
            }
        };
        failures = 0;
        let sth: SthResponse = match serde_json::from_str(&sth_body) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("[{}] bad sth json: {e}", log.description);
                tokio::time::sleep(Duration::from_secs(30)).await;
                continue;
            }
        };

        let start = shared.get_cursor(&url).unwrap_or(0);

        let mut pos = start;
        while pos < sth.tree_size {
            let end = (pos + RFC6962_BATCH - 1).min(sth.tree_size - 1);
            let entries_url = format!("{url}/ct/v1/get-entries?start={pos}&end={end}");
            let body = match fetch_text(&client, &entries_url).await {
                Ok(b) => b,
                Err(e) => {
                    failures += 1;
                    eprintln!(
                        "[{}] get-entries failed at {pos} (x{failures}): {e}",
                        log.description
                    );
                    tokio::time::sleep(backoff_delay(failures)).await;
                    break;
                }
            };

            match parse_get_entries(&body) {
                Ok(entries) => {
                    for entry in entries {
                        let der = match entry {
                            Ok(subscan_ctlog::rfc6962::LogEntryDer::Certificate(d)) => d,
                            Ok(subscan_ctlog::rfc6962::LogEntryDer::PrecertTbs { tbs, .. }) => tbs,
                            Err(_) => continue,
                        };
                        shared.stats.certs_seen.fetch_add(1, Ordering::Relaxed);
                        for name in extract_names(&der).unwrap_or_default() {
                            normalize_into(&shared, &name);
                        }
                    }
                    pos = end + 1;
                    shared.set_cursor(&url, CursorKind::Rfc6962, pos);
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
                Err(e) => {
                    eprintln!("[{}] entries parse error at {pos}: {e}", log.description);
                    break;
                }
            }

            tokio::task::yield_now().await;
        }

        tokio::time::sleep(Duration::from_secs(15)).await;
    }
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!("usage: subscan-ingest <data-dir> <db-path> [--max-logs N]");
        std::process::exit(2);
    }
    let data_dir = args[1].clone();
    let db_path = args[2].clone();
    let max_logs: usize = args
        .iter()
        .position(|a| a == "--max-logs")
        .and_then(|i| args.get(i + 1))
        .and_then(|v| v.parse().ok())
        .unwrap_or(8);

    let client = reqwest::Client::builder()
        .user_agent("subscan-ingest/0.1 (+ct-monitor)")
        .build()
        .expect("http client");

    let logs = load_log_list(&client).await.unwrap_or_default();
    let mut static_logs = Vec::new();
    let mut rfc_logs = Vec::new();

    for log in logs.iter().filter(|l| is_tailable(l)).take(max_logs * 2) {
        if probe_supports(&client, &log.url, "/checkpoint").await {
            static_logs.push(log.clone());
        } else if probe_supports(&client, &log.url, "/ct/v1/get-sth").await {
            rfc_logs.push(log.clone());
        }
        if static_logs.len() >= max_logs {
            break;
        }
    }

    let writer =
        SegmentWriter::open(&data_dir, Box::new(FrontZstdRev::new(12))).expect("segment writer");
    let cursors = Mutex::new(CursorStore::open(&db_path).expect("cursor store"));
    let journal_writer = JournalWriter::open(std::path::Path::new(&data_dir).join("recent.jsonl"))
        .expect("recent journal");
    let index_verify = open_verifier(&data_dir);
    let shared = Arc::new(Shared {
        writer: Mutex::new(writer),
        cursors,
        journal: Mutex::new(journal_writer),
        index_verify,
        stats: Stats::default(),
    });

    println!(
        "tailing {} static-ct + {} rfc6962 logs",
        static_logs.len(),
        rfc_logs.len()
    );

    // Periodic background merge: consolidate fragmented shards so
    // lookups never degrade from multi-frame apex spans.
    {
        let shared = shared.clone();
        tokio::spawn(async move {
            let mut last_merged_at: u64 = 0;
            loop {
                tokio::time::sleep(Duration::from_secs(1800)).await;
                let indexed_now = shared.stats.names_indexed.load(Ordering::Relaxed);
                if indexed_now == 0 || indexed_now == last_merged_at {
                    continue;
                }
                last_merged_at = indexed_now;
                let mut guard = shared.writer.lock().unwrap();
                match guard.merge_all() {
                    Ok(merged) if !merged.is_empty() => {
                        println!("[merge] consolidated {} shards", merged.len());
                        for (shard, stats) in &merged {
                            println!(
                                "[merge] shard {shard:#04x}: {} -> {} records, {} -> {} bytes",
                                stats.records_before,
                                stats.records_after,
                                stats.bytes_before,
                                stats.bytes_after
                            );
                        }
                        let _ = guard.persist_seen_meta();
                    }
                    Ok(_) => {}
                    Err(e) => eprintln!("[merge] failed: {e}"),
                }
            }
        });
    }

    let mut tasks = Vec::new();
    for log in static_logs {
        tasks.push(tokio::spawn(tail_static_log(
            client.clone(),
            shared.clone(),
            log,
        )));
    }
    for log in rfc_logs.into_iter().take(max_logs / 2) {
        tasks.push(tokio::spawn(tail_rfc6962_log(
            client.clone(),
            shared.clone(),
            log,
        )));
    }

    let stats_shared = shared.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(STATS_INTERVAL).await;
            let _ = stats_shared.index_verify.reload_all();
            print_stats(&stats_shared.stats);
        }
    });

    tokio::signal::ctrl_c().await.expect("ctrl-c handler");
    println!("shutting down, flushing...");
    print_stats(&shared.stats);
    let _ = shared.writer.lock().unwrap().flush();
    for t in tasks {
        t.abort();
    }
    println!("bye");
}
