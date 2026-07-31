//! Reader-side wrapper: decodes any SSCF-family frame AND maps
//! reversed-label storage form back to original hostnames. This is the
//! codec that query paths (API, verifiers, benches) must use whenever
//! writers may produce FrontZstdRev segments.

use super::{Codec, CodecError, FrontZstdRev, NameBlock, Result};

/// Decode-aware wrapper around [FrontZstdRev] machinery. Encode is
/// provided for completeness (stamps the rev codec id); the important
/// half is decode, which un-reverses label order.
pub struct RevAware {
    inner: FrontZstdRev,
}

impl RevAware {
    pub fn new(zstd_level: i32) -> Self {
        Self {
            inner: FrontZstdRev::new(zstd_level),
        }
    }
}

impl Default for RevAware {
    fn default() -> Self {
        Self::new(12)
    }
}

impl Codec for RevAware {
    fn id(&self) -> u8 {
        self.inner.id()
    }

    fn encode(&self, blocks: &[NameBlock]) -> Result<Vec<u8>> {
        self.inner.encode(blocks)
    }

    fn decode(&self, data: &[u8]) -> Result<Vec<NameBlock>> {
        self.inner.decode(data)
    }

    fn decode_apex(&self, data: &[u8], apex: &str) -> Result<Option<NameBlock>> {
        self.inner.decode_apex(data, apex)
    }
}

// Re-exported for callers that only need the mapping.
pub use super::front_rev::reverse_labels as to_storage_form;

// Silence unused-import lint when feature combos change.
#[allow(unused_imports)]
use CodecError as _CodecErrorUsed;
