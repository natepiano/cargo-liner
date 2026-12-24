//! The names and limits of the mailbox files.

use std::time::Duration;

use crate::bounded::json_shape::ShapeLimits;

// delivery
/// The time for the change of the mailbox after the transport used the time of the attempt.
pub(super) const SETTLEMENT_TIME: Duration = Duration::from_secs(5);

// files
pub(super) const INDEX_FILE: &str = "index.json";
pub(super) const LOCK_FILE: &str = ".lock";
pub(super) const RECORD_SUFFIX: &str = ".json";
pub(super) const REPEAT_FILE: &str = "repeat.json";
pub(super) const SCHEDULE_FILE: &str = "schedule.json";
pub(super) const TEMPORARY_SUFFIX: &str = ".tmp";

// folders
pub(super) const DELIVERY_FOLDER: &str = "delivery";
/// Each folder that can hold files, in the order of a recount. The first one is the mailbox.
pub(super) const FILE_FOLDERS: [&str; 6] = [
    "",
    DELIVERY_FOLDER,
    PENDING_FOLDER,
    ROUTINE_RECEIPTS_FOLDER,
    URGENT_RECEIPTS_FOLDER,
    TEMPORARY_FOLDER,
];
/// The folder of all mailboxes in the state root.
pub(super) const MAILBOXES_FOLDER: &str = "mailboxes";
pub(super) const PENDING_FOLDER: &str = "pending";
pub(super) const ROUTINE_RECEIPTS_FOLDER: &str = "receipts/routine";
pub(super) const TEMPORARY_FOLDER: &str = "tmp";
pub(super) const URGENT_RECEIPTS_FOLDER: &str = "receipts/urgent";

// layout
/// The form of the mailbox files that this program reads and writes.
pub(super) const LAYOUT: u64 = 1;

// limits
/// The largest share of one message in a claim.
pub(super) const CLAIM_MESSAGE_BYTES: usize = 40;
pub(super) const CLAIM_MESSAGE_VALUES: usize = 1;
/// The largest share of one entry in the index.
pub(super) const INDEX_ENTRY_BYTES: usize = 1_024;
pub(super) const INDEX_ENTRY_VALUES: usize = 9;
/// A stored message. The largest body is 16 KiB, and JSON can write one byte as six.
pub(super) const MESSAGE_LIMITS: ShapeLimits = ShapeLimits {
    bytes:  131_072,
    depth:  4,
    values: 32,
};
/// The largest share of one entry in a receipt page.
pub(super) const RECEIPT_ENTRY_BYTES: usize = 512;
pub(super) const RECEIPT_ENTRY_VALUES: usize = 11;
/// The files that one step of a recount reads.
pub(super) const RECOUNT_FILES: usize = 64;
/// The largest share of one entry in the repeat record.
pub(super) const REPEAT_ENTRY_BYTES: usize = 256;
pub(super) const REPEAT_ENTRY_VALUES: usize = 5;
/// The schedule, and a file with a list of entries without those entries.
pub(super) const SCHEDULE_LIMITS: ShapeLimits = ShapeLimits {
    bytes:  262_144,
    depth:  8,
    values: 8_192,
};

// lock
/// The wait between two tries to take the lock.
pub(super) const LOCK_RETRY: Duration = Duration::from_millis(2);

// storage
/// The unit of the block count in file metadata.
pub(super) const BLOCK_BYTES: u64 = 512;
pub(super) const PRIVATE_FILE_MODE: u32 = 0o600;
