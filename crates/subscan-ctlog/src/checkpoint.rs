//! Checkpoint (C2SP tlog-checkpoint) text format parsing.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkpoint {
    pub origin: String,
    pub size: u64,
    /// Lowercase hex Merkle Tree Hash from the checkpoint body.
    pub hash_hex: String,
}

#[derive(Debug, thiserror::Error)]
#[error("invalid checkpoint: {0}")]
pub struct CheckpointError(&'static str);

/// Parse the checkpoint body: origin line, `SIZE HASH` line, blank
/// line, then note signatures which we do not verify at this layer.
pub fn parse_checkpoint(body: &str) -> Result<Checkpoint, CheckpointError> {
    let mut lines = body.lines();

    let origin = lines
        .next()
        .ok_or(CheckpointError("empty"))?
        .trim()
        .to_string();
    if origin.is_empty() {
        return Err(CheckpointError("missing origin"));
    }

    let tree_line = lines.next().ok_or(CheckpointError("missing tree line"))?;
    let mut parts = tree_line.split_whitespace();
    let size = parts
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .ok_or(CheckpointError("bad size"))?;
    let hash_hex = parts
        .next()
        .ok_or(CheckpointError("missing hash"))?
        .to_lowercase();

    Ok(Checkpoint {
        origin,
        size,
        hash_hex,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "rome.ct.example.com/2024h1\n704930747 b1a6b8c403f6e05f28d04440dc0ebd1d312ef17c5462ce721b4a0bc9dbecd19e\n— rome.ct.example.com/2024h1 CkLSmBDz14GvE0aLOAvvEl1pzTTIsdFQAAAAAAAAAPiYAAAAAQA+\ngarbage extra line\n";

    #[test]
    fn parses_checkpoint_with_signatures() {
        let cp = parse_checkpoint(SAMPLE).unwrap();
        assert_eq!(cp.origin, "rome.ct.example.com/2024h1");
        assert_eq!(cp.size, 704930747);
        assert_eq!(
            cp.hash_hex,
            "b1a6b8c403f6e05f28d04440dc0ebd1d312ef17c5462ce721b4a0bc9dbecd19e"
        );
    }

    #[test]
    fn rejects_empty_and_malformed() {
        assert!(parse_checkpoint("").is_err());
        assert!(parse_checkpoint("origin-only\n").is_err());
        assert!(parse_checkpoint("origin\nnotanumber hash\n").is_err());
    }
}
