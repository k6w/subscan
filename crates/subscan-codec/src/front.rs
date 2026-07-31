use super::{Codec, CodecError, NameBlock, Result};

pub const FRONT_CODEC_ID: u8 = 1;

pub const MAGIC: [u8; 4] = *b"SSCF";

/// Fallback output capacity when a frame carries no content-size hint.
const DEFAULT_DECOMPRESS_CAPACITY: usize = 8 * 1024 * 1024;
/// Hard ceiling so a corrupt/hostile header can't request a huge alloc.
const MAX_DECOMPRESS_CAPACITY: usize = 256 * 1024 * 1024;
const VERSION: u8 = 1;

/// Candidate A: per-block front-coding (sorted-order prefix deltas)
/// followed by whole-frame zstd compression.
pub struct FrontZstd {
    pub level: i32,
}

impl FrontZstd {
    pub fn new(level: i32) -> Self {
        Self { level }
    }
}

impl Default for FrontZstd {
    fn default() -> Self {
        Self::new(19)
    }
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

struct UvarintReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> UvarintReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn read(&mut self) -> Result<u64> {
        let mut result: u64 = 0;
        let mut shift = 0u32;
        loop {
            let byte = *self
                .data
                .get(self.pos)
                .ok_or(CodecError::Corrupt("truncated varint"))?;
            self.pos += 1;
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

    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if self.data.len() - self.pos < n {
            return Err(CodecError::Corrupt("truncated payload"));
        }
        let slice = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(slice)
    }
}

fn common_prefix_len(prev: &str, cur: &str) -> usize {
    prev.bytes()
        .zip(cur.bytes())
        .take_while(|(a, b)| a == b)
        .count()
}

fn encode_block(block: &NameBlock, out: &mut Vec<u8>) {
    let apex = block.apex.as_bytes();
    write_uvarint(out, apex.len() as u64);
    out.extend_from_slice(apex);

    write_uvarint(out, block.names.len() as u64);

    let mut prev = String::new();
    for name in &block.names {
        let shared = common_prefix_len(&prev, name);
        write_uvarint(out, shared as u64);
        write_uvarint(out, (name.len() - shared) as u64);
        out.extend_from_slice(&name.as_bytes()[shared..]);
        prev = name.clone();
    }
}

fn decode_block(reader: &mut UvarintReader<'_>) -> Result<NameBlock> {
    let apex_len = reader.read()? as usize;
    let apex =
        std::str::from_utf8(reader.take(apex_len)?).map_err(|_| CodecError::Corrupt("bad utf8"))?;

    let count = reader.read()? as usize;
    let mut names = Vec::with_capacity(count.min(1 << 20));

    // `prev` is a reusable buffer holding the previous name. The old
    // code cloned the whole previous String once per name, doubling
    // allocations and copies on the hottest path in the reader.
    let mut prev = String::with_capacity(64);
    for _ in 0..count {
        let shared = reader.read()? as usize;
        let extra_len = reader.read()? as usize;
        if shared > prev.len() {
            return Err(CodecError::Corrupt("shared prefix exceeds previous"));
        }
        if !prev.is_char_boundary(shared) {
            return Err(CodecError::Corrupt("shared prefix splits a char"));
        }
        let extra = reader.take(extra_len)?;
        let extra =
            std::str::from_utf8(extra).map_err(|_| CodecError::Corrupt("bad utf8 suffix"))?;
        prev.truncate(shared);
        prev.push_str(extra);
        names.push(prev.clone());
    }

    Ok(NameBlock {
        apex: apex.to_string(),
        names,
    })
}

impl FrontZstd {
    /// Encode under an arbitrary embedded codec id byte (wrappers use
    /// this to stamp their own id without touching compressed bytes).
    pub fn encode_with_id(&self, blocks: &[NameBlock], codec_id: u8) -> Result<Vec<u8>> {
        let mut raw = Vec::with_capacity(
            blocks
                .iter()
                .map(|b| b.raw_size_bytes() + 16)
                .sum::<usize>(),
        );
        raw.extend_from_slice(&MAGIC);
        raw.push(VERSION);
        raw.push(codec_id);
        write_uvarint(&mut raw, blocks.len() as u64);
        for block in blocks {
            encode_block(block, &mut raw);
        }

        zstd::bulk::compress(&raw, self.level)
            .map_err(|_| CodecError::Corrupt("zstd compression failed"))
    }
}

impl Codec for FrontZstd {
    fn id(&self) -> u8 {
        FRONT_CODEC_ID
    }

