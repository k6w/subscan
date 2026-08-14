use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::process;

use subscan_codec::{Codec, DictCodec, FrontZstd, FrontZstdRev, FsstCodec, NameBlock};
use subscan_query::QueryIndex;

const FRAME_TARGET_BYTES: usize = 64 * 1024;

fn load_names(paths: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for path in paths {
        let content =
            fs::read_to_string(path).unwrap_or_else(|e| panic!("cannot read {path}: {e}"));
        for line in content.lines() {
            let line = line.trim();
            if !line.is_empty() {
                out.push(line.to_string());
            }
        }
    }
    out
}

/// Dump every name stored in an index dir (one full hostname per line).
fn dump_index_names(dir: &str, out: &mut Vec<String>) -> usize {
    let qi = QueryIndex::open(dir, Box::new(FrontZstd::new(1)), 200_000)
        .unwrap_or_else(|e| panic!("cannot open index {dir}: {e}"));
    let mut count = 0usize;
    for apex in qi.known_apexes().unwrap() {
        if let Ok(Some(names)) = qi.lookup(&apex) {
            for n in names {
                out.push(format!("{n}.{apex}"));
                count += 1;
            }
        }
    }
    count
}

fn group_by_apex(names: &[String]) -> BTreeMap<String, Vec<String>> {
    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for name in names {
        if let Ok(Some(split)) = subscan_normalize::normalize(name)
            && let Some(sub) = split.subdomain
        {
            groups.entry(split.apex).or_default().push(sub);
        }
    }
    for subs in groups.values_mut() {
        subs.sort_unstable();
        subs.dedup();
    }
    groups
}

fn build_frames(groups: &BTreeMap<String, Vec<String>>) -> Vec<Vec<NameBlock>> {
    let mut frame = Vec::new();
    let mut frame_bytes = 0usize;
    let mut frames = Vec::new();

    for (apex, subs) in groups {
        let block = NameBlock {
            apex: apex.clone(),
            names: subs.clone(),
        };
        let block_bytes = block.raw_size_bytes();

        if !frame.is_empty() && frame_bytes + block_bytes > FRAME_TARGET_BYTES {
            frames.push(std::mem::take(&mut frame));
            frame_bytes = 0;
        }
        frame_bytes += block_bytes;
        frame.push(block);
    }
    if !frame.is_empty() {
        frames.push(frame);
    }
    frames
}

struct Candidate {
    name: &'static str,
    codec: Box<dyn Codec>,
}

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() < 2 {
        eprintln!(
            "usage: subscan-bench [--index-dir DIR]... <names-file> [more-files...]\n\
             Runs every codec candidate over the same corpus and prints a\n\
             comparison table (bytes/name, encode throughput, decode latency)."
        );
        process::exit(2);
    }

    let mut index_dirs = Vec::new();
    let mut files = Vec::new();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--index-dir" => {
                i += 1;
                index_dirs.push(args.get(i).expect("--index-dir needs value").clone());
            }
            other => files.push(other.to_string()),
        }
        i += 1;
    }

    let mut names = load_names(&files);
    println!("loaded {} names from {} file(s)", names.len(), files.len());

    // Enrich with live index contents when requested.
    for dir in &index_dirs {
        let before = names.len();
        let dumped = dump_index_names(dir, &mut names);
        println!("+ {dumped} names from index {dir}");
        let _ = before;
    }

    let groups = group_by_apex(&names);
    let total_subs: usize = groups.values().map(Vec::len).sum();
    let apexes = groups.len();
    println!(
        "corpus: {} unique subdomains across {} apexes ({:.2} names/apex)",
        total_subs,
        apexes,
        total_subs as f64 / apexes.max(1) as f64
    );

    let frames = build_frames(&groups);
    println!(
        "{} frames (target {} KiB)\n",
        frames.len(),
        FRAME_TARGET_BYTES / 1024
    );

    let candidates: Vec<Candidate> = vec![
        Candidate {
            name: "A front+zstd19",
            codec: Box::new(FrontZstd::default()),
        },
        Candidate {
            name: "B fsst",
            codec: Box::new(FsstCodec),
        },
        Candidate {
            name: "C dict+zstd19",
            codec: Box::new(DictCodec::default()),
        },
        Candidate {
            name: "D rev+zstd19",
            codec: Box::new(FrontZstdRev::default()),
        },
    ];

    println!(
        "{:<18} {:>10} {:>12} {:>12} {:>10} {:>10}",
        "codec", "B/name", "total bytes", "ratio", "enc MiB/s", "dec µs/f"
    );
    println!("{}", "-".repeat(76));

    let raw_total: usize = frames
        .iter()
        .flat_map(|f| f.iter())
        .map(|b| b.raw_size_bytes())
        .sum();

    for cand in &candidates {
        let mut encoded_total = 0usize;
        let mut decode_ns = 0u128;
        let enc_start = std::time::Instant::now();

        let mut encoded_frames: Vec<Vec<u8>> = Vec::with_capacity(frames.len());
        for frame in &frames {
            let encoded = cand.codec.encode(frame).expect("encode");
            encoded_total += encoded.len();
            encoded_frames.push(encoded);
        }
        let encode_secs = enc_start.elapsed().as_secs_f64().max(1e-9);

        for (frame, encoded) in frames.iter().zip(&encoded_frames) {
            let d = std::time::Instant::now();
            let decoded = cand.codec.decode(encoded).expect("decode");
            decode_ns += d.elapsed().as_nanos();
            debug_assert_eq!(decoded, *frame);
        }

        println!(
            "{:<18} {:>10.2} {:>12} {:>11.2}x {:>10.1} {:>10.1}",
            cand.name,
            encoded_total as f64 / total_subs.max(1) as f64,
            encoded_total,
            raw_total as f64 / encoded_total.max(1) as f64,
            raw_total as f64 / 1048576.0 / encode_secs,
            decode_ns as f64 / frames.len().max(1) as f64 / 1000.0
        );
    }
    println!(
        "\nraw bytes/name: {:.2}",
        raw_total as f64 / total_subs.max(1) as f64
    );
}
