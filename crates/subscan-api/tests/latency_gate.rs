use std::time::Instant;

#[allow(unused_imports)]
use subscan_codec::{Codec, FrontZstdRev, RevAware};
use subscan_index::SegmentWriter;
use subscan_query::QueryIndex;

/// Synthetic corpus sized to stress the query path without slow setup:
/// APEX_COUNT apexes x NAMES_PER_APEX names across all 256 shards.
const APEX_COUNT: usize = 40_000;
const NAMES_PER_APEX: usize = 12;
const WARM_SAMPLES: usize = 20_000;
const COLD_SAMPLES: usize = 90;

fn percentile(mut samples: Vec<u128>, pct: f64) -> u128 {
    samples.sort_unstable();
    let idx = ((samples.len() as f64 - 1.0) * pct).round() as usize;
    samples[idx]
}

#[tokio::test]
#[ignore = "latency gate; run with --release -- --ignored"]
async fn latency_gate() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("idx");

    {
        let mut w =
            SegmentWriter::with_frame_target(&path, Box::new(FrontZstdRev::new(1)), 64 * 1024)
                .unwrap();
        for a in 0..APEX_COUNT {
            let apex = format!("bench{a}.example.com");
            for n in 0..NAMES_PER_APEX {
                w.add(&apex, &format!("svc{n}-node{a}")).unwrap();
            }
        }
        w.flush().unwrap();
    }

    let qi = QueryIndex::open(&path, Box::new(RevAware::new(1)), 500_000).unwrap();

    // Warm-up pass touches the first half once; the second half stays
    // genuinely cold (real frames on disk, never cached).
    let warm_half = APEX_COUNT / 2;
    for a in 0..warm_half {
        let _ = qi.lookup(&format!("bench{a}.example.com")).unwrap();
    }

    // Warm p99: repeated lookups that must hit the frame cache.
    let mut warm_us = Vec::with_capacity(WARM_SAMPLES);
    for i in 0..WARM_SAMPLES {
        let apex = format!("bench{}.example.com", i % warm_half);
        let start = Instant::now();
        let names = qi.lookup(&apex).unwrap();
        let elapsed = start.elapsed().as_micros();
        assert_eq!(names.unwrap().len(), NAMES_PER_APEX);
        warm_us.push(elapsed);
    }

    // Cold p95: a freshly-opened index instance has an empty frame
    // cache, so every sample pays disk read + zstd decode.
    let qi_cold = QueryIndex::open(&path, Box::new(RevAware::new(1)), 8).unwrap();
    let mut cold_us = Vec::with_capacity(COLD_SAMPLES);
    for i in 0..COLD_SAMPLES {
        let apex = format!("bench{}.example.com", i * (APEX_COUNT / COLD_SAMPLES));
        let start = Instant::now();
        let names = qi_cold.lookup(&apex).unwrap();
        let elapsed = start.elapsed().as_micros();
        assert_eq!(names.unwrap().len(), NAMES_PER_APEX);
        cold_us.push(elapsed);
    }

    let warm_p99 = percentile(warm_us, 0.99);
    let cold_p95 = percentile(cold_us, 0.95);

    println!("warm p99: {warm_p99}µs | cold p95: {cold_p95}µs");

    assert!(
        warm_p99 < 1_000,
        "warm p99 {warm_p99}µs exceeds 1000µs budget"
    );
    assert!(
        cold_p95 < 10_000,
        "cold p95 {cold_p95}µs exceeds 10000µs budget"
    );

    let [lookups, hits, misses, ..] = qi.stats.snapshot();
    println!("lookups={lookups} cache_hits={hits} cache_misses={misses}");
}
