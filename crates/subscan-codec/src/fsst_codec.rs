//! Candidate B: FSST symbol-table codec.
//!
//! Strings (apexes and names, one per line) are compressed with the
//! FSST algorithm; block structure lives in an uncompressed prologue.
//! Self-contained per frame: the trained symbol table travels with
//! the payload.

use super::{Codec, CodecError, NameBlock, Result};

pub const FSST_CODEC_ID: u8 = 2;

const MAGIC: [u8; 4] = *b"SSFS";
const VERSION: u8 = 1;
const LINE_SEP: u8 = b'\n';

/// Per-frame FSST codec. Trains the symbol table on the frame's own
/// data — deterministic for identical inputs since training is
/// deterministic on identical corpora.
pub struct FsstCodec;

impl FsstCodec {
    pub fn new() -> Self {
        Self
    }
}

impl Default for FsstCodec {
    fn default() -> Self {
        Self::new()
    }
}

impl Codec for FsstCodec {
    fn id(&self) -> u8 {
        FSST_CODEC_ID
    }

    fn encode(&self, blocks: &[NameBlock]) -> Result<Vec<u8>> {
        // Flatten: strings in order, counts in a prologue.
        let mut strings: Vec<String> = Vec::new();
        let mut structure: Vec<u32> = vec![blocks.len() as u32];
        for block in blocks {
            structure.push(block.names.len() as u32);
            strings.push(block.apex.clone());
            for n in &block.names {
                strings.push(n.clone());
            }
        }

        let text: Vec<u8> = strings.join("\n").into_bytes();

        // offsets[i] = byte start of string i; final entry = end of text.
        let mut offsets: Vec<u32> = Vec::with_capacity(strings.len() + 1);
        offsets.push(0);
        let mut acc = 0u32;
        for s in &strings {
            acc += s.len() as u32;
            offsets.push(acc);
            acc += 1; // separator
        }
        let _ = text.len();

        let mut symbol_table = vec![0u8; fsst::fsst::FSST_SYMBOL_TABLE_SIZE];
        // Encoder requires an output buffer >= input size.
        let mut compressed: Vec<u8> = vec![0u8; text.len() + 64];
        let mut out_offsets: Vec<i32> = vec![0i32; strings.len() + 1];

        if strings.is_empty() {
            compressed.clear();
        } else {
            let in_offsets: Vec<i32> = offsets.iter().map(|&v| v as i32).collect();
            fsst::fsst::compress::<i32>(
                &mut symbol_table,
                &text,
                &in_offsets,
                &mut compressed,
                &mut out_offsets,
            )
            .map_err(|e| CodecError::Corrupt(Box::leak(format!("fsst: {e}").into_boxed_str())))?;
        }

        // Trim encoder padding: last out_offset = end of compressed data.
        let comp_real = out_offsets.last().copied().unwrap_or(0).max(0) as usize;
        let _ = compressed.len();
        let mut out = Vec::with_capacity(64 + comp_real);
        out.extend_from_slice(&MAGIC);
        out.push(VERSION);
        out.push(self.id());
        out.extend_from_slice(&(structure.len() as u32).to_le_bytes());
        for v in &structure {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&symbol_table);
        // Store only the offsets actually used by decode (n+1 entries).
        let used = strings.len() as u32 + 1;
        out.extend_from_slice(&used.to_le_bytes());
        for v in out_offsets.iter().take(used as usize) {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&(comp_real.min(u32::MAX as usize) as u32).to_le_bytes());
        compressed.truncate(comp_real);
        out.extend_from_slice(&compressed);
        Ok(out)
    }

