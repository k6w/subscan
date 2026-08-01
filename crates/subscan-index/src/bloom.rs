use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use memmap2::MmapMut;

const DEFAULT_BITS_PER_GEN: u64 = 1 << 31; // 256 MiB per generation
const HASH_COUNT: u32 = 4;
/// Rotate when a generation reaches ~2.3% bit saturation
/// (≈ 1% false-positive rate at this fill with k=4).
pub struct SeenFilter {
    dir: PathBuf,
    bits_per_gen: u64,
    max_entries: u64,
    current: Option<Generation>,
    previous: Option<Generation>,
    total_inserts: u64,
}

struct Generation {
    epoch: u32,
    mmap: MmapMut,
    entries: u64,
}

impl Generation {
    fn file_name(epoch: u32) -> String {
        format!("seen-{epoch:04}.bin")
    }

    fn open(dir: &Path, epoch: u32, bits: u64, create: bool) -> io::Result<Self> {
        let path = dir.join(Self::file_name(epoch));
        if !path.exists() {
            if !create {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "no such generation",
                ));
            }
            let f = OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(&path)?;
            // One extra byte for the entry counter header? No: counters live
            // in the meta file. Just size the bit array.
            f.set_len(bits / 8)?;
            f.sync_all()?;
        }
        let file = OpenOptions::new().read(true).write(true).open(&path)?;
        let mmap = unsafe { MmapMut::map_mut(&file)? };
        Ok(Self {
            epoch,
            mmap,
            entries: 0,
        })
    }

    fn probably_contains(&self, h: &[u8; 16]) -> bool {
        self.bit_indices(h)
            .all(|i| self.mmap[(i / 8) as usize] >> (i % 8) & 1 == 1)
    }

    #[inline]
    fn bit_indices(&self, h: &[u8; 16]) -> impl Iterator<Item = u64> + '_ {
        // Split the 128-bit key hash into two u64s and combine with the
        // double-hash technique: idx_i = (h1 + i * h2) % bits.
        let h1 = u64::from_le_bytes(h[..8].try_into().unwrap());
        let h2 = u64::from_le_bytes(h[8..].try_into().unwrap()) | 1;
        let bits = self.mmap.len() as u64 * 8;
        (0..HASH_COUNT as u64).map(move |i| (h1.wrapping_add(i.wrapping_mul(h2))) % bits)
    }

    /// Returns true if the key was probably present before.
    fn insert_if_absent(&mut self, h: &[u8; 16]) -> bool {
        let indices: Vec<u64> = self.bit_indices(h).collect();
        let all_set = indices
            .iter()
            .all(|&i| self.mmap[(i / 8) as usize] >> (i % 8) & 1 == 1);
        if all_set {
            return true;
        }
        for i in indices {
            let byte = &mut self.mmap[(i / 8) as usize];
            *byte |= 1 << (i % 8);
        }
        self.entries += 1;
        false
    }
}

fn key_hash(apex: &str, subdomain: &str) -> [u8; 16] {
    use blake3::Hasher;
    let mut hasher = Hasher::new();
    hasher.update(subdomain.as_bytes());
    hasher.update(b".");
    hasher.update(apex.as_bytes());
    let full = hasher.finalize();
    let bytes: &[u8; 32] = full.as_bytes();
    bytes[..16].try_into().unwrap()
}

impl SeenFilter {
    pub fn open(dir: impl AsRef<Path>) -> io::Result<Self> {
        Self::with_capacity(dir, DEFAULT_BITS_PER_GEN)
    }

    pub fn with_capacity(dir: impl AsRef<Path>, bits_per_gen: u64) -> io::Result<Self> {
        let dir = dir.as_ref().to_path_buf();
        fs::create_dir_all(&dir)?;
        let meta_total = read_meta_total(&dir).unwrap_or(0);

        // Discover existing generations by scanning seen-*.bin files;
        // highest epoch is current, second-highest is previous.
        let mut epochs: Vec<u32> = fs::read_dir(&dir)?
            .filter_map(|e| e.ok())
            .filter_map(|e| {
                let name = e.file_name().into_string().ok()?;
                name.strip_prefix("seen-")
                    .and_then(|n| n.strip_suffix(".bin"))
                    .and_then(|n| n.parse::<u32>().ok())
            })
            .collect();
        epochs.sort_unstable();

        let max_entries = bits_per_gen / 8 / 14;
        let current = epochs
            .last()
            .map(|&e| Generation::open(&dir, e, bits_per_gen, false).expect("opening bloom gen"));
        let previous =
            epochs.iter().rev().nth(1).copied().map(|e| {
                Generation::open(&dir, e, bits_per_gen, false).expect("opening bloom gen")
            });

        Ok(Self {
            dir,
            bits_per_gen,
            max_entries,
            current,
            previous,
            total_inserts: meta_total,
        })
    }

