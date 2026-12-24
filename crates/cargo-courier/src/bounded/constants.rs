//! The limits and marks of the bounded reads.

// file tail
/// The length of the longest of `COMPRESSED_MARKS`.
pub(super) const COMPRESSED_MARK_BYTES: usize = ZSTD_MARK.len();
/// The first bytes of the compressed forms that a finished transcript can have.
pub(super) const COMPRESSED_MARKS: [&[u8]; 2] = [GZIP_MARK, ZSTD_MARK];
const GZIP_MARK: &[u8] = &[0x1f, 0x8b];
pub(super) const RECORD_END: u8 = b'\n';
const ZSTD_MARK: &[u8] = &[0x28, 0xb5, 0x2f, 0xfd];

// read
/// The largest part of an input that one read takes.
pub(super) const CHUNK_BYTES: usize = 8_192;
