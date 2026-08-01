pub mod bloom;
pub mod store;

use bloom::SeenFilter;

use blake3::Hasher;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use subscan_codec::{Codec, CodecError, NameBlock};

pub use store::ShardStore;

pub const SHARD_COUNT: usize = 256;
/// Unsorted idx records tolerated before the writer re-sorts the file.
/// Keeps reader-side linear scans short without rewriting on every flush.
pub const IDX_SORT_THRESHOLD: u64 = 4096;
pub const DEFAULT_FRAME_TARGET: usize = 64 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum IndexError {
    #[error("io error: {0}")]
    Io(#[from] io::Error),
    #[error("codec error: {0}")]
    Codec(#[from] CodecError),
    #[error("corrupt segment: {0}")]
    Corrupt(&'static str),
}

pub fn shard_of(apex: &str) -> usize {
    let hash = Hasher::new().update(apex.as_bytes()).finalize();
    hash.as_bytes()[0] as usize
}

/// Buffered writer that packs (apex, names) pairs into codec-encoded
/// frames per shard. Each frame write appends to `<shard>.seg` and a
/// record `(apex_hash, offset, len)` to `<shard>.idx`.
pub struct SegmentWriter {
    dir: PathBuf,
    codec: Box<dyn Codec>,
    frame_target: usize,
    shards: Vec<ShardBuffer>,
    seen: Option<SeenFilter>,
}

struct ShardBuffer {
    seg: File,
    idx: File,
    offset: u64,
    generation: u32,
    /// Records `[0, sorted_count)` in the idx are hash-sorted.
    sorted_count: u64,
    pending: std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
    pending_bytes: usize,
}

impl ShardBuffer {
    fn shard_paths(dir: &Path, shard: usize) -> (PathBuf, PathBuf) {
        (
            dir.join(format!("shard-{shard:02x}.seg")),
            dir.join(format!("shard-{shard:02x}.idx")),
        )
    }

    /// Read generation + sorted-prefix count from a v3 idx header.
    /// Returns `(generation, file_len, sorted_count)`; zeros for legacy
    /// or missing files.
    fn read_generation(idx_path: &Path) -> io::Result<(u32, u64, u64)> {
        if !idx_path.exists() {
            return Ok((0, 0, 0));
        }
        let len = fs::metadata(idx_path)?.len();
        if len < store::HEADER_SIZE {
            return Ok((0, len, 0));
        }
        let mut f = File::open(idx_path)?;
        let mut header = [0u8; store::HEADER_SIZE as usize];
        f.read_exact(&mut header)?;
        if header[..4] == store::IDX_MAGIC && header[4] == store::IDX_VERSION {
            Ok((
                u32::from_le_bytes(header[8..12].try_into().unwrap()),
                len,
                u64::from_le_bytes(header[16..24].try_into().unwrap()),
            ))
        } else {
            Ok((0, len, 0))
        }
    }

    fn open(dir: &Path, shard: usize) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let (seg_path, idx_path) = Self::shard_paths(dir, shard);
        let seg = OpenOptions::new()
            .create(true)
            .append(true)
            .read(true)
            .open(&seg_path)?;
        let (generation, idx_len, sorted_count) = Self::read_generation(&idx_path)?;
        let mut idx = OpenOptions::new()
            .create(true)
            .append(true)
            .read(true)
            .open(&idx_path)?;

        // Fresh (or legacy headerless) files get a v2 header with a
        // fresh generation so concurrent readers can track rewrites.
        if idx_len < store::HEADER_SIZE {
            let new_gen = generation.max(1);
            store::write_idx_header(&mut idx, new_gen)?;
            let offset = seg.metadata()?.len();
            return Ok(Self {
                seg,
                idx,
                offset,
                generation: new_gen,
                sorted_count: 0,
                pending: Default::default(),
                pending_bytes: 0,
            });
        }

        idx.seek(SeekFrom::End(0))?;
        let offset = seg.metadata()?.len();
        Ok(Self {
            seg,
            idx,
            offset,
            generation,
            sorted_count,
            pending: Default::default(),
            pending_bytes: 0,
        })
    }
}

impl SegmentWriter {
    pub fn open(dir: impl Into<PathBuf>, codec: Box<dyn Codec>) -> io::Result<Self> {
        Self::with_frame_target(dir, codec, DEFAULT_FRAME_TARGET)
    }

    pub fn with_frame_target(
        dir: impl Into<PathBuf>,
        codec: Box<dyn Codec>,
        frame_target: usize,
    ) -> io::Result<Self> {
        let dir = dir.into();
        let mut shards = Vec::with_capacity(SHARD_COUNT);
        for shard in 0..SHARD_COUNT {
            shards.push(ShardBuffer::open(&dir, shard)?);
        }
        let seen = SeenFilter::open(&dir).ok();
        Ok(Self {
            dir,
            codec,
            frame_target,
            shards,
            seen,
        })
    }

    /// Buffer one subdomain under its apex. Names are deduplicated and
    /// sorted at flush time; duplicates across calls collapse. Returns
    /// false when the seen-filter (if enabled) already knows the name.
    pub fn add(&mut self, apex: &str, subdomain: &str) -> io::Result<bool> {
        if subdomain.is_empty() {
            return Ok(false);
        }
        if let Some(seen) = self.seen.as_mut() {
            if seen.contains_and_insert(apex, subdomain) {
                return Ok(false);
            }
        }
        self.buffer(apex, subdomain)?;
        Ok(true)
    }

    /// Insert unconditionally, bypassing the seen filter (but recording
    /// into it so future false positives stay detectable). Used by the
    /// verified-dedup path: bloom said "seen", index said "actually new".
    pub fn insert_forced(&mut self, apex: &str, subdomain: &str) -> io::Result<()> {
        if let Some(seen) = self.seen.as_mut() {
            seen.record(apex, subdomain);
        }
        self.buffer(apex, subdomain)?;
        Ok(())
    }

    fn buffer(&mut self, apex: &str, subdomain: &str) -> io::Result<()> {
        let shard = shard_of(apex);
        let buf = &mut self.shards[shard];
        let set = buf.pending.entry(apex.to_string()).or_default();
        if set.insert(subdomain.to_string()) {
            buf.pending_bytes += subdomain.len() + 1;
        }
        if buf.pending_bytes >= self.frame_target {
            self.flush_shard(shard)?;
        }
        Ok(())
    }

    /// Persisted estimate of cumulative unique names from the seen
    /// filter, when enabled.
    pub fn total_unique_estimate(&self) -> Option<u64> {
        self.seen.as_ref().map(|f| f.total_unique_estimate())
    }

    pub fn persist_seen_meta(&self) -> std::io::Result<()> {
        match self.seen.as_ref() {
            Some(f) => f.persist_meta(),
            None => Ok(()),
        }
    }

    pub fn flush(&mut self) -> io::Result<()> {
        for shard in 0..SHARD_COUNT {
            self.flush_shard(shard)?;
            {
                let buf = &mut self.shards[shard];
                buf.seg.flush()?;
                buf.idx.flush()?;
                buf.seg.sync_data()?;
                buf.idx.sync_data()?;
            }
            self.sort_idx_if_needed(shard)?;
        }
        Ok(())
    }

    /// Rewrite a shard's idx so every record sits in one hash-sorted
    /// run, letting readers binary-search the memory map instead of
    /// heap-loading records. Cheap: the idx is 20 bytes per apex and is
    /// only rewritten once the unsorted tail grows past the threshold.
    pub fn sort_idx_if_needed(&mut self, shard: usize) -> io::Result<bool> {
        let (seg_path, idx_path) = ShardBuffer::shard_paths(&self.dir, shard);
        if !idx_path.exists() {
            return Ok(false);
        }
        let total = fs::metadata(&idx_path)?
            .len()
            .saturating_sub(store::HEADER_SIZE)
            / store::RECORD_SIZE;
        let sorted = self.shards[shard].sorted_count;
        let tail = total.saturating_sub(sorted);
        if tail < IDX_SORT_THRESHOLD || total == 0 {
            return Ok(false);
        }

        let mut records = {
            let st = ShardStore::open(&idx_path, &seg_path)?;
            st.all_records()
        };
        records.sort_unstable_by_key(|r| r.0);

        let tmp = idx_path.with_extension("idx.sorting");
        {
            let mut out = File::create(&tmp)?;
            store::write_idx_header_full(
                &mut out,
                self.shards[shard].generation.wrapping_add(1).max(1),
                records.len() as u64,
            )?;
            let mut out = OpenOptions::new().append(true).open(&tmp)?;
            let mut buf = Vec::with_capacity(records.len() * store::RECORD_SIZE as usize);
            for (hash, offset, len) in &records {
                buf.extend_from_slice(hash);
                buf.extend_from_slice(&offset.to_le_bytes());
                buf.extend_from_slice(&len.to_le_bytes());
            }
            out.write_all(&buf)?;
            out.sync_data()?;
        }
        fs::rename(&tmp, &idx_path)?;

        // Reopen our handles on the rewritten file.
        self.shards[shard] = ShardBuffer::open(&self.dir, shard)?;
        Ok(true)
    }

    fn flush_shard(&mut self, shard: usize) -> io::Result<()> {
        let buf = &mut self.shards[shard];
        if buf.pending.is_empty() {
            return Ok(());
        }

        let blocks: Vec<NameBlock> = buf
            .pending
            .iter()
            .map(|(apex, subs)| NameBlock {
                apex: apex.clone(),
                names: subs.iter().cloned().collect(),
            })
            .collect();
        buf.pending.clear();
        buf.pending_bytes = 0;

        let encoded = self
            .codec
            .encode(&blocks)
            .map_err(|e| io::Error::other(format!("frame encode failed: {e}")))?;

        let start = buf.offset;
        buf.seg.write_all(&encoded)?;
        buf.offset += encoded.len() as u64;

        for block in &blocks {
            let hash = Hasher::new().update(block.apex.as_bytes()).finalize();
            let h: &[u8; 32] = hash.as_bytes();
            buf.idx.write_all(&h[..8])?;
            buf.idx.write_all(&start.to_le_bytes())?;
            buf.idx.write_all(&(encoded.len() as u32).to_le_bytes())?;
        }

        Ok(())
    }

    pub fn data_dir(&self) -> &Path {
        &self.dir
    }
}

/// Point-lookup reader over the on-disk shard files produced by
/// SegmentWriter. The in-memory index is one record per apex.
pub struct IndexReader {
    dir: PathBuf,
    codec: Box<dyn Codec>,
    stores: Vec<Option<ShardStore>>,
}

impl IndexReader {
    pub fn open(dir: impl Into<PathBuf>, codec: Box<dyn Codec>) -> io::Result<Self> {
        let dir = dir.into();
        let mut stores = Vec::with_capacity(SHARD_COUNT);
        for shard in 0..SHARD_COUNT {
            let idx_path = dir.join(format!("shard-{shard:02x}.idx"));
            let seg_path = dir.join(format!("shard-{shard:02x}.seg"));
            if idx_path.exists() && seg_path.exists() {
                stores.push(Some(ShardStore::open(idx_path, seg_path)?));
            } else {
                stores.push(None);
            }
        }
        Ok(Self { dir, codec, stores })
    }

    pub fn lookup(&self, apex: &str) -> Result<Option<Vec<String>>, IndexError> {
        let shard = shard_of(apex);
        let Some(store) = self.stores[shard].as_ref() else {
            return Ok(None);
        };
        let frames = store.find_all(apex);
        if frames.is_empty() {
            return Ok(None);
        }

        let seg_path = self.dir.join(format!("shard-{shard:02x}.seg"));
        let mut file = File::open(&seg_path)?;

        let target = Hasher::new().update(apex.as_bytes()).finalize();
        let target_bytes: &[u8; 32] = target.as_bytes();

        let mut names: Vec<String> = Vec::new();
        let mut seen = false;
        for (offset, len) in frames {
            file.seek(SeekFrom::Start(offset))?;
            let mut frame = vec![0u8; len as usize];
            file.read_exact(&mut frame)?;

            for block in self.codec.decode(&frame)? {
                let hash = Hasher::new().update(block.apex.as_bytes()).finalize();
                if hash.as_bytes()[..8] == target_bytes[..8] && block.apex == apex {
                    seen = true;
                    names.extend(block.names);
                }
            }
        }

        if !seen {
            return Ok(None);
        }
        names.sort_unstable();
        names.dedup();
        Ok(Some(names))
    }

    pub fn total_index_records(&self) -> usize {
        self.stores.iter().flatten().map(ShardStore::len).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use subscan_codec::FrontZstd;
    use tempfile::TempDir;

    fn tmpdir() -> TempDir {
        TempDir::new().unwrap()
    }

    fn codec() -> Box<dyn Codec> {
        Box::new(FrontZstd::new(3))
    }

    #[test]
    fn round_trip_across_shards_and_frames() {
        let tmp = tmpdir();
        let dir = tmp.path().join("idx");

        {
            let mut w = SegmentWriter::with_frame_target(&dir, codec(), 512).unwrap();
            for i in 0..2000usize {
                let apex = format!("apex{}.example.com", i % 40);
                w.add(&apex, &format!("host-{i}")).unwrap();
                w.add(&apex, "www").unwrap();
                w.add(&apex, "www").unwrap();
            }
            w.flush().unwrap();
        }

        let r = IndexReader::open(&dir, codec()).unwrap();
        assert!(r.total_index_records() >= 40);

        let names = r.lookup("apex0.example.com").unwrap().unwrap();
        assert!(names.contains(&"www".to_string()));
        assert!(names.contains(&"host-1960".to_string()));

        let names20 = r.lookup("apex20.example.com").unwrap().unwrap();
        assert!(names20.contains(&"host-1980".to_string()));

        assert!(r.lookup("never-seen.example.net").unwrap().is_none());
    }

    #[test]
    fn empty_subdomain_ignored_and_dedupe_works() {
        let tmp = tmpdir();
        let dir = tmp.path().join("idx");
        let mut w = SegmentWriter::with_frame_target(&dir, codec(), 1 << 20).unwrap();
        w.add("a.com", "").unwrap();
        w.add("a.com", "x").unwrap();
        w.add("a.com", "x").unwrap();
        w.flush().unwrap();

        let r = IndexReader::open(&dir, codec()).unwrap();
        assert_eq!(r.lookup("a.com").unwrap().unwrap(), vec!["x"]);
    }

    #[test]
    fn proptest_round_trip_small_frames() {
        use proptest::prelude::*;

        proptest!(|(seeds in proptest::collection::vec(proptest::num::usize::ANY, 1..500))| {
            let tmp = tmpdir();
            let dir = tmp.path().join("idx");
            let mut expected: std::collections::HashMap<String, Vec<String>> = Default::default();
            {
                let mut w = SegmentWriter::with_frame_target(&dir, codec(), 256).unwrap();
                for (n, s) in seeds.iter().enumerate() {
                    let apex = format!("p{}.example.com", s % 17);
                    let sub = format!("s{n}-{s}");
                    w.add(&apex, &sub).unwrap();
                    expected.entry(apex).or_default().push(sub);
                }
                w.flush().unwrap();
            }
            let r = IndexReader::open(&dir, codec()).unwrap();
            for (apex, mut subs) in expected {
                subs.sort_unstable();
                subs.dedup();
                prop_assert_eq!(r.lookup(&apex).unwrap().unwrap(), subs);
            }
        });
    }
}

/// Statistics from a shard merge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MergeStats {
    pub records_before: usize,
    pub records_after: usize,
    pub bytes_before: u64,
    pub bytes_after: u64,
}

impl SegmentWriter {
    /// Consolidate one shard in place: every apex's scattered frames
    /// collapse into a single frame reference. Single-writer operation
    /// by design — run it from the ingest process or with ingest
    /// stopped. Bumps the shard's idx generation so concurrent readers
    /// (QueryIndex) detect rotation and reopen.
    ///
    /// Pending (unflushed) names are flushed first and included.
    pub fn merge_shard(&mut self, shard: usize) -> io::Result<MergeStats> {
        self.flush_shard(shard)?;
        self.flush_shard(shard)?;
        {
            let buf = &mut self.shards[shard];
            buf.seg.flush()?;
            buf.idx.flush()?;
        }

        let generation = self.shards[shard].generation;
        let frame_target = self.frame_target;
        let (seg_path, idx_path) = ShardBuffer::shard_paths(&self.dir, shard);
        let records = {
            let store = ShardStore::open(&idx_path, &seg_path)?;
            store.all_offsets()
        };
        let records_before = records.len();
        let bytes_before = fs::metadata(&seg_path)?.len();

        if records_before == 0 {
            return Ok(MergeStats {
                records_before: 0,
                records_after: 0,
                bytes_before,
                bytes_after: bytes_before,
            });
        }

        // Decode every frame once, distributing names per apex.
        let seg_bytes = fs::read(&seg_path)?;
        let mut consolidated: std::collections::BTreeMap<[u8; 8], NameBlock> =
            std::collections::BTreeMap::new();
        for (offset, len) in &records {
            let frame = &seg_bytes[*offset as usize..(*offset + *len as u64) as usize];
            let blocks = self
                .codec
                .decode(frame)
                .map_err(|e| io::Error::other(format!("merge: corrupt frame at {offset}: {e}")))?;
            for block in blocks {
                let h = store::apex_hash(&block.apex);
                let entry = consolidated.entry(h).or_insert_with(|| NameBlock {
                    apex: block.apex.clone(),
                    names: Vec::new(),
                });
                entry.names.extend(block.names.iter().cloned());
            }
        }
        for block in consolidated.values_mut() {
            block.names.sort_unstable();
            block.names.dedup();
        }

        if consolidated.len() == records_before {
            // Nothing to consolidate: skip the rewrite entirely.
            return Ok(MergeStats {
                records_before,
                records_after: records_before,
                bytes_before,
                bytes_after: bytes_before,
            });
        }

        // Encode consolidated blocks into fresh tmp files under a new
        // generation.
        let new_gen = generation.wrapping_add(1).max(1);
        let tmp_seg_path = seg_path.with_extension("seg.merging");
        let tmp_idx_path = idx_path.with_extension("idx.merging");
        {
            let mut out_seg = File::create(&tmp_seg_path)?;
            let mut out_idx = File::create(&tmp_idx_path)?;
            // `consolidated` is a BTreeMap keyed by apex hash, so the
            // records below are emitted in hash order: declare the whole
            // file sorted so readers can binary-search the mapping.
            store::write_idx_header_full(&mut out_idx, new_gen, consolidated.len() as u64)?;

            let mut written = 0u64;
            let mut batch: Vec<NameBlock> = Vec::new();
            let mut batch_bytes = 0usize;

            let flush_batch = |batch: &mut Vec<NameBlock>,
                               written: &mut u64,
                               out_seg: &mut File,
                               out_idx: &mut File|
             -> io::Result<()> {
                if batch.is_empty() {
                    return Ok(());
                }
                let encoded = self_codec_encode(&*self.codec, batch)?;
                let start = *written;
                out_seg.write_all(&encoded)?;
                *written += encoded.len() as u64;
                for b in batch.iter() {
                    let h = store::apex_hash(&b.apex);
                    out_idx.write_all(&h)?;
                    out_idx.write_all(&start.to_le_bytes())?;
                    out_idx.write_all(&(encoded.len() as u32).to_le_bytes())?;
                }
                batch.clear();
                Ok(())
            };

            for block in consolidated.values() {
                let block_bytes =
                    block.apex.len() + block.names.iter().map(|n| n.len()).sum::<usize>();
                if batch_bytes + block_bytes > frame_target && !batch.is_empty() {
                    flush_batch(&mut batch, &mut written, &mut out_seg, &mut out_idx)?;
                    batch_bytes = 0;
                }
                batch_bytes += block_bytes;
                batch.push(block.clone());
            }
            flush_batch(&mut batch, &mut written, &mut out_seg, &mut out_idx)?;
            out_seg.sync_data()?;
            out_idx.sync_data()?;
        }

        // Atomic-enough swap: idx last (readers validate via generation).
        fs::rename(&tmp_seg_path, &seg_path)?;
        fs::rename(&tmp_idx_path, &idx_path)?;

        // Reopen our handles on the new files.
        let bytes_after = fs::metadata(&seg_path)?.len();
        let records_after = consolidated.len();
        self.shards[shard] = ShardBuffer::open(&self.dir, shard)?;

        Ok(MergeStats {
            records_before,
            records_after,
            bytes_before,
            bytes_after,
        })
    }

    /// Merge every shard; returns per-shard stats for shards that were
    /// actually rewritten.
    pub fn merge_all(&mut self) -> io::Result<Vec<(usize, MergeStats)>> {
        let mut out = Vec::new();
        for shard in 0..SHARD_COUNT {
            let stats = self.merge_shard(shard)?;
            if stats.records_before != stats.records_after {
                out.push((shard, stats));
            }
        }
        Ok(out)
    }
}

// Helper kept outside the impl so the merge closure stays borrow-simple.
fn self_codec_encode(codec: &dyn Codec, batch: &[NameBlock]) -> io::Result<Vec<u8>> {
    codec
        .encode(batch)
        .map_err(|e| io::Error::other(format!("merge encode failed: {e}")))
}

#[cfg(test)]
mod merge_tests {
    use super::*;
    use subscan_codec::FrontZstd;
    use subscan_query::QueryIndex;
    use tempfile::TempDir;

    fn codec() -> Box<dyn Codec> {
        Box::new(FrontZstd::new(1))
    }

    #[test]
    fn merge_consolidates_frames_and_bumps_generation() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("idx");

        let mut w = SegmentWriter::with_frame_target(&path, codec(), 256).unwrap();
        // Many flush cycles → the apex ends up spread across many frames.
        for i in 0..300usize {
            w.add("merged.example.com", &format!("svc{i}")).unwrap();
            if i % 25 == 0 {
                w.flush().unwrap();
            }
        }
        w.flush().unwrap();

        let shard = shard_of("merged.example.com");
        let idx_path = path.join(format!("shard-{shard:02x}.idx"));
        let records_before = {
            let store =
                ShardStore::open(&idx_path, path.join(format!("shard-{shard:02x}.seg"))).unwrap();
            (store.len(), store.generation())
        };
        assert!(records_before.0 > 1, "fixture must actually fragment");

        // A reader sees pre-merge state fine.
        let qi = QueryIndex::open(&path, codec(), 64).unwrap();
        assert_eq!(qi.lookup("merged.example.com").unwrap().unwrap().len(), 300);

        // Merge.
        let stats = w.merge_shard(shard).unwrap();
        assert_eq!(stats.records_after, 1);
        assert!(stats.bytes_after < stats.bytes_before);

        // Post-merge: writer's own view is consistent.
        w.add("merged.example.com", "post-merge").unwrap();
        w.flush().unwrap();

        // Reader detects rotation on reload and serves correct data.
        assert!(qi.reload_all() > 0);
        let names = qi.lookup("merged.example.com").unwrap().unwrap();
        assert_eq!(names.len(), 301);
        assert!(names.contains(&"post-merge".to_string()));
        assert!(names.contains(&"svc0".to_string()));

        // Fresh reader too.
        let qi2 = QueryIndex::open(&path, codec(), 64).unwrap();
        assert_eq!(
            qi2.lookup("merged.example.com").unwrap().unwrap().len(),
            301
        );

        let _ = (idx_path, records_before);
    }

    #[test]
    fn insert_forced_bypasses_filter_but_records() {
        let dir = TempDir::new().unwrap();
        let mut w = SegmentWriter::with_frame_target(dir.path(), codec(), 4096).unwrap();

        assert!(w.add("f.com", "x").unwrap());
        assert!(!w.add("f.com", "x").unwrap(), "bloom hit");
        w.insert_forced("f.com", "x").unwrap();
        w.insert_forced("g.com", "y").unwrap();
        w.flush().unwrap();

        let qi = QueryIndex::open(dir.path(), codec(), 16).unwrap();
        assert_eq!(qi.lookup("f.com").unwrap().unwrap(), vec!["x"]);
        assert_eq!(qi.lookup("g.com").unwrap().unwrap(), vec!["y"]);
    }
}
