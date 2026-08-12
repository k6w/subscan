use crate::{Ingestor, write_progress_line};

/// xReverseLabs Open Data — daily CT log domain extract files.
/// Free account required (x.com/xreverselabs).
///
/// Flags:
///   --input FILE     Path to downloaded extract file (one subdomain per line)
///
/// If --input is not provided, prints instructions for manual download.
pub fn run(ingestor: &Ingestor, opts: &crate::Options) -> Result<(), String> {
    if let Some(path) = opts.flags.get("input") {
        let content =
            std::fs::read_to_string(path).map_err(|e| format!("failed to read {path}: {e}"))?;

        let mut count = 0usize;
        for line in content.lines() {
            let name = line.trim();
            if !name.is_empty() && !name.starts_with('#') {
                ingestor.ingest(name);
                count += 1;
            }
        }

        write_progress_line(format!("xReverseLabs: ingested {count} names from {path}"));
    } else {
        write_progress_line("xReverseLabs: no --input provided");
        write_progress_line("  Download daily extracts from: https://x.com/xreverselabs");
        write_progress_line("  Format: one subdomain per line");
        write_progress_line(
            "  Then run: subscan-cli backfill xreverselabs --input /path/to/extract.txt",
        );
    }

    Ok(())
}
