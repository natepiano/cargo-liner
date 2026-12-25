//! The names and limits of the mailbox files.

use std::num::NonZeroUsize;
use std::time::Duration;

use super::record;
use crate::bounded::json_shape::ShapeLimits;

// cleanup
/// The first part of a position in the receipt pages. The rest names a page.
pub(super) const CLEANUP_RECEIPTS: &str = "receipts";
/// The first part of a position in the reservations. The rest is the ID of a message.
pub(super) const CLEANUP_RESERVATIONS: &str = "reservations";

// delivery
/// The time for a change of the mailbox after its attempt used the time of its own budget.
pub(super) const SETTLEMENT_TIME: Duration = Duration::from_secs(5);

// files
pub(super) const INDEX_FILE: &str = "index.json";
pub(super) const LOCK_FILE: &str = ".lock";
/// The start of the name of each log file. An older file has its number after it.
pub(super) const LOG_FILE_NAME: &str = "courier";
pub(super) const LOG_FILE_SUFFIX: &str = ".jsonl";
pub(super) const RECORD_SUFFIX: &str = ".json";
pub(super) const REPEAT_FILE: &str = "repeat.json";
pub(crate) const SCHEDULE_FILE: &str = "schedule.json";
pub(super) const TEMPORARY_SUFFIX: &str = ".tmp";

// folders
/// The folder of the items that gave no message. The owner of the mailbox removes them.
pub(super) const DAMAGED_FOLDER: &str = "damaged";
pub(crate) const DELIVERY_FOLDER: &str = "delivery";
/// The folder of the log in the state root.
pub(super) const LOG_FOLDER: &str = "log";
/// The folder of all mailboxes in the state root.
pub(crate) const MAILBOXES_FOLDER: &str = "mailboxes";
pub(super) const PENDING_FOLDER: &str = "pending";
pub(super) const ROUTINE_RECEIPTS_FOLDER: &str = "receipts/routine";
pub(super) const TEMPORARY_FOLDER: &str = "tmp";
pub(super) const URGENT_RECEIPTS_FOLDER: &str = "receipts/urgent";

// generation
/// The writer generation of a mailbox that never moved to another writer.
pub(super) const FIRST_GENERATION: u64 = 1;

// layout
/// The form of the mailbox files that this program reads and writes.
pub(super) const LAYOUT: u64 = 1;

// limits
/// The limits of the file of one claim.
pub(super) const CLAIM_LIMITS: ShapeLimits =
    record::list_limits(MAILBOX_MESSAGES, CLAIM_MESSAGE_BYTES, CLAIM_MESSAGE_VALUES);
/// The largest share of one message in a claim.
pub(super) const CLAIM_MESSAGE_BYTES: usize = 40;
pub(super) const CLAIM_MESSAGE_VALUES: usize = 1;
/// The items that `damaged/` can hold. A later item stays in `pending/`.
pub(super) const DAMAGED_ITEMS: usize = 64;
/// The largest share of one notice about a damaged message in the schedule.
pub(super) const DAMAGED_NOTICE_BYTES: usize = 128;
pub(super) const DAMAGED_NOTICE_VALUES: usize = 6;
/// The notices about damaged messages that the schedule has room for: one for each item in
/// `damaged/`, and one for each message whose item stays in `pending/`.
pub(super) const DAMAGED_NOTICES: usize = DAMAGED_ITEMS + MAILBOX_MESSAGES;
/// The largest share of one entry in the index.
pub(super) const INDEX_ENTRY_BYTES: usize = 512;
pub(super) const INDEX_ENTRY_VALUES: usize = 9;
/// The limits of the index. No setting changes them, so a changed setting never hides the mail.
pub(super) const INDEX_LIMITS: ShapeLimits =
    record::list_limits(MAILBOX_MESSAGES, INDEX_ENTRY_BYTES, INDEX_ENTRY_VALUES);
/// The messages of both priorities that a mailbox can hold. The index and the schedule have room
/// for the longest form of each one. `courier.mailbox.routine_messages` and
/// `courier.mailbox.urgent_messages` permit no larger sum.
pub(crate) const MAILBOX_MESSAGES: usize = 512;
/// A stored message. The largest body is 16 KiB, and JSON can write one byte as six.
pub(super) const MESSAGE_LIMITS: ShapeLimits = ShapeLimits {
    bytes:  131_072,
    depth:  4,
    values: 32,
};
/// The largest share of one entry in a receipt page.
pub(super) const RECEIPT_ENTRY_BYTES: usize = 512;
pub(super) const RECEIPT_ENTRY_VALUES: usize = 11;
/// The receipts that a page can hold. `courier.receipt.page_entries` permits no larger count.
pub(crate) const RECEIPT_PAGE_ENTRIES: usize = 256;
/// The limits of a receipt page. No setting changes them, so a changed setting never hides a
/// receipt.
pub(super) const RECEIPT_PAGE_LIMITS: ShapeLimits = record::list_limits(
    RECEIPT_PAGE_ENTRIES,
    RECEIPT_ENTRY_BYTES,
    RECEIPT_ENTRY_VALUES,
);
/// The files that one step of a recount reads.
pub(super) const RECOUNT_FILES: NonZeroUsize = NonZeroUsize::new(64).unwrap();
/// The last copies of one text whose messages the repeat record names.
pub(super) const REPEAT_COPIES: usize = 4;
/// The largest share of one entry in the repeat record.
pub(super) const REPEAT_ENTRY_BYTES: usize = 512;
pub(super) const REPEAT_ENTRY_VALUES: usize = 16;
/// The limits of the repeat record. No setting changes them, so a changed setting never hides it.
pub(super) const REPEAT_LIMITS: ShapeLimits =
    record::list_limits(REPEAT_TEXTS, REPEAT_ENTRY_BYTES, REPEAT_ENTRY_VALUES);
/// The texts that the repeat record can hold. `max_keys` permits no larger count.
pub(crate) const REPEAT_TEXTS: usize = 512;
/// The schedule, and a file with a list of entries without those entries. The first number of each
/// sum is the room of the other fields of the schedule.
pub(super) const SCHEDULE_LIMITS: ShapeLimits = ShapeLimits {
    bytes:  65_536
        + MAILBOX_MESSAGES * SCHEDULE_MESSAGE_BYTES
        + DAMAGED_NOTICES * DAMAGED_NOTICE_BYTES,
    depth:  8,
    values: 1_024
        + MAILBOX_MESSAGES * SCHEDULE_MESSAGE_VALUES
        + DAMAGED_NOTICES * DAMAGED_NOTICE_VALUES,
};
/// The largest share of one message in the schedule: its reservation, or later the notice about its
/// delivery. The notice about a damaged message has its own share, because it can be there at the
/// same time as the reservation.
pub(super) const SCHEDULE_MESSAGE_BYTES: usize = 256;
pub(super) const SCHEDULE_MESSAGE_VALUES: usize = 9;

// lock
/// The wait between two tries to take the lock.
pub(super) const LOCK_RETRY: Duration = Duration::from_millis(2);
/// The wait for the lock of the log. A result waits no longer for its line.
pub(super) const LOG_LOCK_WAIT: Duration = Duration::from_millis(100);

// storage
/// The unit of the block count in file metadata.
pub(super) const BLOCK_BYTES: u64 = 512;
pub(super) const PRIVATE_FILE_MODE: u32 = 0o600;
