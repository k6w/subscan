//! Candidate C: relationship-aware label-dictionary codec.
//!
//! Exploits the two structural properties of hostname data:
//!
//! 1. Labels repeat massively across apexes (a per-frame label
//!    dictionary means every occurrence costs one integer).
//! 2. Adjacent label pairs recur ("mail.example", "staging.api") so
//!    frequent pairs are merged into composite tokens.
//!
//! Token streams are length-prefixed varint sequences handed to zstd at
//! high level as the entropy stage. Dictionaries train per frame batch
//! and travel with it — frames stay self-contained, deterministic, and
//! exactly round-trippable.

use super::{Codec, CodecError, NameBlock, Result};
use std::collections::HashMap;

pub const DICT_CODEC_ID: u8 = 3;

const MAGIC: [u8; 4] = *b"SSDC";
const VERSION: u8 = 1;

const MAX_SINGLE_LABELS: usize = 60_000;
const MAX_PAIR_TOKENS: usize = 8_000;
/// Sentinel token id meaning "raw label follows" (varint len + bytes).
const ESCAPE: u32 = u32::MAX;

#[derive(Debug, Clone)]
enum Token {
    Id(u32),
    Raw(Vec<u8>),
}

fn write_uvarint(buf: &mut Vec<u8>, mut v: u64) {
    loop {
        let byte = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            buf.push(byte);
            return;
        }
        buf.push(byte | 0x80);
    }
}

fn read_uvarint(data: &[u8], pos: &mut usize) -> Result<u64> {
    let mut result: u64 = 0;
    let mut shift = 0u32;
    loop {
        let byte = *data.get(*pos).ok_or(CodecError::Corrupt("eof varint"))?;
        *pos += 1;
        result |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(result);
        }
        shift += 7;
        if shift > 63 {
            return Err(CodecError::Corrupt("varint overflow"));
        }
    }
}

struct Dict {
    strings: Vec<String>,
    ids: HashMap<String, u32>,
}

impl Dict {
    fn train(blocks: &[NameBlock]) -> Self {
        let mut single_counts: HashMap<&str, u64> = HashMap::new();
        let mut pair_counts: HashMap<String, u64> = HashMap::new();

        for b in blocks {
            for seq in [tokenize(&b.apex)]
                .into_iter()
                .chain(b.names.iter().map(|n| tokenize(n)))
            {
                for l in &seq {
                    *single_counts.entry(l).or_insert(0) += 1;
                }
                for w in seq.windows(2) {
                    let joined = format!("{}.{}", w[0], w[1]);
                    *pair_counts.entry(joined).or_insert(0) += 1;
                }
            }
        }

        let mut singles: Vec<(&str, u64)> = single_counts.into_iter().collect();
        singles.sort_unstable_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        singles.truncate(MAX_SINGLE_LABELS);

        // A pair token only pays off when its joint frequency makes the
        // merged entry cheaper than two separate dict lookups.
        let min_pair_freq = singles.len().clamp(2, 50) as u64;
        let mut pairs: Vec<(String, u64)> = pair_counts
            .into_iter()
            .filter(|(_, c)| *c >= min_pair_freq)
            .collect();
        pairs.sort_unstable_by_key(|p| std::cmp::Reverse(p.1));
        pairs.truncate(MAX_PAIR_TOKENS);

        let mut strings: Vec<String> = Vec::with_capacity(singles.len() + pairs.len());
        let mut ids: HashMap<String, u32> = HashMap::new();
        for (label, _) in &singles {
            ids.insert(label.to_string(), strings.len() as u32);
            strings.push(label.to_string());
        }
        for (pair, _) in &pairs {
            ids.entry(pair.clone()).or_insert_with(|| {
                strings.push(pair.clone());
                (strings.len() - 1) as u32
            });
        }

        Self { strings, ids }
    }