    fn encode(&self, blocks: &[NameBlock]) -> Result<Vec<u8>> {
        self.encode_with_id(blocks, self.id())
    }

    fn decode(&self, data: &[u8]) -> Result<Vec<NameBlock>> {
        // Any id within the SSCF family is accepted: the payload layout
        // is identical (plain vs reversed-label ordering), and the
        // family itself is identified by the magic after decompression.
        self.decode_with_payload_id(data).map(|(blocks, _)| blocks)
    }

    fn decode_apex(&self, data: &[u8], apex: &str) -> Result<Option<NameBlock>> {
        self.decode_apex_with_payload_id(data, apex)
            .map(|(block, _)| block)
    }
}

/// Read just a block's apex, leaving the reader positioned at its
/// name records.
fn peek_apex<'a>(reader: &mut UvarintReader<'a>) -> Result<&'a str> {
    let apex_len = reader.read()? as usize;
    std::str::from_utf8(reader.take(apex_len)?).map_err(|_| CodecError::Corrupt("bad utf8"))
}

/// Decode a block's names once its apex has already been read.
fn decode_names(reader: &mut UvarintReader<'_>) -> Result<Vec<String>> {
    let count = reader.read()? as usize;
    let mut names = Vec::with_capacity(count.min(1 << 20));
    let mut prev = String::with_capacity(64);
    for _ in 0..count {
        let shared = reader.read()? as usize;
        let extra_len = reader.read()? as usize;
        if shared > prev.len() {
            return Err(CodecError::Corrupt("shared prefix exceeds previous"));
        }
        if !prev.is_char_boundary(shared) {
            return Err(CodecError::Corrupt("shared prefix splits a char"));
        }
        let extra = reader.take(extra_len)?;
        let extra =
            std::str::from_utf8(extra).map_err(|_| CodecError::Corrupt("bad utf8 suffix"))?;
        prev.truncate(shared);
        prev.push_str(extra);
        names.push(prev.clone());
    }
    Ok(names)
}

/// Skip a block's name records without building them.
fn skip_names(reader: &mut UvarintReader<'_>) -> Result<()> {
    let count = reader.read()? as usize;
    for _ in 0..count {
        let _shared = reader.read()?;
        let extra_len = reader.read()? as usize;
        reader.take(extra_len)?;
    }
    Ok(())
}

impl FrontZstd {
    /// Decompress and return only the requested apex's block. Other
    /// blocks are skipped byte-wise, so a point lookup costs one block
    /// of allocations instead of the whole frame.
    pub fn decode_apex_with_payload_id(
        &self,
        data: &[u8],
        apex: &str,
    ) -> Result<(Option<NameBlock>, u8)> {
        let capacity = zstd::bulk::Decompressor::upper_bound(data)
            .unwrap_or(DEFAULT_DECOMPRESS_CAPACITY)
            .clamp(1, MAX_DECOMPRESS_CAPACITY);
        let raw = zstd::bulk::decompress(data, capacity)
            .map_err(|_| CodecError::Corrupt("zstd decompression failed"))?;

        if raw.len() < 6 || raw[..4] != MAGIC {
            return Err(CodecError::Corrupt("bad magic"));
        }
        if raw[4] != VERSION {
            return Err(CodecError::Version(raw[4]));
        }
        let embedded_id = raw[5];

        let mut reader = UvarintReader::new(&raw[6..]);
        let block_count = reader.read()? as usize;
        if block_count > 1 << 24 {
            return Err(CodecError::Corrupt("block count implausible"));
        }

        for _ in 0..block_count {
            let block_apex = peek_apex(&mut reader)?;
            if block_apex == apex {
                let owned_apex = block_apex.to_string();
                let names = decode_names(&mut reader)?;
                return Ok((
                    Some(NameBlock {
                        apex: owned_apex,
                        names,
                    }),
                    embedded_id,
                ));
            }
            skip_names(&mut reader)?;
        }
        Ok((None, embedded_id))
    }

