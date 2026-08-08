mod anubis;
mod bevigil;
mod certstream;
mod chaos;
mod commoncrawl;
mod crtsh_bulk;
mod ct_replay;
mod czds;
mod fofa;
mod github_dork;
mod hagezi;
mod hudsonrock;
mod ia_replay;
mod mnemonic;
mod netlas;
mod otx;
mod prober;
mod robtex;
mod sonar_fdns;
mod threatminer;
mod urlscan;
mod wayback_cdx;
mod xreverselabs;
mod zoomeye;

use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use subscan_codec::FrontZstdRev;
use subscan_index::SegmentWriter;

pub struct Ingestor {
    pub writer: Mutex<SegmentWriter>,
    /// Read-side confirmation for bloom hits — makes dedup lossless.
    verifier: Mutex<subscan_query::QueryIndex>,
    pub names: AtomicU64,
    pub skipped: AtomicU64,
    pub rescued: AtomicU64,
    pub invalid: AtomicU64,
}

impl Ingestor {
    pub fn open(data_dir: &str) -> std::io::Result<Self> {
        let verifier = subscan_query::QueryIndex::open(
            data_dir,
            Box::new(subscan_codec::RevAware::new(3)),
            100_000,
        )?;
        Ok(Self {
            writer: Mutex::new(SegmentWriter::open(
                data_dir,
                Box::new(FrontZstdRev::new(12)),
            )?),
            verifier: Mutex::new(verifier),
            names: AtomicU64::new(0),
            skipped: AtomicU64::new(0),
            rescued: AtomicU64::new(0),
            invalid: AtomicU64::new(0),
        })
    }

    /// Normalize a raw hostname candidate and buffer it. Returns true
    /// when the name was new to the seen filter.
    pub fn ingest(&self, raw: &str) -> bool {
        let Ok(Some(split)) = subscan_normalize::normalize(raw) else {
            self.invalid.fetch_add(1, Ordering::Relaxed);
            return false;
        };
        let Some(sub) = &split.subdomain else {
            return false; // apex itself, not a subdomain record
        };
        let added = self.writer.lock().unwrap().add(&split.apex, sub);
        match added {
            Ok(true) => {
                self.names.fetch_add(1, Ordering::Relaxed);
                true
            }
            Ok(false) => {
                // Bloom hit — confirm against the index before dropping.
                // Writer lock is released first: insert_forced re-locks.
                let known = self
                    .verifier
                    .lock()
                    .unwrap()
                    .lookup(&split.apex)
                    .ok()
                    .flatten()
                    .is_some_and(|names| names.iter().any(|n| n == sub));
                if known {
                    self.skipped.fetch_add(1, Ordering::Relaxed);
                    false
                } else {
                    let inserted = self.writer.lock().unwrap().insert_forced(&split.apex, sub);
                    match inserted {
                        Ok(()) => {
                            self.names.fetch_add(1, Ordering::Relaxed);
                            self.rescued.fetch_add(1, Ordering::Relaxed);
                            true
                        }
                        Err(_) => false,
                    }
                }
            }
            Err(_) => false,
        }
    }

    pub fn flush(&self) {
        {
            let mut w = self.writer.lock().unwrap();
            let _ = w.flush();
            let _ = w.persist_seen_meta();
        }
        // Flushed names are now visible to lookups: refresh so future
        // bloom hits verify correctly.
        let _ = self.verifier.lock().unwrap().reload_all();
    }

    pub fn summary(&self) -> String {
        format!(
            "names={} skipped_seen={} rescued={} invalid={}",
            self.names.load(Ordering::Relaxed),
            self.skipped.load(Ordering::Relaxed),
            self.rescued.load(Ordering::Relaxed),
            self.invalid.load(Ordering::Relaxed)
        )
    }

    /// Refresh the verifier's view (call periodically on long runs).
    pub fn refresh_verifier(&self) {
        let _ = self.verifier.lock().unwrap().reload_all();
    }
}

pub fn write_progress_line(msg: impl std::fmt::Display) {
    let mut out = std::io::stderr().lock();
    let _ = writeln!(out, "[backfill] {msg}");
}