    fn tokenize_to_tokens(&self, name: &str) -> Vec<Token> {
        let parts = tokenize(name);
        let mut out: Vec<Token> = Vec::with_capacity(parts.len());
        let mut i = 0usize;
        while i < parts.len() {
            if i + 1 < parts.len()
                && let Some(id) = self.ids.get(&format!("{}.{}", parts[i], parts[i + 1]))
            {
                out.push(Token::Id(*id));
                i += 2;
                continue;
            }
            match self.ids.get(parts[i]) {
                Some(id) => out.push(Token::Id(*id)),
                None => out.push(Token::Raw(parts[i].as_bytes().to_vec())),
            }
            i += 1;
        }
        out
    }
}

fn tokenize(name: &str) -> Vec<&str> {
    name.split('.').collect()
}

fn write_tokens(tokens: &[Token], out: &mut Vec<u8>) {
    write_uvarint(out, tokens.len() as u64);
    for t in tokens {
        match t {
            Token::Id(id) => write_uvarint(out, *id as u64),
            Token::Raw(bytes) => {
                write_uvarint(out, ESCAPE as u64);
                write_uvarint(out, bytes.len() as u64);
                out.extend_from_slice(bytes);
            }
        }
    }
}

fn read_tokens(data: &[u8], pos: &mut usize, strings: &[String]) -> Result<String> {
    let count = read_uvarint(data, pos)? as usize;
    if count > 4096 {
        return Err(CodecError::Corrupt("token count implausible"));
    }
    let mut parts: Vec<String> = Vec::with_capacity(count);
    for _ in 0..count {
        let id = read_uvarint(data, pos)?;
        if id == ESCAPE as u64 {
            let len = read_uvarint(data, pos)? as usize;
            if *pos + len > data.len() {
                return Err(CodecError::Corrupt("escape overruns"));
            }
            parts.push(
                std::str::from_utf8(&data[*pos..*pos + len])
                    .map_err(|_| CodecError::Corrupt("bad utf8 escape"))?
                    .to_string(),
            );
            *pos += len;
        } else {
            parts.push(
                strings
                    .get(id as usize)
                    .ok_or(CodecError::Corrupt("token id out of range"))?
                    .clone(),
            );
        }
    }
    Ok(parts.join("."))
}

/// Candidate C codec. `zstd_level` tunes the entropy stage.
pub struct DictCodec {
    pub zstd_level: i32,
}

impl DictCodec {
    pub fn new(zstd_level: i32) -> Self {
        Self { zstd_level }
    }
}

impl Default for DictCodec {
    fn default() -> Self {
        Self::new(19)
    }
}

impl Codec for DictCodec {
    fn id(&self) -> u8 {
        DICT_CODEC_ID
    }

    fn encode(&self, blocks: &[NameBlock]) -> Result<Vec<u8>> {
        let dict = Dict::train(blocks);

        let mut raw: Vec<u8> = Vec::new();
        write_uvarint(&mut raw, dict.strings.len() as u64);
        for s in &dict.strings {
            write_uvarint(&mut raw, s.len() as u64);
            raw.extend_from_slice(s.as_bytes());
        }
        write_uvarint(&mut raw, blocks.len() as u64);
        for block in blocks {
            write_tokens(&dict.tokenize_to_tokens(&block.apex), &mut raw);
            write_uvarint(&mut raw, block.names.len() as u64);
            for n in &block.names {
                write_tokens(&dict.tokenize_to_tokens(n), &mut raw);
            }
        }

        let compressed =
            zstd::bulk::compress(&raw, self.zstd_level).map_err(|_| CodecError::Corrupt("zstd"))?;

        let mut out = Vec::with_capacity(32 + compressed.len());
        out.extend_from_slice(&MAGIC);
        out.push(VERSION);
        out.push(self.id());
        out.extend_from_slice(&(raw.len() as u64).to_le_bytes());
        out.extend_from_slice(&(compressed.len() as u64).to_le_bytes());
        out.extend_from_slice(&compressed);
        Ok(out)
    }

