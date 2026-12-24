//! The limits and marks of the bounded reads.

// file tail
/// The first bytes of the compressed forms that a finished transcript can have: gzip and zstd.
pub(super) const COMPRESSED_MARKS: [&[u8]; 2] = [&[0x1f, 0x8b], &[0x28, 0xb5, 0x2f, 0xfd]];
pub(super) const RECORD_END: u8 = b'\n';

// read
/// The largest part of an input that one read takes.
pub(super) const CHUNK_BYTES: usize = 8_192;
