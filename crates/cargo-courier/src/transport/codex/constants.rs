//! The words and the limits of the connection to a Codex server.

use crate::bounded::json_shape::ShapeLimits;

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
/// The variable with the folder of the account.
#[cfg(target_os = "linux")]
pub(super) const CODEX_HOME: &[u8] = b"CODEX_HOME=";
/// The start of each option that changes the configuration of a client.
#[cfg(target_os = "linux")]
pub(super) const CONFIGURATION_OPTIONS: [&str; 2] = ["-c", "--config"];
/// The folder of an account without a name, in the folder of the user.
#[cfg(target_os = "linux")]
pub(super) const DEFAULT_HOME: &str = ".codex";
/// The option of a client that does not use the server of its account.
#[cfg(target_os = "linux")]
pub(super) const NO_DAEMON: &str = "--no-daemon";
#[cfg(target_os = "linux")]
pub(super) const PROGRAM_NAME: &str = "codex";
/// The command that opens a thread by its ID.
#[cfg(target_os = "linux")]
pub(super) const RESUME: &str = "resume";
/// The variable with the folder of the user.
#[cfg(target_os = "linux")]
pub(super) const USER_HOME: &[u8] = b"HOME=";

// route
/// What the connection for a submission can read before its request.
pub(super) const CONNECT_BYTES: u64 = 16_384;
/// The socket of the server in the folder of its account.
pub(super) const CONTROL_SOCKET: &str = "app-server-control/app-server-control.sock";
/// What the search for the owner of a thread can read: the names of the processes, the facts of the
/// clients and the replies of the server. The environment of one client can have more than 50,000
/// bytes.
pub(super) const PROOF_BYTES: u64 = 81_920;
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
