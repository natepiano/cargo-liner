//! The words and the limits of a request between two machines.

use crate::bounded::json_shape::ShapeLimits;

// line
/// The largest header or reply with its line end.
pub(super) const LINE_BYTES: usize = 4_096;
pub(super) const LINE_END: u8 = b'\n';
pub(super) const LINE_LIMITS: ShapeLimits = ShapeLimits {
    bytes:  LINE_BYTES,
    depth:  4,
    values: 64,
};

// protocol
/// The largest number of characters in the detail of a reply. The reply then fits `LINE_BYTES`.
pub(super) const DETAIL_LENGTH: usize = 500;
pub(super) const PROTOCOL_VERSION: u64 = 1;
/// Two machines exchange messages only when their programs give the settings the same meaning.
pub(super) const SETTINGS_VERSION: u64 = 1;

// ssh
pub(super) const BATCH_MODE: &str = "BatchMode=yes";
pub(super) const CONNECT_TIMEOUT: &str = "ConnectTimeout=";
/// The word before the command of the other machine.
pub(super) const OPTION_END: &str = "--";
pub(super) const SSH: &str = "ssh";
pub(super) const SSH_OPTION: &str = "-o";
