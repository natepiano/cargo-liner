//! The words and the limits of the connection to a Codex server.

use crate::bounded::json_shape::ShapeLimits;
use crate::process::FDINFO_BYTES;
use crate::process::RECORD_BYTES;

// client
pub(super) const CLIENT_NAME: &str = env!("CARGO_PKG_NAME");
pub(super) const CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub(super) const INITIALIZE: &str = "initialize";
pub(super) const INITIALIZED: &str = "initialized";
pub(super) const JSON_RPC_VERSION: &str = "2.0";
pub(super) const LOADED_THREADS: &str = "thread/loaded/list";
pub(super) const QUEUE_ADD: &str = "thread/queue/add";
pub(super) const READ_THREAD: &str = "thread/read";
pub(super) const REPLY_LIMITS: ShapeLimits = ShapeLimits {
    bytes:  MESSAGE_BYTES,
    depth:  32,
    values: 4_096,
};
/// The source of a thread that is not of a helper.
pub(super) const USER_SOURCE: &str = "user";

// client process
#[cfg(target_os = "linux")]
pub(super) const APP_SERVER: &[u8] = b"app-server";
/// The variable with the folder of the account.
#[cfg(target_os = "linux")]
pub(super) const CODEX_HOME: &[u8] = b"CODEX_HOME=";
/// The folder of an account without a name, in the folder of the user.
#[cfg(target_os = "linux")]
pub(super) const DEFAULT_HOME: &str = ".codex";
#[cfg(target_os = "linux")]
pub(super) const PROGRAM_NAME: &str = "codex";
/// The variable with the folder of the user.
#[cfg(target_os = "linux")]
pub(super) const USER_HOME: &[u8] = b"HOME=";

// history
pub(super) const ARCHIVE: &str = "archived_sessions";
/// The total number of entries in all folders of one search.
pub(super) const HISTORY_ENTRIES: usize = 16_384;
/// The start of a history file name.
pub(crate) const HISTORY_PREFIX: &str = "rollout-";
/// The end of a history file name.
pub(crate) const HISTORY_SUFFIX: &str = ".jsonl";
/// The folder of active histories in the account.
pub(crate) const SESSIONS: &str = "sessions";
#[cfg(target_os = "linux")]
pub(super) const THREAD_LENGTH: usize = 36;

// route
/// What the connection for a submission can read before its request.
pub(super) const CONNECT_BYTES: u64 = 16_384;
/// The socket of the server in the folder of its account.
pub(crate) const CONTROL_SOCKET: &str = "app-server-control/app-server-control.sock";
/// The cursor, process records, flags, arguments, environment and server replies share this limit.
/// The environment of one client can exceed 50,000 bytes.
pub(super) const PROOF_BYTES: u64 = 79_872;
/// The server start, two client starts and two reads of descriptor flags before the write.
pub(super) const RECHECK_BYTES: u64 = 3 * RECORD_BYTES as u64 + 2 * FDINFO_BYTES;
/// What the reply to a submission can read.
pub(super) const REPLY_BYTES: u64 = 65_536;

// websocket
pub(super) const CLOSE_FRAME: u8 = FINAL | 0x8;
/// The mark of a frame that holds a complete message.
const FINAL: u8 = 0x80;
/// The largest reply to the upgrade request.
pub(super) const HANDSHAKE_BYTES: usize = 65_536;
/// A client must change its bytes with a mask, which protects proxies. A local socket has no proxy,
/// so the mask is not random.
pub(super) const MASK: [u8; 4] = [0x5a, 0xc3, 0x3c, 0xa5];
/// The mark of a frame whose bytes are changed with a mask.
pub(super) const MASKED: u8 = 0x80;
/// The largest message that the server can send.
pub(super) const MESSAGE_BYTES: usize = 65_536;
pub(super) const PING_FRAME: u8 = FINAL | 0x9;
pub(super) const PONG_FRAME: u8 = FINAL | 0xa;
/// The length byte of a frame with its length in the next two bytes.
pub(super) const SHORT_LENGTH: u8 = 126;
/// The start of the reply of a server that accepts the upgrade.
pub(super) const SWITCHING_PROTOCOLS: &[u8] = b"HTTP/1.1 101 ";
pub(super) const TEXT_FRAME: u8 = FINAL | 0x1;
/// The key shows a server that the client knows the protocol. It is no secret, so it is not random.
pub(super) const UPGRADE_REQUEST: &[u8] = b"GET / HTTP/1.1\r\nHost: localhost\r\n\
    Upgrade: websocket\r\nConnection: Upgrade\r\n\
    Sec-WebSocket-Key: Y2FyZ28tY291cmllci1rZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n";
/// The length byte of a frame with its length in the next eight bytes.
pub(super) const WIDE_LENGTH: u8 = 127;