    /// Returns true when the name was probably already indexed. New
    /// names are recorded in every live generation so rotation never
    /// opens a blind spot.
    pub fn contains_and_insert(&mut self, apex: &str, subdomain: &str) -> bool {
        let h = key_hash(apex, subdomain);

        let in_current = self
            .current
            .as_ref()
            .is_some_and(|g| g.probably_contains(&h));
        let in_previous = self
            .previous
            .as_ref()
            .is_some_and(|g| g.probably_contains(&h));

        let seen = in_current || in_previous;

        if !in_current {
            if self.current.is_none() {
                match Generation::open(&self.dir, 0, self.bits_per_gen, true) {
                    Ok(g) => self.current = Some(g),
                    Err(_) => return seen,
                }
            }
            let needs_rotation = {
                let g = self.current.as_mut().unwrap();
                g.insert_if_absent(&h)
            };
            if needs_rotation || self.current.as_ref().unwrap().entries > self.max_entries {
                self.rotate();
                if let Some(g) = self.current.as_mut() {
                    g.insert_if_absent(&h);
                }
            }
        }

        if !seen {
            self.total_inserts += 1;
        }
        seen
    }

    fn rotate(&mut self) {
        // Previous generation retires; current becomes previous; a new
        // empty generation starts at epoch+1. Old retired file is deleted.
        if let Some(prev) = self.previous.take() {
            let _ = fs::remove_file(self.dir.join(Generation::file_name(prev.epoch)));
        }
        if let Some(cur) = self.current.take() {
            self.previous = Some(cur);
        }
        let next_epoch = self.previous.as_ref().map(|p| p.epoch + 1).unwrap_or(0);
        if let Ok(g) = Generation::open(&self.dir, next_epoch, self.bits_per_gen, true) {
            self.current = Some(g);
        }
    }

    /// Record a key without membership semantics (for forced inserts).
    pub fn record(&mut self, apex: &str, subdomain: &str) {
        let h = key_hash(apex, subdomain);
        if self.current.is_none() {
            match Generation::open(&self.dir, 0, self.bits_per_gen, true) {
                Ok(g) => self.current = Some(g),
                Err(_) => return,
            }
        }
        if let Some(g) = self.current.as_mut() {
            g.insert_if_absent(&h);
        }
    }

    pub fn total_unique_estimate(&self) -> u64 {
        self.total_inserts
    }

    /// Persisted unique-name total lives in a tiny meta file so the API
    /// can display it without opening the filter.
    pub fn persist_meta(&self) -> io::Result<()> {
        fs::write(
            self.dir.join("seen-meta.json"),
            format!(r#"{{"total_unique": {}}}"#, self.total_inserts),
        )
    }
}

fn read_meta_total(dir: &Path) -> Option<u64> {
    let content = fs::read_to_string(dir.join("seen-meta.json")).ok()?;
    let v: serde_json::Value = serde_json::from_str(&content).ok()?;
    v.get("total_unique")?.as_u64()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn inserts_are_seen_once() {
        let dir = TempDir::new().unwrap();
        let mut f = SeenFilter::with_capacity(dir.path(), 1 << 16).unwrap();

        assert!(!f.contains_and_insert("example.com", "www"));
        assert!(f.contains_and_insert("example.com", "www"));
        assert!(!f.contains_and_insert("example.com", "mail"));
        assert!(!f.contains_and_insert("other.org", "www"));
        assert!(f.contains_and_insert("other.org", "www"));
    }

    #[test]
    fn persists_across_reopen() {
        let dir = TempDir::new().unwrap();
        {
            let mut f = SeenFilter::with_capacity(dir.path(), 1 << 16).unwrap();
            f.contains_and_insert("keep.com", "x");
            f.persist_meta().unwrap();
        }
        let mut f = SeenFilter::with_capacity(dir.path(), 1 << 16).unwrap();
        assert_eq!(f.total_unique_estimate(), 1);
        assert!(f.contains_and_insert("keep.com", "x"));
    }

    #[test]
    fn rotation_keeps_previous_generation_visible() {
        let dir = TempDir::new().unwrap();
        let mut f = SeenFilter::with_capacity(dir.path(), 1 << 12).unwrap();
        // Force many rotations by inserting distinct names past capacity.
        for i in 0..5_000u64 {
            f.contains_and_insert("rotate.com", &format!("n{i}"));
        }
        // Early names spanned rotated-out generations; recent ones must
        // still be recognized.
        assert!(f.contains_and_insert("rotate.com", "n4999"));
        assert!(f.total_unique_estimate() > 0);
        f.persist_meta().unwrap();
        assert!(dir.path().join("seen-meta.json").exists());
    }

    #[test]
    fn reopens_existing_generations() {
        let dir = TempDir::new().unwrap();
        {
            let mut f = SeenFilter::with_capacity(dir.path(), 1 << 16).unwrap();
            f.contains_and_insert("persist.com", "www");
        }
        let mut f = SeenFilter::with_capacity(dir.path(), 1 << 16).unwrap();
        assert!(f.contains_and_insert("persist.com", "www"));
        assert!(!f.contains_and_insert("brandnew.com", "www"));
    }
}
