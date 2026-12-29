use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering};

use quick_cache::sync::Cache;

use subscan_codec::{Codec, NameBlock};
use subscan_index::store::{Reload, ShardStore};

#[cfg(unix)]
fn read_exact_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(file, buf, offset)
}

#[cfg(windows)]
fn read_exact_at(file: &File, mut buf: &mut [u8], mut offset: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        match file.seek_read(buf, offset) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => {
                buf = &mut buf[n..];
                offset += n as u64;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub enum QueryError {
    #[error("io error: {0}")]
    Io(#[from] io::Error),
    #[error("codec error: {0}")]
    Codec(#[from] subscan_codec::CodecError),
}

#[derive(Default)]
pub struct QueryStats {
    pub lookups: AtomicU64,
    pub cache_hits: AtomicU64,
    pub cache_misses: AtomicU64,
    pub idx_reloads: AtomicU64,
    pub bytes_read: AtomicU64,
}

impl QueryStats {
    pub fn snapshot(&self) -> [u64; 5] {
        [
            self.lookups.load(Ordering::Relaxed),
            self.cache_hits.load(Ordering::Relaxed),
            self.cache_misses.load(Ordering::Relaxed),
            self.idx_reloads.load(Ordering::Relaxed),
            self.bytes_read.load(Ordering::Relaxed),
        ]
    }
}

struct ShardState {
    store: ShardStore,
    seg: File,
    /// Bumped whenever the shard is reopened after a generation
    /// rotation; part of the frame-cache key so stale frames can never
    /// be served post-merge.
    epoch: u64,
}

impl ShardState {
    fn open(idx_path: &Path, seg_path: &Path) -> io::Result<Self> {
        let store = ShardStore::open(idx_path, seg_path)?;
        let seg = File::open(seg_path)?;
        Ok(Self {
            store,
            seg,
            epoch: 0,
        })
    }
}

static NEXT_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn next_epoch() -> u64 {
    NEXT_EPOCH.fetch_add(1, Ordering::Relaxed)
}

/// Production read layer over the on-disk index: persistent shard
/// handles, an LRU frame cache, and live reload of idx tails so a
/// separate ingest process can keep appending while we serve.
pub struct QueryIndex {
    dir: PathBuf,
    codec: Box<dyn Codec>,
    shards: RwLock<Vec<Option<ShardState>>>,
    cache: Cache<(u64, usize, u64), std::sync::Arc<Vec<NameBlock>>>,
    /// Results of targeted per-apex decodes, keyed by (epoch, shard,
    /// frame offset, apex). Point lookups decode a single block instead
    /// of a whole frame, so this is what keeps them warm.
    apex_cache: Cache<(u64, usize, u64, String), std::sync::Arc<Vec<String>>>,
    pub stats: QueryStats,
}

impl QueryIndex {
    pub fn open(
        dir: impl Into<PathBuf>,
        codec: Box<dyn Codec>,
        cache_items: u64,
    ) -> io::Result<Self> {
        let dir = dir.into();
        let mut shards = Vec::with_capacity(subscan_index::SHARD_COUNT);
        for shard in 0..subscan_index::SHARD_COUNT {
            let idx_path = dir.join(format!("shard-{shard:02x}.idx"));
            let seg_path = dir.join(format!("shard-{shard:02x}.seg"));
            if idx_path.exists() && seg_path.exists() {
                shards.push(Some(ShardState::open(&idx_path, &seg_path)?));
            } else {
                shards.push(None);
            }
        }
        Ok(Self {
            dir,
            codec,
            shards: RwLock::new(shards),
            cache: Cache::new(cache_items.max(1) as usize),
            apex_cache: Cache::new(cache_items.max(1) as usize),
            stats: QueryStats::default(),
        })
    }

    pub fn data_dir(&self) -> &Path {
        &self.dir
    }

    /// Re-scan every shard for newly appended idx records; reopen any
    /// shard whose generation rotated (merge). Cheap when nothing
    /// changed (one stat call per shard).
    pub fn reload_all(&self) -> usize {
        let mut picked_up = 0usize;
        let mut shards = self.shards.write().unwrap();

        for (i, slot) in shards.iter_mut().enumerate() {
            // A shard may have appeared after open (ingest created it).
            if slot.is_none() {
                let idx_path = self.dir.join(format!("shard-{i:02x}.idx"));
                let seg_path = self.dir.join(format!("shard-{i:02x}.seg"));
                if idx_path.exists() && seg_path.exists() {
                    if let Ok(mut fresh) = ShardState::open(&idx_path, &seg_path) {
                        fresh.epoch = next_epoch();
                        *slot = Some(fresh);
                        self.stats.idx_reloads.fetch_add(1, Ordering::Relaxed);
                    }
                }
                continue;
            }

            let state = slot.as_mut().unwrap();
            match state.store.reload() {
                Ok(Reload::Appended(n)) => {
                    picked_up += n;
                    self.stats.idx_reloads.fetch_add(1, Ordering::Relaxed);
                }
                Ok(Reload::Rotated) | Err(_) => {
                    // Merge rewrote the shard under a new generation:
                    // reopen from scratch; the epoch bump poisons all
                    // stale cache entries for this shard.
                    let idx_path = self.dir.join(format!("shard-{i:02x}.idx"));
                    let seg_path = self.dir.join(format!("shard-{i:02x}.seg"));
                    if let Ok(mut fresh) = ShardState::open(&idx_path, &seg_path) {
                        fresh.epoch = next_epoch();
                        *slot = Some(fresh);
                        picked_up += 1;
                        self.stats.idx_reloads.fetch_add(1, Ordering::Relaxed);
                    }
                }
                Ok(Reload::UpToDate) => {}
            }
        }
        picked_up
    }

    /// All subdomains for an apex, or None if unknown. Names are
    /// deduplicated and sorted.
    pub fn lookup(&self, apex: &str) -> Result<Option<Vec<String>>, QueryError> {
        self.stats.lookups.fetch_add(1, Ordering::Relaxed);

        let shard = subscan_index::shard_of(apex);
        let (frames, _find_epoch) = {
            let shards = self.shards.read().unwrap();
            match shards[shard].as_ref() {
                Some(state) => (state.store.find_all(apex), state.epoch),
                None => return Ok(None),
            }
        };
        if frames.is_empty() {
            return Ok(None);
        }

        let mut names: Vec<String> = Vec::new();
        let mut seen = false;
        {
            let shards = self.shards.read().unwrap();
            let state = shards[shard].as_ref().unwrap();
            let epoch = state.epoch;

            for (offset, len) in frames {
                // Fast path: if the frame is already decoded in cache,
                // reuse it. Otherwise decode ONLY this apex's block
                // instead of materializing every name in the frame.
                if let Some(frame) = self.cache.get(&(epoch, shard, offset)) {
                    self.stats.cache_hits.fetch_add(1, Ordering::Relaxed);
                    for block in frame.iter() {
                        if block.apex == apex {
                            seen = true;
                            names.extend(block.names.iter().cloned());
                        }
                    }
                    continue;
                }
                let apex_key = (epoch, shard, offset, apex.to_string());
                if let Some(cached) = self.apex_cache.get(&apex_key) {
                    self.stats.cache_hits.fetch_add(1, Ordering::Relaxed);
                    if !cached.is_empty() {
                        seen = true;
                        names.extend(cached.iter().cloned());
                    }
                    continue;
                }
                self.stats.cache_misses.fetch_add(1, Ordering::Relaxed);

                let mut buf = vec![0u8; len as usize];
                read_exact_at(&state.seg, &mut buf, offset)?;
                self.stats
                    .bytes_read
                    .fetch_add(len as u64, Ordering::Relaxed);

                match self.codec.decode_apex(&buf, apex)? {
                    Some(block) => {
                        seen = true;
                        self.apex_cache
                            .insert(apex_key, std::sync::Arc::new(block.names.clone()));
                        names.extend(block.names);
                    }
                    None => {
                        // Remember the negative result too: repeated
                        // lookups of an apex absent from this frame
                        // shouldn't re-decode it every time.
                        self.apex_cache
                            .insert(apex_key, std::sync::Arc::new(Vec::new()));
                    }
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

    fn load_frame(
        &self,
        epoch: u64,
        shard: usize,
        offset: u64,
        len: usize,
        state: &ShardState,
    ) -> Result<std::sync::Arc<Vec<NameBlock>>, QueryError> {
        if let Some(frame) = self.cache.get(&(epoch, shard, offset)) {
            self.stats.cache_hits.fetch_add(1, Ordering::Relaxed);
            return Ok(frame);
        }
        self.stats.cache_misses.fetch_add(1, Ordering::Relaxed);

        let mut buf = vec![0u8; len];
        read_exact_at(&state.seg, &mut buf, offset)?;
        self.stats
            .bytes_read
            .fetch_add(len as u64, Ordering::Relaxed);

        let decoded = std::sync::Arc::new(self.codec.decode(&buf)?);
        self.cache.insert((epoch, shard, offset), decoded.clone());
        Ok(decoded)
    }

    pub fn total_index_records(&self) -> usize {
        self.shards
            .read()
            .unwrap()
            .iter()
            .flatten()
            .map(|s| s.store.len())
            .sum()
    }

    /// Distinct apexes currently known (diagnostics only; walks every
    /// frame and is not fast).
    pub fn known_apexes(&self) -> Result<Vec<String>, QueryError> {
        let mut set: std::collections::HashSet<String> = std::collections::HashSet::new();
        let shards = self.shards.read().unwrap();
        for (i, state) in shards.iter().enumerate() {
            let Some(state) = state else { continue };
            let records = state.store.all_offsets();
            let epoch = state.epoch;
            for (offset, len) in records {
                let frame = self.load_frame(epoch, i, offset, len as usize, state)?;
                for b in frame.iter() {
                    set.insert(b.apex.clone());
                }
            }
        }
        Ok(set.into_iter().collect())
    }

    /// Substring search over every stored name. Parallel sweep across
    /// shards; stops early once `cap` hits are found. Results are not
    /// ordered — this is a discovery primitive, not a ranked search.
    pub fn find(&self, needle: &str, cap: usize) -> Result<Vec<String>, QueryError> {
        if needle.is_empty() || needle.len() > 253 {
            return Ok(Vec::new());
        }
        let needle_lower = needle.to_lowercase();
        let shard_count = subscan_index::SHARD_COUNT;

        let found = std::sync::atomic::AtomicUsize::new(0);
        let results = std::sync::Mutex::new(Vec::<String>::new());

        std::thread::scope(|scope| {
            let shard_ids: Vec<usize> = (0..shard_count).collect();
            let workers = shard_count.min(16);
            let chunk_size = shard_count.div_ceil(workers);

            for chunk in shard_ids.chunks(chunk_size) {
                let scope_results = &results;
                let scope_found = &found;
                let scope_needle = &needle_lower;
                let chunk = chunk.to_vec();
                scope.spawn(move || {
                    for shard in chunk {
                        if scope_found.load(Ordering::Relaxed) >= cap {
                            return;
                        }
                        // Re-read under lock: shard may have been reloaded.
                        let frames = {
                            let shards = self.shards.read().unwrap();
                            match shards[shard].as_ref() {
                                Some(state) => state.store.all_offsets(),
                                None => continue,
                            }
                        };
                        let shards = self.shards.read().unwrap();
                        let Some(state) = shards[shard].as_ref() else {
                            continue;
                        };
                        let epoch = state.epoch;
                        for (offset, len) in frames {
                            if scope_found.load(Ordering::Relaxed) >= cap {
                                return;
                            }
                            let Ok(frame) =
                                self.load_frame(epoch, shard, offset, len as usize, state)
                            else {
                                continue;
                            };
                            for block in frame.iter() {
                                for name in &block.names {
                                    if name.to_lowercase().contains(scope_needle) {
                                        let mut guard = scope_results.lock().unwrap();
                                        if guard.len() < cap {
                                            guard.push(format!("{name}.{}", block.apex));
                                            scope_found.fetch_add(1, Ordering::Relaxed);
                                        } else {
                                            return;
                                        }
                                    }
                                }
                            }
                        }
                    }
                });
            }
        });

        let mut out = results.into_inner().unwrap();
        out.truncate(cap);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use subscan_codec::FrontZstd;
    use subscan_index::SegmentWriter;
    use tempfile::TempDir;

    fn codec() -> Box<dyn Codec> {
        Box::new(FrontZstd::new(3))
    }

    #[test]
    fn lookup_and_cache_stats() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("idx");
        {
            let mut w = SegmentWriter::with_frame_target(&path, codec(), 256).unwrap();
            for i in 0..500 {
                w.add("cache.example.com", &format!("h{i}")).unwrap();
            }
            w.flush().unwrap();
        }

        let qi = QueryIndex::open(&path, codec(), 64).unwrap();
        let names = qi.lookup("cache.example.com").unwrap().unwrap();
        assert_eq!(names.len(), 500);

        let [_, _, misses0, ..] = qi.stats.snapshot();
        assert!(misses0 >= 1);

        let _ = qi.lookup("cache.example.com").unwrap();
        let [_, hits1, ..] = qi.stats.snapshot();
        assert!(hits1 >= 1);

        assert!(qi.lookup("absent.example.com").unwrap().is_none());
    }

    #[test]
    fn live_reload_sees_ingest_appends() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("idx");
        let mut writer = SegmentWriter::with_frame_target(&path, codec(), 256).unwrap();
        writer.add("live.example.com", "first").unwrap();
        writer.flush().unwrap();

        let qi = QueryIndex::open(&path, codec(), 64).unwrap();
        assert_eq!(
            qi.lookup("live.example.com").unwrap().unwrap(),
            vec!["first".to_string()]
        );

        writer.add("live.example.com", "second").unwrap();
        writer.add("other.example.net", "x").unwrap();
        writer.flush().unwrap();

        assert_eq!(
            qi.lookup("live.example.com").unwrap().unwrap(),
            vec!["first"]
        );
        assert!(qi.lookup("other.example.net").unwrap().is_none());

        assert!(qi.reload_all() > 0);

        assert_eq!(
            qi.lookup("live.example.com").unwrap().unwrap(),
            vec!["first".to_string(), "second".to_string()]
        );
        assert_eq!(
            qi.lookup("other.example.net").unwrap().unwrap(),
            vec!["x".to_string()]
        );
    }

    #[test]
    fn known_apexes_enumerates_all() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("idx");
        {
            let mut w = SegmentWriter::with_frame_target(&path, codec(), 4096).unwrap();
            w.add("a.example.com", "x").unwrap();
            w.add("b.example.org", "y").unwrap();
            w.flush().unwrap();
        }
        let qi = QueryIndex::open(&path, codec(), 16).unwrap();
        let apexes = qi.known_apexes().unwrap();
        assert_eq!(apexes.len(), 2);
    }

    #[test]
    fn merge_rotation_is_detected_and_serves_fresh_data() {
        use subscan_index::shard_of;

        let dir = TempDir::new().unwrap();
        let path = dir.path().join("idx");
        let mut w = SegmentWriter::with_frame_target(&path, codec(), 256).unwrap();
        for i in 0..150usize {
            w.add("rot.example.com", &format!("r{i}")).unwrap();
            if i % 30 == 0 {
                w.flush().unwrap();
            }
        }
        w.flush().unwrap();

        let qi = QueryIndex::open(&path, codec(), 32).unwrap();
        assert_eq!(qi.lookup("rot.example.com").unwrap().unwrap().len(), 150);

        let shard = shard_of("rot.example.com");
        let stats = w.merge_shard(shard).unwrap();
        assert_eq!(stats.records_after, 1);

        w.add("rot.example.com", "after-merge").unwrap();
        w.flush().unwrap();

        assert!(qi.reload_all() > 0);
        let names = qi.lookup("rot.example.com").unwrap().unwrap();
        assert_eq!(names.len(), 151);
        assert!(names.contains(&"after-merge".to_string()));
        assert!(names.contains(&"r149".to_string()));
    }
}

#[cfg(test)]
mod find_tests {
    use super::*;
    use subscan_codec::FrontZstd;
    use subscan_index::SegmentWriter;
    use tempfile::TempDir;

    fn codec() -> Box<dyn Codec> {
        Box::new(FrontZstd::new(3))
    }

    #[test]
    fn find_matches_across_shards_and_apexes() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("idx");
        {
            let mut w = SegmentWriter::with_frame_target(&path, codec(), 256).unwrap();
            for i in 0..300usize {
                w.add("alpha.example.com", &format!("staging{i}")).unwrap();
                w.add("beta.example.org", &format!("node{i}")).unwrap();
                w.add("gamma.example.net", "staging-db").unwrap();
            }
            w.flush().unwrap();
        }
        let qi = QueryIndex::open(&path, codec(), 64).unwrap();

        let hits = qi.find("staging", 1000).unwrap();
        assert!(
            hits.len() >= 301,
            "expected staging hits across apexes, got {}",
            hits.len()
        );
        assert!(hits.iter().any(|h| h.contains(".gamma.example.net")));

        // cap respected
        let capped = qi.find("node", 10).unwrap();
        assert_eq!(capped.len(), 10);

        // no matches
        assert!(qi.find("zzznotpresent", 100).unwrap().is_empty());

        // case-insensitive
        let ci = qi.find("STAGING-DB", 100).unwrap();
        assert!(!ci.is_empty());
    }
}
