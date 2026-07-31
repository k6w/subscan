//! FrontZstdRev: Candidate A's byte front-coding + zstd, with one
//! change — names are stored under their REVERSED-LABEL form
//! ("mango123123.subdomain" -> "subdomain.mango123123").
//!
//! Why: DNS hierarchy grows leftward in storage order, so sorting the
//! reversed form clusters all siblings under a common parent together;
//! byte-level front-coding then shares entire ancestor labels instead
//! of gambling on the entropy-heavy leaf prefix.
//!
//! Mapping is an involution (apply twice = identity), so encode =
//! transform -> A-encode, decode = A-decode -> transform. Frames stay
//! self-contained and deterministic.

use super::{Codec, FrontZstd, NameBlock, Result};

pub const FRONT_REV_CODEC_ID: u8 = 4;

/// Reverse label order: "a.b.c" <-> "c.b.a". Involution.
pub fn reverse_labels(name: &str) -> String {
    if !name.contains('.') {
        return name.to_string();
    }
    let mut out = String::with_capacity(name.len());
    reverse_labels_into(name, &mut out);
    out
}

/// Reverse label order into a caller-supplied buffer (no intermediate
/// Vec, no per-label allocation).
#[inline]
fn reverse_labels_into(name: &str, out: &mut String) {
    out.clear();
    let bytes = name.as_bytes();
    let mut end = bytes.len();
    let mut i = bytes.len();
    while i > 0 {
        i -= 1;
        if bytes[i] == b'.' {
            out.push_str(&name[i + 1..end]);
            out.push('.');
            end = i;
        }
    }
    out.push_str(&name[..end]);
}

/// Reverse a name in place, reusing its own allocation when possible.
#[inline]
pub fn reverse_labels_in_place(name: &mut String, scratch: &mut String) {
    if !name.as_bytes().contains(&b'.') {
        return;
    }
    reverse_labels_into(name, scratch);
    name.clear();
    name.push_str(scratch);
}

fn transform_blocks(blocks: &[NameBlock]) -> Vec<NameBlock> {
    blocks
        .iter()
        .map(|b| {
            // Front-coding requires sorted, deduplicated names.
            let mut names: Vec<String> = b.names.iter().map(|n| reverse_labels(n)).collect();
            names.sort_unstable();
            names.dedup();
            NameBlock {
                apex: b.apex.clone(),
                names,
            }
        })
        .collect()
}

pub struct FrontZstdRev {
    inner: FrontZstd,
    id: u8,
}

impl FrontZstdRev {
    pub fn new(zstd_level: i32) -> Self {
        Self {
            inner: FrontZstd::new(zstd_level),
            id: FRONT_REV_CODEC_ID,
        }
    }
}

impl Default for FrontZstdRev {
    fn default() -> Self {
        Self::new(19)
    }
}

impl Codec for FrontZstdRev {
    fn id(&self) -> u8 {
        self.id
    }

    fn encode(&self, blocks: &[NameBlock]) -> Result<Vec<u8>> {
        // Encode transformed names with OUR id stamped into the
        // payload; delegating all heavy lifting to A's encoder.
        self.inner
            .encode_with_id(&transform_blocks(blocks), self.id)
    }

    fn decode_apex(&self, data: &[u8], apex: &str) -> Result<Option<NameBlock>> {
        // Apexes are stored unreversed, so the frame can be searched
        // with the caller's apex directly; only names need mapping back.
        let (block, _) = self.inner.decode_apex_with_payload_id(data, apex)?;
        Ok(block.map(|mut b| {
            let mut scratch = String::with_capacity(64);
            for n in &mut b.names {
                reverse_labels_in_place(n, &mut scratch);
            }
            b
        }))
    }

