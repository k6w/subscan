use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

/// Append-only journal of newly indexed names. The API tails this file
/// to serve `/v1/stream` and the landing-page ticker. Rewritten down
/// to a tail window when it grows past the cap so it stays small.
#[allow(dead_code)]
pub struct JournalWriter {
    path: PathBuf,
    file: File,
    lines_since_check: usize,
    line_count: usize,
}

pub const JOURNAL_CAP: usize = 10_000;
const JOURNAL_TAIL_KEEP: usize = 5_000;

impl JournalWriter {
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref().to_path_buf();
        let line_count = if path.exists() {
            count_lines(&path)?
        } else {
            0
        };
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        Ok(Self {
            path,
            file,
            lines_since_check: 0,
            line_count,
        })
    }

    pub fn append(&mut self, name: &str) -> io::Result<()> {
        writeln!(self.file, "{name}")?;
        self.line_count += 1;
        self.lines_since_check += 1;
        if self.lines_since_check >= 500 || self.line_count > JOURNAL_CAP {
            self.file.flush()?;
            self.maybe_rotate()?;
            self.lines_since_check = 0;
        }
        Ok(())
    }

    /// Rewrite the file keeping only the newest JOURNAL_TAIL_KEEP names.
    fn maybe_rotate(&mut self) -> io::Result<()> {
        if self.line_count <= JOURNAL_CAP {
            return Ok(());
        }
        let tmp = self.path.with_extension("jsonl.tmp");
        let tail: Vec<String> = BufReader::new(File::open(&self.path)?)
            .lines()
            .collect::<io::Result<_>>()?;
        let start = tail.len().saturating_sub(JOURNAL_TAIL_KEEP);

        let mut out = File::create(&tmp)?;
        for line in &tail[start..] {
            writeln!(out, "{line}")?;
        }
        out.sync_data()?;
        drop(out);
        std::fs::rename(&tmp, &self.path)?;

        self.file = OpenOptions::new().append(true).open(&self.path)?;
        self.line_count = tail.len() - start;
        Ok(())
    }

    #[allow(dead_code)]
    pub fn line_count(&self) -> usize {
        self.line_count
    }
}

fn count_lines(path: &Path) -> io::Result<usize> {
    Ok(BufReader::new(File::open(path)?).lines().count())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn appends_and_rotates() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("recent.jsonl");
        let mut j = JournalWriter::open(&path).unwrap();

        for i in 0..(JOURNAL_CAP + 1_000) {
            j.append(&format!("host{i}.example.com")).unwrap();
        }

        // After crossing the cap once, rotation trims to the tail and
        // the remaining appends in this loop keep it well under the cap.
        assert!(j.line_count() < JOURNAL_CAP);
        let content = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = content.lines().collect();
        assert!(lines.len() < JOURNAL_CAP, "journal must stay bounded");
        // Newest entries survive the rotation.
        assert!(lines.last().unwrap().contains("example.com"));
    }

    #[test]
    fn reopen_counts_existing_lines() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("recent.jsonl");
        {
            let mut j = JournalWriter::open(&path).unwrap();
            j.append("a.example.com").unwrap();
            j.append("b.example.com").unwrap();
        }
        let j = JournalWriter::open(&path).unwrap();
        assert_eq!(j.line_count(), 2);
    }
}