    fn decode(&self, data: &[u8]) -> Result<Vec<NameBlock>> {
        if data.len() < 10 || data[..4] != MAGIC {
            return Err(CodecError::Corrupt("bad magic"));
        }
        if data[4] != VERSION {
            return Err(CodecError::Version(data[4]));
        }
        if data[5] != self.id() {
            return Err(CodecError::CodecId(data[5]));
        }

        let mut pos = 6usize;
        let read_u32 = |pos: &mut usize| -> Result<u32> {
            let v = data
                .get(*pos..*pos + 4)
                .ok_or(CodecError::Corrupt("eof structure"))?;
            *pos += 4;
            Ok(u32::from_le_bytes(v.try_into().unwrap()))
        };
        let structure_len = read_u32(&mut pos)? as usize;
        let mut structure = Vec::with_capacity(structure_len);
        for _ in 0..structure_len {
            structure.push(read_u32(&mut pos)?);
        }
        let mut symbol_table = vec![0u8; fsst::fsst::FSST_SYMBOL_TABLE_SIZE];
        if data.len() < pos + fsst::fsst::FSST_SYMBOL_TABLE_SIZE {
            return Err(CodecError::Corrupt("truncated header"));
        }
        symbol_table.copy_from_slice(&data[pos..pos + fsst::fsst::FSST_SYMBOL_TABLE_SIZE]);
        pos += fsst::fsst::FSST_SYMBOL_TABLE_SIZE;

        let read_u32b = |pos: &mut usize| -> Result<u32> {
            let v = data
                .get(*pos..*pos + 4)
                .ok_or(CodecError::Corrupt("eof offsets"))?;
            *pos += 4;
            Ok(u32::from_le_bytes(v.try_into().unwrap()))
        };
        let offsets_len = read_u32b(&mut pos)? as usize;
        let mut in_offsets: Vec<i32> = Vec::with_capacity(offsets_len);
        for _ in 0..offsets_len {
            in_offsets.push(read_u32b(&mut pos)? as i32);
        }
        let comp_len = read_u32b(&mut pos)? as usize;
        if data.len() < pos + comp_len {
            return Err(CodecError::Corrupt("truncated payload"));
        }
        let compressed = &data[pos..pos + comp_len];

        let block_count = structure[0] as usize;
        if block_count == 0 && compressed.is_empty() {
            return Ok(Vec::new());
        }

        // The decoder requires an output buffer sized to at least 8x
        // the compressed length; trim to the real size afterwards via
        // the returned offsets.
        let mut decompressed: Vec<u8> = vec![0u8; compressed.len() * 8 + 64];
        let mut out_offsets: Vec<i32> = vec![0i32; in_offsets.len().max(16) + 16];
        fsst::fsst::decompress::<i32>(
            &symbol_table,
            compressed,
            &in_offsets,
            &mut decompressed,
            &mut out_offsets,
        )
        .map_err(|e| CodecError::Corrupt(Box::leak(format!("fsst dec: {e}").into_boxed_str())))?;

        // in_offsets has n+1 entries (last = total length).
        let string_count = in_offsets.len().saturating_sub(1);
        if out_offsets.len() < string_count + 1 {
            return Err(CodecError::Corrupt("fsst dec: short offsets"));
        }
        let real_end = out_offsets[string_count];
        decompressed.truncate(real_end.max(0) as usize);

        let strings: Vec<&str> = std::str::from_utf8(&decompressed)
            .map_err(|_| CodecError::Corrupt("bad utf8"))?
            .split(LINE_SEP as char)
            .collect();

        let mut out = Vec::with_capacity(block_count);
        let mut idx = 0usize;
        for &name_count in &structure[1..] {
            if idx >= strings.len() {
                return Err(CodecError::Corrupt("string stream underflow"));
            }
            let apex = strings[idx].to_string();
            idx += 1;
            let names: Vec<String> = strings[idx..idx + name_count as usize]
                .iter()
                .map(|s| s.to_string())
                .collect();
            idx += name_count as usize;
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
                ["api", "mail", "webmail", "staging-api", "vpn"],
            ),
            NameBlock::new("xn--bcher-kva.example", ["münzen"]),
        ]
    }

    #[test]
    fn round_trip() {
        let codec = FsstCodec;
        let blocks = sample();
        let encoded = codec.encode(&blocks).unwrap();
        assert_eq!(codec.decode(&encoded).unwrap(), blocks);
    }

    #[test]
    fn deterministic_and_empty() {
        let codec = FsstCodec;
        let blocks = sample();
        let a = codec.encode(&blocks).unwrap();
        let b = codec.encode(&blocks).unwrap();
        assert_eq!(a, b);
        assert_eq!(codec.decode(&codec.encode(&[]).unwrap()).unwrap(), []);
    }

    #[test]
    fn rejects_garbage() {
        let codec = FsstCodec;
        assert!(codec.decode(b"junkjunkjunkjunk").is_err());
    }
}