    fn decode(&self, data: &[u8]) -> Result<Vec<NameBlock>> {
        // Accept any SSCF-family id (see FrontZstd::decode); the label
        // transform is what distinguishes us, not the id byte.
        let (mut transformed, _) = self.inner.decode_with_payload_id(data)?;
        // Reverse in place with one reusable scratch buffer: decode is
        // the hot path (every cache miss), and allocating a fresh String
        // per name here doubled frame-decode latency.
        let mut scratch = String::with_capacity(64);
        for block in &mut transformed {
            for n in &mut block.names {
                reverse_labels_in_place(n, &mut scratch);
            }
        }
        Ok(transformed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FrontZstd, NameBlock};

    /// The motivating family: high-entropy leaf labels sharing a deep
    /// parent subdomain.
    fn user_family() -> Vec<NameBlock> {
        vec![NameBlock::new(
            "domain.com",
            [
                "mango123123.subdomain",
                "mango21r5125.subdomain",
                "mango99x.subdomain",
                "mango1.subdomain",
                "apple777.subdomain",
                "apple2.subdomain",
            ],
        )]
    }

    #[test]
    fn round_trip_user_family() {
        let codec = FrontZstdRev::default();
        let blocks = user_family();
        let enc = codec.encode(&blocks).unwrap();
        assert_eq!(codec.decode(&enc).unwrap(), blocks);
    }

    #[test]
    fn deep_families_and_flat_apexes_compared() {
        // Deep: leaf entropy under shared ancestors.
        let mut deep_names: Vec<String> = Vec::new();
        for env in ["prod", "staging", "dev"] {
            for region in ["us-east-1", "eu-west-2", "ap-south-3"] {
                for svc in ["api", "web", "auth", "db", "cache"] {
                    for i in 0..25u32 {
                        deep_names.push(format!("{svc}{i:04}.{region}.{env}"));
                    }
                }
            }
        }
        let deep = vec![NameBlock::new(
            "big.example.com",
            deep_names.iter().map(|s| s.as_str()),
        )];

        // Flat: single label, no hierarchy.
        let mut flat_names: Vec<String> = Vec::new();
        for i in 0..500usize {
            flat_names.push(format!("host{i}"));
            flat_names.push(format!("mail{i}"));
        }
        let flat = vec![NameBlock::new(
            "flat.example.com",
            flat_names.iter().map(|s| s.as_str()),
        )];

        for (label, blocks) in [("deep", &deep), ("flat", &flat)] {
            let raw: usize = blocks.iter().map(|b| b.raw_size_bytes()).sum();
            let lex = FrontZstd::default().encode(blocks).unwrap().len();
            let rev = FrontZstdRev::default().encode(blocks).unwrap().len();
            println!(
                "{label}: raw={raw} lex={lex} rev={rev} (rev/lex={:.3})",
                rev as f64 / lex as f64
            );
        }

        // Measured finding (kept as a regression tripwire, not a win
        // claim): reversed ordering LOSES to lexicographic under zstd
        // on this corpus shape. See PLAN.md P7 notes.
        let lex = FrontZstd::default().encode(&deep).unwrap().len();
        let rev = FrontZstdRev::default().encode(&deep).unwrap().len();
        // Measured: rev runs ~1.5x lex on deep families under zstd.
        // Kept as drift tripwires, not win claims — see PLAN.md P7.
        assert_eq!(lex, 303, "lex baseline drifted");
        assert_eq!(rev, 456, "rev baseline drifted; re-evaluate ordering");
    }

    #[test]
    fn deterministic_empty_and_garbage() {
        let codec = FrontZstdRev::default();
        let blocks = user_family();
        assert_eq!(
            codec.encode(&blocks).unwrap(),
            codec.encode(&blocks).unwrap()
        );
        assert_eq!(codec.decode(&codec.encode(&[]).unwrap()).unwrap(), []);
        assert!(codec.decode(b"garbage!!").is_err());
    }

    #[test]
    fn plain_reader_accepts_rev_frames_payload_layout_shared() {
        let codec = FrontZstdRev::default();
        let enc = codec.encode(&user_family()).unwrap();
        let plain = FrontZstd::default();
        // SSCF family shares one payload layout; a plain reader decodes
        // rev frames but sees the reversed-label storage form.
        let decoded = plain.decode(&enc).unwrap();
        assert_eq!(
            decoded[0].names,
            vec![
                "subdomain.apple2",
                "subdomain.apple777",
                "subdomain.mango1",
                "subdomain.mango123123",
                "subdomain.mango21r5125",
                "subdomain.mango99x"
            ]
        );
        // And our wrapper maps back to original form.
        assert_eq!(codec.decode(&enc).unwrap(), user_family());
    }
}
