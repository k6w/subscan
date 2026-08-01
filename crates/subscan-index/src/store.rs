use blake3::Hasher;
use memmap2::Mmap;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// idx v3 layout: 32-byte header + 20-byte records.
///
/// * `generation` changes on every full rewrite (merge or idx sort),
///   letting concurrent readers detect that their offsets are stale.
/// * `sorted_count` records at the front are hash-sorted and therefore
///   binary-searchable directly in the memory map; anything after it is
///   an append tail that is scanned linearly (bounded by the writer,
///   which re-sorts once the tail grows past a threshold).
///
/// Records are never heap-loaded: lookups read them straight out of the
/// mapping, so a shard costs ~0 bytes of resident heap regardless of
/// how many apexes it holds.
pub const IDX_MAGIC: [u8; 4] = *b"SIDX";
pub const IDX_VERSION: u8 = 3;
pub const HEADER_SIZE: u64 = 32;
pub const RECORD_SIZE: u64 = 20;

/// Legacy header size for v2 files (no sorted_count word).
const V2_HEADER_SIZE: u64 = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reload {
    UpToDate,
    Appended(usize),
    /// The file was fully rewritten (merge or sort); caller must reopen.
    Rotated,
}

pub fn apex_hash(apex: &str) -> [u8; 8] {
    let hash = Hasher::new().update(apex.as_bytes()).finalize();
    let bytes: &[u8; 32] = hash.as_bytes();
    let mut out = [0u8; 8];
    out.copy_from_slice(&bytes[..8]);
    out
}

/// Write a fresh v3 header (truncating the file to header-only).
pub fn write_idx_header(file: &mut File, generation: u32) -> io::Result<()> {
    write_idx_header_full(file, generation, 0)
}

/// Write a v3 header with an explicit sorted-prefix count.
pub fn write_idx_header_full(
    file: &mut File,
    generation: u32,
    sorted_count: u64,
) -> io::Result<()> {
    use std::io::Write;
    file.seek(SeekFrom::Start(0))?;
    let mut header = [0u8; HEADER_SIZE as usize];
    header[..4].copy_from_slice(&IDX_MAGIC);
    header[4] = IDX_VERSION;
    header[8..12].copy_from_slice(&generation.to_le_bytes());
    header[16..24].copy_from_slice(&sorted_count.to_le_bytes());
    file.write_all(&header)?;
    file.set_len(HEADER_SIZE)?;
    Ok(())
}

/// Memory-mapped index over one shard.
pub struct ShardStore {
    seg_path: PathBuf,
    idx_path: PathBuf,
    map: Option<Mmap>,
    /// File length covered by `map`.
    mapped_len: u64,
    /// Byte offset where records begin (header size of this file's version).
    records_start: u64,
    generation: u32,
    /// Records in `[0, sorted_count)` are hash-sorted.
    sorted_count: u64,
    /// Total records visible in the mapping.
    record_count: u64,
}

impl ShardStore {
    pub fn open(idx_path: impl AsRef<Path>, seg_path: impl AsRef<Path>) -> io::Result<Self> {
        let idx_owned: PathBuf = idx_path.as_ref().to_path_buf();
        let mut store = Self {
            seg_path: seg_path.as_ref().to_path_buf(),
            idx_path: idx_owned,
            map: None,
            mapped_len: 0,
            records_start: HEADER_SIZE,
            generation: 0,
            sorted_count: 0,
            record_count: 0,
        };
        store.remap()?;
        Ok(store)
    }

