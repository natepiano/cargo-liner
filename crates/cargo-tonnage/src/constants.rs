// blocks
/// The unit of `stx_blocks`, for each block size of the drive.
pub(crate) const BYTES_PER_BLOCK: u64 = 512;

// buffers
pub(crate) const DIRECTORY_BUFFER_BYTES: usize = 32 * 1024;

// handles
/// The longest file handle of a supported drive: tmpfs gives 12 bytes and ext4
/// gives 8.
pub(crate) const HANDLE_BYTES: u32 = 12;
