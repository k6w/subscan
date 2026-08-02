//! Static CT API (C2SP) data tile decoding and tile path encoding.

#[derive(Debug, thiserror::Error)]
pub enum StaticCtError {
    #[error("corrupt data tile: {0}")]
    Corrupt(&'static str),
}

/// Encode a level-0 tile number into its 3-digit-group path form,
/// e.g. 1234067 -> "x001/x234/067".
pub fn encode_tile_number(n: u64) -> String {
    let mut groups: Vec<u16> = vec![(n % 1000) as u16];
    let mut rest = n / 1000;
    while rest > 0 {
        groups.push((rest % 1000) as u16);
        rest /= 1000;
    }
    groups.reverse();
    groups
        .iter()
        .enumerate()
        .map(|(i, g)| {
            if i == groups.len() - 1 {
                format!("{g:03}")
            } else {
                format!("x{g:03}")
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// Full data-tile path for a level-0 tile number.
pub fn data_tile_path(n: u64, partial_width: Option<u64>) -> String {
    match partial_width {
        Some(w) => format!("/tile/data/{}.p/{w}", encode_tile_number(n)),
        None => format!("/tile/data/{}", encode_tile_number(n)),
    }
}

/// Full names-tile path (Sunlight names extension).
pub fn names_tile_path(n: u64, partial_width: Option<u64>) -> String {
    match partial_width {
        Some(w) => format!("/tile/names/{}.p/{w}", encode_tile_number(n)),
        None => format!("/tile/names/{}", encode_tile_number(n)),
    }
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn u8(&mut self) -> Result<u8, StaticCtError> {
        let b = *self
            .data
            .get(self.pos)
            .ok_or(StaticCtError::Corrupt("eof"))?;
        self.pos += 1;
        Ok(b)
    }

    fn u16(&mut self) -> Result<usize, StaticCtError> {
        let hi = usize::from(self.u8()?);
        let lo = usize::from(self.u8()?);
        Ok((hi << 8) | lo)
    }

    fn u24(&mut self) -> Result<usize, StaticCtError> {
        let a = usize::from(self.u8()?);
        let b = usize::from(self.u8()?);
        let c = usize::from(self.u8()?);
        Ok((a << 16) | (b << 8) | c)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], StaticCtError> {
        let s = self
            .data
            .get(self.pos..self.pos + n)
            .ok_or(StaticCtError::Corrupt("eof take"))?;
        self.pos += n;
        Ok(s)
    }
}

/// One decoded entry from a data tile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TileLeafDer {
    Certificate(Vec<u8>),
    PrecertTbs {
        tbs: Vec<u8>,
        issuer_key_hash: [u8; 32],
    },
}

/// Parse every TileLeaf in a decompressed data tile, returning the DER
/// payload to scan for hostnames plus the number of chain fingerprints.
pub fn parse_data_tile(data: &[u8]) -> Result<Vec<(TileLeafDer, usize)>, StaticCtError> {
    let mut out = Vec::new();
    let mut r = Reader { data, pos: 0 };

    while r.pos < data.len() {
        let _version = r.u8()?;
        let _timestamp = {
            let bytes = r.take(8)?;
            u64::from_be_bytes(bytes.try_into().expect("fixed slice"))
        };
        let _sct_version = r.u8()?;

        let der = match r.u8()? {
            0 => {
                let len = r.u24()?;
                TileLeafDer::Certificate(r.take(len)?.to_vec())
            }
            1 => {
                let issuer_key_hash: [u8; 32] = r.take(32)?.try_into().expect("fixed slice");
                let len = r.u24()?;
                TileLeafDer::PrecertTbs {
                    tbs: r.take(len)?.to_vec(),
                    issuer_key_hash,
                }
            }
            other => {
                return Err(StaticCtError::Corrupt(if other > 3 {
                    "unknown entry_type"
                } else {
                    "reserved entry_type"
                }));
            }
        };

        let ext_len = r.u16()?;
        r.take(ext_len)?;

        let chain_total = r.u16()?;
        if chain_total % 32 != 0 {
            return Err(StaticCtError::Corrupt("chain not multiple of 32"));
        }
        r.take(chain_total)?;

        out.push((der, chain_total / 32));
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_tile_numbers_like_spec_example() {
        assert_eq!(encode_tile_number(0), "000");
        assert_eq!(encode_tile_number(67), "067");
        assert_eq!(encode_tile_number(1234067), "x001/x234/067");
        assert_eq!(encode_tile_number(1234000), "x001/x234/000");
    }

    #[test]
    fn builds_paths() {
        assert_eq!(data_tile_path(1234067, None), "/tile/data/x001/x234/067");
        assert_eq!(
            data_tile_path(1234067, Some(112)),
            "/tile/data/x001/x234/067.p/112"
        );
        assert_eq!(names_tile_path(5, None), "/tile/names/005");
        assert_eq!(names_tile_path(5, Some(9)), "/tile/names/005.p/9");
    }

    fn build_leaf(entry_type: u8, signed: &[u8], chain_fps: &[u8]) -> Vec<u8> {
        let mut v = Vec::new();
        v.push(0u8);
        v.extend_from_slice(&1700000000000u64.to_be_bytes());
        v.push(0u8);
        v.push(entry_type);
        if entry_type == 1 {
            v.extend_from_slice(&[9u8; 32]);
        }
        v.extend_from_slice(&(signed.len() as u32).to_be_bytes()[1..]);
        v.extend_from_slice(signed);
        v.extend_from_slice(&0u16.to_be_bytes());
        v.extend_from_slice(&(chain_fps.len() as u16).to_be_bytes());
        v.extend_from_slice(chain_fps);
        v
    }

    const DER: &[u8] = &[0x30, 0x82, 0x02, 0x10];

    #[test]
    fn parses_tile_with_two_entries() {
        let mut tile = build_leaf(0, DER, &[1u8; 64]);
        tile.extend(build_leaf(1, DER, &[2u8; 32]));

        let parsed = parse_data_tile(&tile).unwrap();
        assert_eq!(parsed.len(), 2);
        assert!(matches!(parsed[0], (TileLeafDer::Certificate(_), 2)));
        assert!(matches!(parsed[1], (TileLeafDer::PrecertTbs { .. }, 1)));
    }

    #[test]
    fn rejects_truncated_tiles() {
        let tile = build_leaf(0, DER, &[1u8; 32]);
        for cut in 1..tile.len() {
            assert!(parse_data_tile(&tile[..cut]).is_err());
        }
        assert!(parse_data_tile(&[]).unwrap().is_empty());
        assert!(parse_data_tile(&tile).is_ok());
    }

    #[test]
    fn rejects_bad_entry_type_and_chain() {
        let mut tile = build_leaf(0, DER, &[]);
        tile[11] = 4;
        assert!(parse_data_tile(&tile).is_err());

        tile = build_leaf(0, DER, &[1u8; 31]);
        assert!(parse_data_tile(&tile).is_err());
    }
}
