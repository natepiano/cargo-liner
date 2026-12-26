//! The names and limits of the mailbox files.

use std::num::NonZeroUsize;
use std::time::Duration;

use rustix::fs::OFlags;

use super::record;
use crate::bounded::json_shape::ShapeLimits;
use crate::cli::arguments::OptionForm;
use crate::process;
use crate::wake::constants::MAILBOX_OPTION;

// cleanup
/// The first part of a position in the reservations. The rest is the ID of a message.
pub(super) const CLEANUP_RESERVATIONS: &str = "reservations";

// delivery
/// The largest part of a claim that does not depend on its messages.
pub(super) const CLAIM_BASE_BYTES: u64 = 4_096;
/// A failed read before the write with fewer bytes than this left ended at the read limit. A reader
/// of the route can ask for a whole block of this size and then leaves the rest of the allowance.
pub(crate) const LAST_READ_BYTES: u64 = 4_096;
/// The largest record of a process.
pub(super) const PROCESS_BYTES: u64 = process::RECORD_BYTES as u64;
/// Pays for all reads of the route before the write: the routing records, the session records, the
/// Courier and its request. A route with larger files can end as `RouteError::ReadLimit` or
/// `RouteError::ReadsTooLarge` before the write.
pub(crate) const ROUTE_BYTES: u64 = 393_216;
/// The time for a change of the mailbox after its attempt used the time of its own budget. A `send`
/// gives less, because its caller waits: `Deadline::settled_within` has its end.
pub(super) const SETTLEMENT_TIME: Duration = Duration::from_secs(5);
/// What the transport can read from its permission to write until its end: 64 KiB, and one byte to
/// show the end of the answer. The limit of a Claude connection is lower: `CLOSE_BYTES` and one
/// byte.
pub(crate) const WRITE_BYTES: u64 = 65_537;

// files
pub(super) const INDEX_FILE: &str = "index.json";
pub(super) const LOCK_FILE: &str = ".lock";
/// The start of the name of each log file. An older file has its number after it.
pub(super) const LOG_FILE_NAME: &str = "courier";
pub(super) const LOG_FILE_SUFFIX: &str = ".jsonl";
pub(crate) const RECORD_SUFFIX: &str = ".json";
pub(super) const REPEAT_FILE: &str = "repeat.json";
pub(crate) const SCHEDULE_FILE: &str = "schedule.json";
pub(crate) const TEMPORARY_SUFFIX: &str = ".tmp";

// folders
/// The folder of the items that gave no message. The owner of the mailbox removes them.
pub(super) const DAMAGED_FOLDER: &str = "damaged";
pub(crate) const DELIVERY_FOLDER: &str = "delivery";
/// The folder of the log in the state root.
pub(super) const LOG_FOLDER: &str = "log";
/// The folder of all mailboxes in the state root.
pub(crate) const MAILBOXES_FOLDER: &str = "mailboxes";
pub(super) const MOVED_FOLDER: &str = "moved";
pub(super) const PENDING_FOLDER: &str = "pending";
/// The folder of the receipt pages, and the first part of a position of the cleanup in them.
pub(super) const RECEIPTS_FOLDER: &str = "receipts";
/// The folders of the receipt pages. A folder comes before the folders that it holds.
pub(super) const RECEIPT_FOLDERS: [&str; 3] = [
    RECEIPTS_FOLDER,
    ROUTINE_RECEIPTS_FOLDER,
    URGENT_RECEIPTS_FOLDER,
];
pub(crate) const ROUTINE_RECEIPTS_FOLDER: &str = "receipts/routine";
pub(crate) const TEMPORARY_FOLDER: &str = "tmp";
pub(super) const URGENT_RECEIPTS_FOLDER: &str = "receipts/urgent";

// generation
/// The writer generation of a mailbox that never moved to another writer.
pub(super) const FIRST_GENERATION: u64 = 1;

// layout
/// The form of the mailbox files that this program reads and writes.
pub(super) const LAYOUT: u64 = 1;

// limits
/// The largest text of a cause in a claim and in the schedule.
pub(super) const CAUSE_BYTES: usize = 200;
/// The limits of the file of one claim.
pub(super) const CLAIM_LIMITS: ShapeLimits =
    record::list_limits(MAILBOX_MESSAGES, CLAIM_MESSAGE_BYTES, CLAIM_MESSAGE_VALUES);
