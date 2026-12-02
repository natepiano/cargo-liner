use std::time::Duration;

// blocks
/// The unit of `stx_blocks`, for each block size of the drive.
pub(crate) const BYTES_PER_BLOCK: u64 = 512;

// buffers
pub(crate) const DIRECTORY_BUFFER_BYTES: usize = 32 * 1024;

// command line
pub(crate) const BINARY_NAME: &str = "cargo-tonnage";
pub(crate) const DEFAULT_CONFIG_PATH: &str = "/etc/cargo-tonnage.toml";
/// The word that cargo puts after the binary name for `cargo tonnage`.
pub(crate) const SUBCOMMAND_NAME: &str = "tonnage";

// control socket
pub(crate) const ANSWER_ERROR_PREFIX: &str = "error: ";
pub(crate) const ANSWER_OK: &str = "ok";
/// The time that a client of the control socket has to send its request, and
/// that the `rewalk` command waits for the answer.
pub(crate) const CONTROL_CLIENT_TIMEOUT: Duration = Duration::from_secs(1);
/// The longest line of the control socket: a request with the longest path.
pub(crate) const CONTROL_LINE_BYTES: usize = 8 * 1024;
/// The number of bytes in each control socket read buffer.
pub(crate) const CONTROL_READ_BUFFER_BYTES: usize = 1024;
pub(crate) const CONTROL_SOCKET_MODE: u32 = 0o600;
pub(crate) const CONTROL_SOCKET_NAME: &str = "control.sock";
pub(crate) const REWALK_REQUEST: &str = "rewalk";

// handles
/// The longest file handle of a supported drive: tmpfs gives 12 bytes and ext4
/// gives 8.
pub(crate) const HANDLE_BYTES: u32 = 12;

// sizes file
pub(crate) const RUNTIME_DIRECTORY_MODE: u32 = 0o755;
pub(crate) const SIZES_FILE_MODE: u32 = 0o644;
pub(crate) const SIZES_FILE_NAME: &str = "sizes.json";
pub(crate) const SIZES_FILE_VERSION: u32 = 1;
/// The file that the publisher renames to `sizes.json`.
pub(crate) const SIZES_TEMPORARY_FILE_NAME: &str = "sizes.json.new";