    /// (Re)read the header and map the whole file.
    fn remap(&mut self) -> io::Result<()> {
        let mut file = File::open(&self.idx_path)?;
        let size = file.metadata()?.len();

        let (generation, records_start, sorted_count) = if size >= HEADER_SIZE {
            let mut header = [0u8; HEADER_SIZE as usize];
            file.read_exact(&mut header)?;
            if header[..4] == IDX_MAGIC && header[4] == IDX_VERSION {
                (
                    u32::from_le_bytes(header[8..12].try_into().unwrap()),
                    HEADER_SIZE,
                    u64::from_le_bytes(header[16..24].try_into().unwrap()),
                )
            } else if header[..4] == IDX_MAGIC && header[4] == 2 {
                // Legacy v2: unsorted, smaller header.
                (
                    u32::from_le_bytes(header[8..12].try_into().unwrap()),
                    V2_HEADER_SIZE,
                    0,
                )
            } else {
                (0, 0, 0) // legacy v1, headerless
            }
        } else if size >= V2_HEADER_SIZE {
            let mut header = [0u8; V2_HEADER_SIZE as usize];
            file.seek(SeekFrom::Start(0))?;
            file.read_exact(&mut header)?;
            if header[..4] == IDX_MAGIC && header[4] == 2 {
                (
                    u32::from_le_bytes(header[8..12].try_into().unwrap()),
                    V2_HEADER_SIZE,
                    0,
                )
            } else {
                (0, 0, 0)
            }
        } else {
            (0, 0, 0)
        };

        if size < records_start {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "idx smaller than its header",
            ));
        }
        let payload = size - records_start;
        if payload % RECORD_SIZE != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "idx payload not a multiple of record size",
            ));
        }
        let record_count = payload / RECORD_SIZE;

        // mmap requires a non-empty region.
        let map = if payload > 0 {
            Some(unsafe { Mmap::map(&file)? })
        } else {
            None
        };

        self.map = map;
        self.mapped_len = size;
        self.records_start = records_start;
        self.generation = generation;
        self.sorted_count = sorted_count.min(record_count);
        self.record_count = record_count;
        Ok(())
    }

    #[inline]
    fn record(&self, i: u64) -> Option<([u8; 8], u64, u32)> {
        let map = self.map.as_ref()?;
        let start = (self.records_start + i * RECORD_SIZE) as usize;
        let bytes = map.get(start..start + RECORD_SIZE as usize)?;
        let mut hash = [0u8; 8];
        hash.copy_from_slice(&bytes[..8]);
        Some((
            hash,
            u64::from_le_bytes(bytes[8..16].try_into().ok()?),
            u32::from_le_bytes(bytes[16..20].try_into().ok()?),
        ))
    }

    #[inline]
    fn hash_at(&self, i: u64) -> Option<[u8; 8]> {
        let map = self.map.as_ref()?;
        let start = (self.records_start + i * RECORD_SIZE) as usize;
        let bytes = map.get(start..start + 8)?;
        let mut hash = [0u8; 8];
        hash.copy_from_slice(bytes);
        Some(hash)
    }

    pub fn generation(&self) -> u32 {
        self.generation
    }

    pub fn sorted_count(&self) -> u64 {
        self.sorted_count
    }

    /// Records appended after the sorted prefix (scanned linearly).
    pub fn unsorted_tail(&self) -> u64 {
        self.record_count - self.sorted_count
    }

    /// Pick up appended records; detect a concurrent full rewrite.
    pub fn reload(&mut self) -> io::Result<Reload> {
        // Stat by PATH, not by a held fd: after a merge/sort the old fd
        // points at the replaced (unlinked) inode and would forever
        // report stale sizes.
        if !self.idx_path.exists() {
            return Ok(Reload::UpToDate);
        }
        let size = fs::metadata(&self.idx_path)?.len();

        let header_changed = if size >= V2_HEADER_SIZE {
            let mut f = File::open(&self.idx_path)?;
            f.seek(SeekFrom::Start(8))?;
            let mut gen_bytes = [0u8; 4];
            f.read_exact(&mut gen_bytes)?;
            u32::from_le_bytes(gen_bytes) != self.generation
        } else {
            false
        };

        if size < self.mapped_len || header_changed {
            return Ok(Reload::Rotated);
        }
        if size == self.mapped_len {
            return Ok(Reload::UpToDate);
        }

        let before = self.record_count;
        self.remap()?;
        Ok(Reload::Appended(
            self.record_count.saturating_sub(before) as usize
        ))
    }

    pub fn seg_path(&self) -> &Path {
        &self.seg_path
    }

    pub fn len(&self) -> usize {
        self.record_count as usize
    }

    pub fn is_empty(&self) -> bool {
        self.record_count == 0
    }

    /// All frame locations for this apex. Binary-searches the sorted
    /// prefix in the mapping, then scans the append tail.
    pub fn find_all(&self, apex: &str) -> Vec<(u64, u32)> {
        let h = apex_hash(apex);
        let mut out = Vec::new();

        // Binary search over the hash-sorted prefix, straight out of the
        // memory map — no heap-resident record array.
        if self.sorted_count > 0 {
            let (mut lo, mut hi) = (0u64, self.sorted_count);
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                match self.hash_at(mid) {
                    Some(mid_hash) if mid_hash < h => lo = mid + 1,
                    Some(_) => hi = mid,
                    None => break,
                }
            }
            let mut i = lo;
            while i < self.sorted_count {
                match self.record(i) {
                    Some((hash, offset, len)) if hash == h => {
                        out.push((offset, len));
                        i += 1;
                    }
                    _ => break,
                }
            }
        }

        for i in self.sorted_count..self.record_count {
            if let Some((hash, offset, len)) = self.record(i)
                && hash == h
            {
                out.push((offset, len));
            }
        }
        out
    }

    /// Every frame location in this shard, in file order.
    pub fn all_offsets(&self) -> Vec<(u64, u32)> {
        let mut out = Vec::with_capacity(self.record_count as usize);
        for i in 0..self.record_count {
            if let Some((_, offset, len)) = self.record(i) {
                out.push((offset, len));
            }
        }
        out
    }

    /// Read every record (hash included), used by idx sorting/merging.
    pub fn all_records(&self) -> Vec<([u8; 8], u64, u32)> {
        let mut out = Vec::with_capacity(self.record_count as usize);
        for i in 0..self.record_count {
            if let Some(r) = self.record(i) {
                out.push(r);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SegmentWriter;
    use std::fs::OpenOptions;
    use subscan_codec::FrontZstd;
    use tempfile::TempDir;

    struct Fixture {
        _dir: TempDir,
        writer: SegmentWriter,
        dir: std::path::PathBuf,
    }

    fn fixture() -> Fixture {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("idx");
        let writer =
            SegmentWriter::with_frame_target(&path, Box::new(FrontZstd::new(1)), 256).unwrap();
        Fixture {
            _dir: dir,
            writer,
            dir: path,
        }
    }

    fn shard_paths(dir: &Path, shard: usize) -> (PathBuf, PathBuf) {
        (
            dir.join(format!("shard-{shard:02x}.idx")),
            dir.join(format!("shard-{shard:02x}.seg")),
        )
    }

    #[test]
    fn reload_picks_up_new_records() {
        let mut fx = fixture();
        let shard = crate::shard_of("reload.example.com");
        let (idx, seg) = shard_paths(&fx.dir, shard);

        fx.writer.add("reload.example.com", "first").unwrap();
        fx.writer.flush().unwrap();

        let mut store = ShardStore::open(&idx, &seg).unwrap();
        assert_eq!(store.find_all("reload.example.com").len(), 1);

        fx.writer.add("reload.example.com", "second").unwrap();
        fx.writer.flush().unwrap();

        assert_eq!(store.reload().unwrap(), Reload::Appended(1));
        assert!(store.find_all("reload.example.com").len() >= 2);

        assert_eq!(store.reload().unwrap(), Reload::UpToDate);
    }

    #[test]
    fn reload_detects_generation_rotation() {
        let tmp = TempDir::new().unwrap();
        let idx = tmp.path().join("g.idx");
        let seg = tmp.path().join("g.seg");

        let mut f = File::create(&idx).unwrap();
        write_idx_header(&mut f, 7).unwrap();
        std::fs::write(&seg, b"").unwrap();

        let mut store = ShardStore::open(&idx, &seg).unwrap();
        assert_eq!(store.generation(), 7);

        // Simulate a merge rewriting the file under a new generation.
        let mut f = OpenOptions::new().write(true).open(&idx).unwrap();
        f.seek(SeekFrom::Start(8)).unwrap();
        use std::io::Write as _;
        f.write_all(&42u32.to_le_bytes()).unwrap();
        drop(f);

        assert_eq!(store.reload().unwrap(), Reload::Rotated);

        let reopened = ShardStore::open(&idx, &seg).unwrap();
        assert_eq!(reopened.generation(), 42);
    }

    #[test]
    fn sorted_prefix_is_binary_searchable_from_the_map() {
        let tmp = TempDir::new().unwrap();
        let idx = tmp.path().join("s.idx");
        let seg = tmp.path().join("s.seg");
        std::fs::write(&seg, b"").unwrap();

        // Hand-build a sorted idx of many records.
        let mut apexes: Vec<String> = (0..2000).map(|i| format!("ap{i}.example.com")).collect();
        apexes.sort();
        let mut records: Vec<([u8; 8], u64, u32)> = apexes
            .iter()
            .enumerate()
            .map(|(i, a)| (apex_hash(a), i as u64 * 10, 10u32))
            .collect();
        records.sort_by_key(|r| r.0);

        let mut f = File::create(&idx).unwrap();
        write_idx_header_full(&mut f, 1, records.len() as u64).unwrap();
        use std::io::Write as _;
        let mut f = OpenOptions::new().append(true).open(&idx).unwrap();
        for (h, off, len) in &records {
            f.write_all(h).unwrap();
            f.write_all(&off.to_le_bytes()).unwrap();
            f.write_all(&len.to_le_bytes()).unwrap();
        }
        drop(f);

        let store = ShardStore::open(&idx, &seg).unwrap();
        assert_eq!(store.len(), 2000);
        assert_eq!(store.sorted_count(), 2000);
        assert_eq!(store.unsorted_tail(), 0);
        for a in &apexes {
            assert_eq!(store.find_all(a).len(), 1, "missing {a}");
        }
        assert!(store.find_all("never-inserted.example.com").is_empty());
    }

    #[test]
    fn legacy_v2_files_still_load() {
        let tmp = TempDir::new().unwrap();
        let idx = tmp.path().join("legacy.idx");
        let seg = tmp.path().join("legacy.seg");

        let mut buf = Vec::new();
        let mut header = [0u8; V2_HEADER_SIZE as usize];
        header[..4].copy_from_slice(&IDX_MAGIC);
        header[4] = 2;
        header[8..12].copy_from_slice(&9u32.to_le_bytes());
        buf.extend_from_slice(&header);
        buf.extend_from_slice(&apex_hash("x.com"));
        buf.extend_from_slice(&0u64.to_le_bytes());
        buf.extend_from_slice(&5u32.to_le_bytes());
        std::fs::write(&idx, buf).unwrap();
        std::fs::write(&seg, b"12345").unwrap();

        let store = ShardStore::open(&idx, &seg).unwrap();
        assert_eq!(store.generation(), 9);
        assert_eq!(store.sorted_count(), 0, "v2 has no sorted prefix");
        assert_eq!(store.find_all("x.com").len(), 1);
    }

    #[test]
    fn shrinking_idx_is_reported_as_rotation() {
        let tmp = TempDir::new().unwrap();
        let idx = tmp.path().join("x.idx");
        let seg = tmp.path().join("x.seg");
        let mut f = File::create(&idx).unwrap();
        write_idx_header(&mut f, 3).unwrap();
        drop(f);
        std::fs::write(&seg, b"").unwrap();
        let mut store = ShardStore::open(&idx, &seg).unwrap();
        assert_eq!(store.generation(), 3);
        let mut f = OpenOptions::new().write(true).open(&idx).unwrap();
        write_idx_header(&mut f, 4).unwrap();
        drop(f);
        assert!(matches!(store.reload(), Ok(Reload::Rotated)));
    }

    #[test]
    fn empty_idx_rejected_when_misaligned() {
        let tmp = TempDir::new().unwrap();
        let idx = tmp.path().join("short.idx");
        let seg = tmp.path().join("s.seg");
        std::fs::write(&idx, b"abc").unwrap();
        std::fs::write(&seg, b"").unwrap();
        assert!(ShardStore::open(&idx, &seg).is_err());
    }
}