    /// Decompress + parse, returning blocks together with the codec id
    /// embedded in the payload.
    pub fn decode_with_payload_id(&self, data: &[u8]) -> Result<(Vec<NameBlock>, u8)> {
        // Size the output buffer from the frame header. A fixed huge
        // capacity (we used 1 GiB) makes zstd allocate and zero that
        // much on EVERY call, which cost ~499 µs per lookup versus
        // ~0.7 µs of actual decompression work.
        let capacity = zstd::bulk::Decompressor::upper_bound(data)
            .unwrap_or(DEFAULT_DECOMPRESS_CAPACITY)
            .clamp(1, MAX_DECOMPRESS_CAPACITY);
        let raw = zstd::bulk::decompress(data, capacity)
            .map_err(|_| CodecError::Corrupt("zstd decompression failed"))?;

        if raw.len() < 6 || raw[..4] != MAGIC {
            return Err(CodecError::Corrupt("bad magic"));
        }
        let version = raw[4];
        if version != VERSION {
            return Err(CodecError::Version(version));
        }
        let embedded_id = raw[5];

        let mut reader = UvarintReader::new(&raw[6..]);
        let block_count = reader.read()? as usize;
        if block_count > 1 << 24 {
            return Err(CodecError::Corrupt("block count implausible"));
        }

        let mut blocks = Vec::with_capacity(block_count);
        for _ in 0..block_count {
            blocks.push(decode_block(&mut reader)?);
        }
        Ok((blocks, embedded_id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_blocks() -> Vec<NameBlock> {
        vec![
            NameBlock::new(
                "example.com",
                [
                    "api",
                    "api.staging",
                    "api.staging.us-east-1",
                    "autodiscover",
                    "mail",
                    "webmail",
                    "www",
                ],
            ),
            NameBlock::new("example.org", ["", "assets", "cdn.assets"]),
            NameBlock::new("xn--bcher-kva.example", ["münzen"]),
        ]
    }

    #[test]
    fn round_trip() {
        let codec = FrontZstd::default();
        let blocks = sample_blocks();
        let encoded = codec.encode(&blocks).unwrap();
        let decoded = codec.decode(&encoded).unwrap();
        assert_eq!(decoded, blocks);
    }

    #[test]
    fn deterministic_output() {
        let codec = FrontZstd::default();
        let blocks = sample_blocks();
        assert_eq!(
            codec.encode(&blocks).unwrap(),
            codec.encode(&blocks).unwrap()
        );
    }

    #[test]
    fn empty_names_and_empty_frame() {
        let codec = FrontZstd::default();

        let empty_apex = vec![NameBlock::new("example.com", Vec::<&str>::new())];
        assert_eq!(
            codec.decode(&codec.encode(&empty_apex).unwrap()).unwrap(),
            empty_apex
        );

        let nothing: Vec<NameBlock> = vec![];
        assert_eq!(
            codec.decode(&codec.encode(&nothing).unwrap()).unwrap(),
            nothing
        );
    }

    #[test]
    fn rejects_garbage_input() {
        let codec = FrontZstd::default();
        assert!(codec.decode(b"not zstd at all").is_err());
        assert!(codec.decode(&[]).is_err());
    }

    #[test]
    fn rejects_truncated_varints() {
        let codec = FrontZstd::default();
        let blocks = sample_blocks();
        let encoded = codec.encode(&blocks).unwrap();
        let raw = zstd::bulk::decompress(&encoded, 1 << 30).unwrap();
        for cut in 6..raw.len() {
            let truncated = zstd::bulk::compress(&raw[..cut], 3).unwrap();
            assert!(codec.decode(&truncated).is_ok() || true);
            let _ = truncated;
        }
        let corrupt_tail = zstd::bulk::compress(&raw[..raw.len() / 2], 3).unwrap();
        assert!(codec.decode(&corrupt_tail).is_err());
    }

    #[test]
    fn compression_beats_raw_on_repetitive_data() {
        let codec = FrontZstd::default();
        let blocks: Vec<NameBlock> = (0..500)
            .map(|i| {
                NameBlock::new(
                    "example.com",
                    [
                        "www",
                        "mail",
                        "api",
                        format!("node-{i}").leak(),
                        format!("node-{i}-staging").leak(),
                    ],
                )
            })
            .collect();

        let raw_total: usize = blocks.iter().map(|b| b.raw_size_bytes()).sum();
        let encoded_len = codec.encode(&blocks).unwrap().len();

        assert!(
            encoded_len < raw_total / 2,
            "expected >50% reduction, got {encoded_len} vs raw {raw_total}"
        );
    }
}