/// The largest share of one message in a claim.
pub(super) const CLAIM_MESSAGE_BYTES: usize = 40;
pub(super) const CLAIM_MESSAGE_VALUES: usize = 1;
/// The items that `damaged/` can hold. A later item stays in its folder.
pub(crate) const DAMAGED_ITEMS: usize = 64;
/// The largest share of one notice about a damaged message in the schedule.
pub(super) const DAMAGED_NOTICE_BYTES: usize = 160;
pub(super) const DAMAGED_NOTICE_VALUES: usize = 7;
/// The notices about damaged messages that the schedule has room for: one for each item in
/// `damaged/`, and one for each message whose item stays in `pending/`.
pub(super) const DAMAGED_NOTICES: usize = DAMAGED_ITEMS + MAILBOX_MESSAGES;
/// The records of direct mail that one mailbox can hold.
pub(crate) const DIRECT_CLAIMS: usize = 16;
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
/// The maximum number of unresolved Codex prompts.
pub(super) const PROMPT_HOLDS: usize = 64;
/// The JSON values of one unresolved Codex prompt.
pub(super) const PROMPT_HOLD_VALUES: usize = 5;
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
/// sum is the room of the other fields of the schedule. In `bytes`, it includes the prompt holds.
pub(super) const SCHEDULE_LIMITS: ShapeLimits = ShapeLimits {
    bytes:  47_104
        + MAILBOX_MESSAGES * SCHEDULE_MESSAGE_BYTES
        + DAMAGED_NOTICES * DAMAGED_NOTICE_BYTES,
    depth:  8,
    values: 160
        + PROMPT_HOLDS * PROMPT_HOLD_VALUES
        + MAILBOX_MESSAGES * SCHEDULE_MESSAGE_VALUES
        + DAMAGED_NOTICES * DAMAGED_NOTICE_VALUES,
};
/// The largest share of one message in the schedule: its reservation, or later one notice about its
/// delivery or about its delay. The notice about a damaged message has its own share,
/// because it can be there at the same time as the reservation.
pub(super) const SCHEDULE_MESSAGE_BYTES: usize = 256;
pub(super) const SCHEDULE_MESSAGE_VALUES: usize = 9;
/// What one read of the state of a claim can use: the start of the schedule, or the complete
/// schedule after that, and the claim. Each complete file needs one more byte to show its end.
pub(super) const STATE_BYTES: u64 =
    SCHEDULE_HEAD_BYTES + SCHEDULE_LIMITS.bytes as u64 + CLAIM_LIMITS.bytes as u64 + 2;
/// The largest turn ID that a hold can store.
pub(crate) const TURN_BYTES: usize = 64;

// lock
/// The wait between two tries to take the lock.
pub(super) const LOCK_RETRY: Duration = Duration::from_millis(2);
/// The wait for the lock of the log. A result waits no longer for its line. It is not in the times
/// of `send`, and the margin of their sum in the README covers it.
pub(super) const LOG_LOCK_WAIT: Duration = Duration::from_millis(100);

// move command
pub(super) const MOVED_MESSAGE: &str =
    "waiting message is in moved/. This service does not deliver it.";
pub(super) const MOVED_MESSAGES: &str =
    "waiting messages are in moved/. This service does not deliver them.";
pub(super) const MOVE_LIST_FORM: u64 = 1;
pub(super) const MOVE_OPTIONS: [(&str, OptionForm); 1] = [(MAILBOX_OPTION, OptionForm::Value)];
pub(super) const MOVE_START: &str = "start";
pub(super) const MOVE_START_COMMAND: &str = "move start";
pub(super) const MOVE_STOP: &str = "stop";
pub(super) const MOVE_STOP_COMMAND: &str = "move stop";
pub(super) const MOVE_TIME: Duration = Duration::from_secs(30);
pub(super) const TAKING_MAIL: &str = "taking mail";

// notices
/// The minutes that due mail waits before its senders get a notice.
pub(crate) const DELAY_MINUTES: u64 = 15;
pub(super) const DELAY_NOTICE: Duration = Duration::from_mins(DELAY_MINUTES);
/// The messages that one notice names. It gives only the number of the others.
pub(crate) const NOTICE_MESSAGES: usize = 20;
/// The cause of a delay when a pass ended at its processor time and no work moved.
pub(super) const NO_TIME_CAUSE: &str = "the wake used its processor time before this delivery";
/// The cause of a delay when the send limit permits no more mail to the recipient now.
pub(super) const SEND_LIMIT_CAUSE: &str = "the send limit of the recipient is reached";

// review
pub(super) const ACTION_OPTION: &str = "--action";
pub(super) const DELIVERY_OPTION: &str = "--delivery";
pub(super) const EVIDENCE_OPTION: &str = "--evidence";
/// The action that gives the messages of a failed delivery to a new one.
pub(super) const RETRY_ACTION: &str = "retry";
pub(super) const REVIEW_OPTIONS: [(&str, OptionForm); 4] = [
    (ACTION_OPTION, OptionForm::Value),
    (DELIVERY_OPTION, OptionForm::Value),
    (EVIDENCE_OPTION, OptionForm::Value),
    (MAILBOX_OPTION, OptionForm::Value),
];

// schedule
/// The first bytes of the schedule. They hold its first `SCHEDULE_HEAD_FIELDS` fields.
pub(super) const SCHEDULE_HEAD_BYTES: u64 = 256;
pub(super) const SCHEDULE_HEAD_FIELDS: usize = 5;

// storage
/// The unit of the block count in file metadata.
pub(super) const BLOCK_BYTES: u64 = 512;
/// The flag of an open that gives an error when the last name of the path is a link.
pub(super) const NO_FOLLOW: i32 = OFlags::NOFOLLOW.bits().cast_signed();
pub(super) const PRIVATE_FILE_MODE: u32 = 0o600;
