//! RFC 6962 read-path parsing: get-sth and get-entries responses,
//! MerkleTreeLeaf decoding down to cert / TBS-certificate DER.

use base64::Engine;
use serde::Deserialize;

#[derive(Debug, thiserror::Error)]
pub enum Rfc6962Error {
    #[error("json decode failed: {0}")]
    Json(#[from] serde_json::Error),
    #[error("base64 decode failed")]
    Base64,
    #[error("truncated or corrupt leaf structure: {0}")]
    Corrupt(&'static str),
    #[error("unsupported leaf version {0}")]
    Version(u8),
    #[error("unsupported leaf type {0}")]
    LeafType(u8),
}

#[derive(Debug, Deserialize)]
pub struct SthResponse {
    pub tree_size: u64,
    pub timestamp: u64,
    #[serde(rename = "sha256_root_hash")]
    pub sha256_root_hash: String,
}

#[derive(Debug, Deserialize)]
struct RawEntries {
    #[serde(default)]
    entries: Vec<RawEntry>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct RawEntry {
    leaf_input: String,
    #[serde(default)]
    extra_data: String,
}

/// One decoded log entry: the DER bytes to scan for names (full cert
/// for x509 entries, TBSCertificate for precert entries).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogEntryDer {
    Certificate(Vec<u8>),
    PrecertTbs {
        tbs: Vec<u8>,
        issuer_key_hash: [u8; 32],
    },
}

fn b64_decode(s: &str) -> Result<Vec<u8>, Rfc6962Error> {
    base64::engine::general_purpose::STANDARD
        .decode(s)
        .map_err(|_| Rfc6962Error::Base64)
}

struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn u8(&mut self) -> Result<u8, Rfc6962Error> {
        let b = *self
            .data
            .get(self.pos)
            .ok_or(Rfc6962Error::Corrupt("eof"))?;
        self.pos += 1;
        Ok(b)
    }

    fn u24(&mut self) -> Result<usize, Rfc6962Error> {
        let b = self
            .data
            .get(self.pos..self.pos + 3)
            .ok_or(Rfc6962Error::Corrupt("eof len"))?;
        self.pos += 3;
        Ok((usize::from(b[0]) << 16) | (usize::from(b[1]) << 8) | usize::from(b[2]))
    }

    fn u16(&mut self) -> Result<usize, Rfc6962Error> {
        let b = self
            .data
            .get(self.pos..self.pos + 2)
            .ok_or(Rfc6962Error::Corrupt("eof ext len"))?;
        self.pos += 2;
        Ok((usize::from(b[0]) << 8) | usize::from(b[1]))
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], Rfc6962Error> {
        let s = self
            .data
            .get(self.pos..self.pos + n)
            .ok_or(Rfc6962Error::Corrupt("eof take"))?;
        self.pos += n;
        Ok(s)
    }
}

/// Parse a `MerkleTreeLeaf` (the raw `leaf_input` from get-entries)
/// into its certificate payload. Strictly consumes the full structure
/// including the extensions field; trailing or missing bytes are an
/// error so we notice protocol drift instead of silently misparsing.
pub fn parse_leaf(leaf_input: &[u8]) -> Result<LogEntryDer, Rfc6962Error> {
    let mut c = Cursor {
        data: leaf_input,
        pos: 0,
    };
    let version = c.u8()?;
    if version != 0 {
        return Err(Rfc6962Error::Version(version));
    }
    let leaf_type = c.u8()?;
    if leaf_type != 0 {
        return Err(Rfc6962Error::LeafType(leaf_type));
    }
    c.take(8)?; // timestamp
    let sct_version = c.u8()?;
    if sct_version != 0 {
        return Err(Rfc6962Error::Version(sct_version));
    }

    let der = match c.u8()? {
        0 => {
            let len = c.u24()?;
            LogEntryDer::Certificate(c.take(len)?.to_vec())
        }
        1 => {
            let issuer_key_hash: [u8; 32] = c.take(32)?.try_into().expect("fixed 32-byte slice");
            let len = c.u24()?;
            LogEntryDer::PrecertTbs {
                tbs: c.take(len)?.to_vec(),
                issuer_key_hash,
            }
        }
        other => {
            return Err(Rfc6962Error::Corrupt(if other > 1 {
                "bad entry_type"
            } else {
                "unreachable"
            }));
        }
    };

    let ext_len = c.u16()?;
    c.take(ext_len)?;

    if c.pos != leaf_input.len() {
        return Err(Rfc6962Error::Corrupt("trailing bytes"));
    }

    Ok(der)
}

/// Strict variant: rejects trailing bytes after the leaf structure.
pub fn parse_leaf_strict(leaf_input: &[u8]) -> Result<LogEntryDer, Rfc6962Error> {
    let der = parse_leaf(leaf_input)?;
    // Re-derive consumed length by re-parsing cursor state.
    let consumed = consumed_len(leaf_input)?;
    if leaf_input.len() != consumed {
        return Err(Rfc6962Error::Corrupt("trailing bytes"));
    }
    Ok(der)
}

fn consumed_len(leaf_input: &[u8]) -> Result<usize, Rfc6962Error> {
    let mut c = Cursor {
        data: leaf_input,
        pos: 0,
    };
    let version = c.u8()?;
    if version != 0 {
        return Err(Rfc6962Error::Version(version));
    }
    let _ = c.u8()?;
    c.take(8)?;
    let entry_type = c.u8()?;
    match entry_type {
        0 => {
            let len = c.u24()?;
            c.take(len)?;
        }
        1 => {
            c.take(32)?;
            let len = c.u24()?;
            c.take(len)?;
        }
        other => {
            return Err(Rfc6962Error::Corrupt(if other > 1 {
                "bad entry_type"
            } else {
                "unreachable"
            }));
        }
    }
    c.take(2)?; // extensions vector length
    Ok(c.pos)
}

/// Parse a full get-entries response body into per-entry DER payloads.
pub fn parse_get_entries(
    body: &str,
) -> Result<Vec<Result<LogEntryDer, Rfc6962Error>>, Rfc6962Error> {
    let raw: RawEntries = serde_json::from_str(body)?;
    Ok(raw
        .entries
        .into_iter()
        .map(|e| b64_decode(&e.leaf_input).and_then(|leaf| parse_leaf(&leaf)))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_leaf(entry_type: u8, signed_entry: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.push(0u8);
        out.push(0u8);
        out.extend_from_slice(&1700000000000u64.to_be_bytes());
        out.push(0u8);
        out.push(entry_type);
        if entry_type == 1 {
            out.extend_from_slice(&[7u8; 32]);
        }
        out.extend_from_slice(&(signed_entry.len() as u32).to_be_bytes()[1..]);
        out.extend_from_slice(signed_entry);
        out.extend_from_slice(&0u16.to_be_bytes());
        out
    }

    const SAMPLE_DER: &[u8] = &[0x30, 0x82, 0x01, 0x00];

    #[test]
    fn parses_x509_leaf() {
        let leaf = build_leaf(0, SAMPLE_DER);
        match parse_leaf(&leaf).unwrap() {
            LogEntryDer::Certificate(cert) => assert_eq!(cert, SAMPLE_DER),
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn parses_precert_leaf() {
        let leaf = build_leaf(1, SAMPLE_DER);
        match parse_leaf(&leaf).unwrap() {
            LogEntryDer::PrecertTbs {
                tbs,
                issuer_key_hash,
            } => {
                assert_eq!(tbs, SAMPLE_DER);
                assert_eq!(issuer_key_hash, [7u8; 32]);
            }
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn rejects_bad_version_and_type() {
        let mut bad = build_leaf(0, SAMPLE_DER);
        bad[0] = 1;
        assert!(matches!(parse_leaf(&bad), Err(Rfc6962Error::Version(1))));

        let mut bad = build_leaf(0, SAMPLE_DER);
        bad[1] = 1;
        assert!(matches!(parse_leaf(&bad), Err(Rfc6962Error::LeafType(1))));
    }

    #[test]
    fn rejects_truncation() {
        let leaf = build_leaf(0, SAMPLE_DER);
        for cut in 0..leaf.len() {
            assert!(parse_leaf(&leaf[..cut]).is_err());
        }
    }

    #[test]
    fn parses_get_entries_json() {
        use base64::Engine;
        let leaf = build_leaf(0, SAMPLE_DER);
        let b64 = base64::engine::general_purpose::STANDARD.encode(&leaf);
        let body = format!(
            r#"{{"entries":[{{"leaf_input":"{b64}","extra_data":""}},{{"leaf_input":"!!!b64","extra_data":""}}]}}"#
        );
        let parsed = parse_get_entries(&body).unwrap();
        assert_eq!(parsed.len(), 2);
        assert!(parsed[0].is_ok());
        assert!(parsed[1].is_err());
    }

    #[test]
    fn parses_sth_json() {
        let sth: SthResponse =
            serde_json::from_str(r#"{"tree_size":42,"timestamp":123,"sha256_root_hash":"abc"}"#)
                .unwrap();
        assert_eq!(sth.tree_size, 42);
    }
}