    fn decode(&self, data: &[u8]) -> Result<Vec<NameBlock>> {
        if data.len() < 22 || data[..4] != MAGIC {
            return Err(CodecError::Corrupt("bad magic"));
        }
        if data[4] != VERSION {
            return Err(CodecError::Version(data[4]));
        }
        if data[5] != self.id() {
            return Err(CodecError::CodecId(data[5]));
        }
        let raw_len = u64::from_le_bytes(
            data[6..14]
                .try_into()
                .map_err(|_| CodecError::Corrupt("hdr"))?,
        ) as usize;
        let comp_len = u64::from_le_bytes(
            data[14..22]
                .try_into()
                .map_err(|_| CodecError::Corrupt("hdr"))?,
        ) as usize;

        if data.len() < 22 + comp_len {
            return Err(CodecError::Corrupt("truncated payload"));
        }
        let raw = zstd::bulk::decompress(&data[22..22 + comp_len], raw_len.max(1))
            .map_err(|_| CodecError::Corrupt("zstd dec failed"))?;

        let mut pos = 0usize;
        let dict_len = read_uvarint(&raw, &mut pos)? as usize;
        if dict_len > 200_000 {
            return Err(CodecError::Corrupt("dict count implausible"));
        }
        let mut strings: Vec<String> = Vec::with_capacity(dict_len);
        for _ in 0..dict_len {
            let len = read_uvarint(&raw, &mut pos)? as usize;
            if pos + len > raw.len() {
                return Err(CodecError::Corrupt("dict overruns"));
            }
            strings.push(
                std::str::from_utf8(&raw[pos..pos + len])
                    .map_err(|_| CodecError::Corrupt("dict utf8"))?
                    .to_string(),
            );
            pos += len;
        }

        let block_count = read_uvarint(&raw, &mut pos)? as usize;
        if block_count > 1 << 20 {
            return Err(CodecError::Corrupt("block count implausible"));
        }

        let mut out = Vec::with_capacity(block_count);
        for _ in 0..block_count {
            let apex = read_tokens(&raw, &mut pos, &strings)?;
            let name_count = read_uvarint(&raw, &mut pos)? as usize;
            let mut names = Vec::with_capacity(name_count.min(1 << 16));
            for _ in 0..name_count {
                names.push(read_tokens(&raw, &mut pos, &strings)?);
            }
            out.push(NameBlock { apex, names });
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NameBlock;

    fn sample() -> Vec<NameBlock> {
        vec![
            NameBlock::new(
                "example.com",
                ["api", "mail", "webmail", "api.staging", "vpn"],
            ),
            NameBlock::new("other.org", ["mail", "cdn.assets"]),
            NameBlock::new("xn--bcher-kva.example", ["münzen", "zzz-unusual-label"]),
        ]
    }

    #[test]
    fn round_trip() {
        let codec = DictCodec::default();
        let blocks = sample();
        let encoded = codec.encode(&blocks).unwrap();
        assert_eq!(codec.decode(&encoded).unwrap(), blocks);
    }

    #[test]
    fn deterministic_and_empty() {
        let codec = DictCodec::default();
        let blocks = sample();
        assert_eq!(
            codec.encode(&blocks).unwrap(),
            codec.encode(&blocks).unwrap()
        );
        assert_eq!(codec.decode(&codec.encode(&[]).unwrap()).unwrap(), []);
    }

    #[test]
    fn beats_raw_on_repetitive_corpus() {
        let codec = DictCodec::default();
        let mut blocks: Vec<NameBlock> = Vec::new();
        for i in 0..200usize {
            let apex = format!("shop{i}.example");
            blocks.push(NameBlock::new(
                &apex,
                ["www", "www.mail", "api.v1", "pay.stripe", "assets.cdn"],
            ));
        }
        let raw: usize = blocks.iter().map(|b| b.raw_size_bytes()).sum();
        let enc = codec.encode(&blocks).unwrap().len();
        assert!(
            enc < raw / 3,
            "dict codec should crush repetitive data: {enc} vs {raw}"
        );
    }

    #[test]
    fn rejects_garbage_and_truncation() {
        let codec = DictCodec::default();
        let blocks = sample();
        let enc = codec.encode(&blocks).unwrap();
        for cut in [0usize, 5, 22, 23, enc.len() / 2] {
            if cut == 0 {
                continue;
            }
            let r = codec.decode(&enc[..cut]);
            debug_assert!(r.is_err() || cut >= enc.len());
        }
        assert!(codec.decode(b"totally not valid").is_err());
    }
}