fn valid_data_dir(path: &str) -> Result<(), String> {
    if Path::new(path).exists() {
        Ok(())
    } else {
        Err(format!("data dir does not exist: {path}"))
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = run(&args);
    std::process::exit(code);
}

fn run(args: &[String]) -> i32 {
    let Some(cmd) = args.first() else {
        print_usage();
        return 2;
    };

    let result = match cmd.as_str() {
        "anubis" => with_ingestor(args, anubis::run),
        "bevigil" => with_ingestor(args, bevigil::run),
        "chaos" => with_ingestor(args, chaos::run),
        "commoncrawl" => with_ingestor(args, commoncrawl::run),
        "certstream" => with_ingestor(args, |_ing, opts| {
            let ingestor = Arc::new(Ingestor::open(&opts.data_dir).map_err(|e| e.to_string())?);
            let out = tokio::runtime::Runtime::new()
                .expect("tokio runtime")
                .block_on(certstream::run(ingestor.clone(), opts));
            ingestor.flush();
            write_progress_line(ingestor.summary());
            out
        }),
        "crtsh-bulk" => with_ingestor(args, crtsh_bulk::run),
        "ct-replay" => with_ingestor(args, ct_replay::run),
        "czds" => with_ingestor(args, czds::run),
        "dns-probe" => with_ingestor(args, |_ing, opts| {
            let ingestor = Arc::new(Ingestor::open(&opts.data_dir).map_err(|e| e.to_string())?);
            let out = tokio::runtime::Runtime::new()
                .expect("tokio runtime")
                .block_on(prober::run(ingestor.clone(), opts));
            ingestor.flush();
            write_progress_line(ingestor.summary());
            out
        }),
        "fofa" => with_ingestor(args, fofa::run),
        "github-dork" => with_ingestor(args, github_dork::run),
        "hagezi" => with_ingestor(args, hagezi::run),
        "hudsonrock" => with_ingestor(args, hudsonrock::run),
        "ia-replay" => with_ingestor(args, |ing, opts| {
            tokio::runtime::Runtime::new()
                .expect("tokio runtime")
                .block_on(ia_replay::run(ing, opts))
        }),
        "mnemonic" => with_ingestor(args, mnemonic::run),
        "netlas" => with_ingestor(args, netlas::run),
        "otx" => with_ingestor(args, otx::run),
        "robtex" => with_ingestor(args, robtex::run),
        "sonar-fdns" => with_ingestor(args, sonar_fdns::run),
        "threatminer" => with_ingestor(args, threatminer::run),
        "urlscan" => with_ingestor(args, urlscan::run),
        "wayback-cdx" => with_ingestor(args, wayback_cdx::run),
        "xreverselabs" => with_ingestor(args, xreverselabs::run),
        "zoomeye" => with_ingestor(args, zoomeye::run),
        "top-walk" => {
            let Ok(opts) = parse_opts(args) else {
                return 2;
            };
            match subscan_api::state::write_top_artifact(&opts.data_dir) {
                Ok(n) => write_progress_line(format!("top.tsv written: {n} apexes")),
                Err(e) => eprintln!("[backfill] failed: {e}"),
            }
            Ok(())
        }
        other => {
            eprintln!("unknown command: {other}");
            print_usage();
            return 2;
        }
    };

    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("[backfill] failed: {e}");
            1
        }
    }
}

fn print_usage() {
    eprintln!(
        "usage:\n\
         subscan-backfill hagezi --data-dir <dir> [--list light|medium|heavy|final|ultimate] [--url URL]\n\
         subscan-backfill chaos --data-dir <dir> --program <id>          (needs CHAOS_API_KEY)\n\
         subscan-backfill commoncrawl --data-dir <dir> [--crawl CC-MAIN-2024-10] [--max-files 3]\n\
         subscan-backfill czds --data-dir <dir>                          (needs CZDS_USERNAME/PASSWORD)\n\
         subscan-backfill ia-replay --data-dir <dir> --log-url <url> [--limit N]\n\
         subscan-backfill dns-probe --data-dir <dir> [--qps 500] [--wordlist f] [--max-apexes N]\n\
         subscan-backfill top-walk --data-dir <dir>\n\
         \n\
         === CT + DNS + Web sources ===\n\
         \n\
         subscan-backfill ct-replay --data-dir <dir> [--limit N] [--active-only] [--politeness MS]\n\
         subscan-backfill crtsh-bulk --data-dir <dir> [--tlds FILE] [--politeness MS]\n\
         subscan-backfill sonar-fdns --data-dir <dir> [--dataset FILE] [--all] [--max-bytes N]\n\
         subscan-backfill wayback-cdx --data-dir <dir> [--tlds FILE] [--limit N] [--politeness MS]\n\
         subscan-backfill otx --data-dir <dir> [--domains FILE] [--politeness MS]  (needs OTX_API_KEY)\n\
         subscan-backfill urlscan --data-dir <dir> [--domains FILE] [--limit N]    (needs URLSCAN_API_KEY)\n\
         subscan-backfill github-dork --data-dir <dir> [--domains FILE] [--github-token TOKEN]\n\
         subscan-backfill certstream --data-dir <dir> [--url URL] [--domains FILE]\n\
         \n\
         === NEW: Threat Intel + Passive DNS ===\n\
         \n\
         subscan-backfill anubis --data-dir <dir> [--domains FILE] [--politeness MS]\n\
         subscan-backfill bevigil --data-dir <dir> [--domains FILE] [--politeness MS]  (needs BEVIGIL_API_KEY)\n\
         subscan-backfill fofa --data-dir <dir> [--domains FILE] [--politeness MS]     (needs FOFA_EMAIL/FOFA_KEY)\n\
         subscan-backfill hudsonrock --data-dir <dir> [--domains FILE] [--politeness MS]\n\
         subscan-backfill mnemonic --data-dir <dir> [--domains FILE] [--politeness MS]\n\
         subscan-backfill netlas --data-dir <dir> [--domains FILE] [--politeness MS]   (needs NETLAS_API_KEY)\n\
         subscan-backfill robtex --data-dir <dir> [--domains FILE] [--politeness MS]\n\
         subscan-backfill threatminer --data-dir <dir> [--domains FILE] [--politeness MS]\n\
         subscan-backfill xreverselabs --data-dir <dir> --input FILE\n\
         subscan-backfill zoomeye --data-dir <dir> [--domains FILE] [--politeness MS]  (needs ZOOMEYE_API_KEY)"
    );
}

