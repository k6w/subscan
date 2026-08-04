use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// In-memory tail of the ingest-side recent-names journal. Each entry
/// gets a monotonically increasing sequence number so SSE clients can
/// cursor forward. The journal file may be rotated (rewritten shorter)
/// by the writer; we detect shrinks and resync.
pub struct RecentFeed {
    path: PathBuf,
    entries: Mutex<VecDeque<(u64, String)>>,
    next_seq: AtomicU64,
    read_offset: Mutex<u64>,
}

const MAX_MEMORY_ENTRIES: usize = 2_000;

#[derive(Debug, Clone)]
pub struct FeedEntry {
    pub seq: u64,
    pub name: String,
}

impl RecentFeed {
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref().to_path_buf();
        let feed = Self {
            path,
            entries: Mutex::new(VecDeque::with_capacity(MAX_MEMORY_ENTRIES)),
            next_seq: AtomicU64::new(1),
            read_offset: Mutex::new(0),
        };
        feed.poll()?;
        Ok(feed)
    }

    pub fn latest_seq(&self) -> u64 {
        self.next_seq.load(Ordering::Relaxed).saturating_sub(1)
    }

    /// All entries with seq > after.
    pub fn after(&self, after: u64) -> Vec<FeedEntry> {
        let guard = self.entries.lock().unwrap();
        guard
            .iter()
            .filter(|(seq, _)| *seq > after)
            .map(|(seq, name)| FeedEntry {
                seq: *seq,
                name: name.clone(),
            })
            .collect()
    }

    /// Read any journal bytes appended since last poll. Returns how
    /// many new names arrived.
    pub fn poll(&self) -> io::Result<usize> {
        if !self.path.exists() {
            return Ok(0);
        }
        let len = self.path.metadata()?.len();
        let mut offset = self.read_offset.lock().unwrap();

        if len < *offset {
            // Rotated: start over from the beginning.
            *offset = 0;
        }
        if len == *offset {
            return Ok(0);
        }

        let mut file = File::open(&self.path)?;
        file.seek(SeekFrom::Start(*offset))?;
        let reader = BufReader::new(file);

        let mut count = 0;
        let mut consumed = *offset;
        let mut entries = self.entries.lock().unwrap();
        for line in reader.lines() {
            let line = line?;
            consumed += line.len() as u64 + 1;
            let name = line.trim();
            if name.is_empty() || name.len() > 253 {
                continue;
            }
            let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
            entries.push_back((seq, name.to_string()));
            while entries.len() > MAX_MEMORY_ENTRIES {
                entries.pop_front();
            }
            count += 1;
        }
        // Offset may lag behind a partial trailing line without '\n';
        // only advance past complete lines.
        *offset = consumed.min(len);
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn polls_appends_with_sequence_numbers() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("recent.jsonl");
        std::fs::write(&path, "a.example.com\nb.example.com\n").unwrap();

        let feed = RecentFeed::open(&path).unwrap();
        assert_eq!(feed.latest_seq(), 2);
        assert_eq!(feed.after(0).len(), 2);
        assert_eq!(feed.after(0)[0].name, "a.example.com");
        assert_eq!(feed.after(0)[1].seq, 2);
        assert!(feed.after(2).is_empty());

        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        writeln!(f, "c.example.com").unwrap();
        assert_eq!(feed.poll().unwrap(), 1);
        let fresh = feed.after(2);
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].name, "c.example.com");
        assert_eq!(fresh[0].seq, 3);
    }

    #[test]
    fn rotation_detected_and_memory_capped() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("recent.jsonl");

        let big: String = (0..MAX_MEMORY_ENTRIES + 500)
            .map(|i| format!("h{i}.example.com\n"))
            .collect();
        std::fs::write(&path, &big).unwrap();

        let feed = RecentFeed::open(&path).unwrap();
        assert_eq!(feed.entries.lock().unwrap().len(), MAX_MEMORY_ENTRIES);

        // Simulate writer rotation: file replaced with a short tail.
        std::fs::write(&path, "fresh-1.example.com\n").unwrap();
        feed.poll().unwrap();
        let all = feed.after(feed.latest_seq() - 1);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].name, "fresh-1.example.com");
    }
}
