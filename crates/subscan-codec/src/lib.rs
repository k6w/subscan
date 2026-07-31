pub mod dict_codec;
pub mod front;
pub mod front_rev;
pub mod fsst_codec;
pub mod rev_aware;

pub use dict_codec::DictCodec;
pub use front::FrontZstd;
pub use front_rev::FrontZstdRev;
pub use fsst_codec::FsstCodec;
pub use rev_aware::RevAware;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum CodecError {
    #[error("corrupt frame: {0}")]
    Corrupt(&'static str),
    #[error("unsupported codec version {0}")]
    Version(u8),
    #[error("unsupported codec id {0}")]
    CodecId(u8),
}

pub type Result<T> = std::result::Result<T, CodecError>;

/// A block of sorted, deduplicated names belonging to one apex.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameBlock {
    pub apex: String,
    pub names: Vec<String>,
}

impl NameBlock {
    pub fn new<'a, I>(apex: &str, names: I) -> Self
    where
        I: IntoIterator<Item = &'a str>,
    {
        let mut names: Vec<String> = names.into_iter().map(String::from).collect();
        names.sort_unstable();
        names.dedup();
        Self {
            apex: apex.to_string(),
            names,
        }
    }

    pub fn raw_size_bytes(&self) -> usize {
        self.apex.len() + self.names.iter().map(|n| n.len()).sum::<usize>()
    }
}

/// Compression codec for a batch of name blocks.
///
/// Implementations must be deterministic: encoding the same input twice
/// produces byte-identical output. Decoding must reproduce the input
/// exactly (names preserved verbatim, including case and punycode).
pub trait Codec: Send + Sync {
    fn id(&self) -> u8;

    fn encode(&self, blocks: &[NameBlock]) -> Result<Vec<u8>>;

    fn decode(&self, data: &[u8]) -> Result<Vec<NameBlock>>;

    /// Decode only the named apex's block, skipping name materialization
    /// for every other apex in the frame.
    ///
    /// A frame holds thousands of names across many apexes, but a point
    /// lookup wants exactly one of them; the default implementation
    /// decodes everything and filters, while codecs that can skip ahead
    /// override this for a large win on the hot path.
    fn decode_apex(&self, data: &[u8], apex: &str) -> Result<Option<NameBlock>> {
        Ok(self.decode(data)?.into_iter().find(|b| b.apex == apex))
    }
}