struct Options {
    data_dir: String,
    flags: std::collections::HashMap<String, String>,
}

fn parse_opts(args: &[String]) -> Result<Options, String> {
    let mut data_dir = None;
    let mut flags = std::collections::HashMap::new();

    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if let Some(v) = arg.strip_prefix("--") {
            if let Some((k, inline)) = v.split_once('=') {
                flags.insert(k.to_string(), inline.to_string());
            } else {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| format!("missing value for --{v}"))?
                    .clone();
                if v == "data-dir" {
                    data_dir = Some(value);
                } else {
                    flags.insert(v.to_string(), value);
                }
            }
        }
        i += 1;
    }

    Ok(Options {
        data_dir: data_dir.ok_or("missing --data-dir")?,
        flags,
    })
}

fn with_ingestor(
    args: &[String],
    f: impl FnOnce(&Ingestor, &Options) -> Result<(), String>,
) -> Result<(), String> {
    let opts = parse_opts(args)?;
    valid_data_dir(&opts.data_dir)?;
    let ingestor = Ingestor::open(&opts.data_dir).map_err(|e| e.to_string())?;
    let out = f(&ingestor, &opts);
    ingestor.flush();
    write_progress_line(ingestor.summary());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use subscan_codec::FrontZstd;

    #[test]
    fn verified_dedup_rescues_bloom_false_positives() {
        let dir = tempfile::TempDir::new().unwrap();

        // 1. Seed the bloom filter with a name, then destroy the index
        //    files — simulating a false-positive hit on an unknown name.
        {
            #[allow(unused_mut)]
            let mut w =
                SegmentWriter::open(dir.path().to_str().unwrap(), Box::new(FrontZstd::new(1)))
                    .unwrap();
            w.add("ghost.example.com", "lost").unwrap();
            w.flush().unwrap();
            for entry in std::fs::read_dir(dir.path()).unwrap() {
                let p = entry.unwrap().path();
                if p.extension()
                    .map(|e| e == "idx" || e == "seg")
                    .unwrap_or(false)
                {
                    std::fs::remove_file(p).unwrap();
                }
            }
        }

        let ing = Ingestor::open(dir.path().to_str().unwrap()).unwrap();
        // Naive dedup would drop this as "seen"; verification rescues it.
        assert!(ing.ingest("lost.ghost.example.com"));
        assert_eq!(ing.rescued.load(Ordering::Relaxed), 1);
        ing.flush();

        // 2. Genuinely-known names still skip after the flush+refresh.

        assert!(!ing.ingest("lost.ghost.example.com"));
        assert!(ing.skipped.load(Ordering::Relaxed) >= 1);

        // 3. Survives on disk.
        let qi = subscan_query::QueryIndex::open(
            dir.path(),
            Box::new(subscan_codec::RevAware::new(1)),
            16,
        )
        .unwrap();
        assert_eq!(
            qi.lookup("example.com").unwrap().unwrap(),
            vec!["lost.ghost".to_string()]
        );
    }

    #[test]
    fn merge_via_writer_keeps_reader_correct() {
        let dir = tempfile::TempDir::new().unwrap();

        let mut writer =
            SegmentWriter::with_frame_target(dir.path(), Box::new(FrontZstd::new(1)), 256).unwrap();
        for i in 0..200usize {
            writer.add("frag.com", &format!("f{i}")).unwrap();
            if i % 20 == 0 {
                writer.flush().unwrap();
            }
        }
        writer.flush().unwrap();

        let shard = subscan_index::shard_of("frag.com");
        let stats = writer.merge_shard(shard).unwrap();
        assert_eq!(stats.records_after, 1);

        let qi =
            subscan_query::QueryIndex::open(dir.path(), Box::new(FrontZstd::new(1)), 16).unwrap();
        assert_eq!(qi.lookup("frag.com").unwrap().unwrap().len(), 200);
    }
}
