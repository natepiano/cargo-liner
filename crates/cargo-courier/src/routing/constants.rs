//! Names and limits of the routing index.

use std::time::Duration;

use crate::bounded::json_shape::ShapeLimits;
use crate::cli::arguments::OptionForm;

// command line
pub(super) const BUILD: &str = "build";
pub(super) const BUILD_COMMAND: &str = "staff-index build";
pub(super) const BUILD_OPTIONS: [(&str, OptionForm); 2] = [
    (OUT_OPTION, OptionForm::Value),
    (STAFF_OPTION, OptionForm::Value),
];
pub(super) const LOOKUP: &str = "lookup";
pub(super) const LOOKUP_COMMAND: &str = "staff-index lookup";
pub(super) const OUT_OPTION: &str = "--out";
pub(super) const STAFF_OPTION: &str = "--staff";

// index
/// The largest block that a build writes and a lookup reads.
pub(super) const BLOCK_BYTES: usize = 49_152;
/// The readings of the staff record that one build does before it stops.
pub(super) const BUILD_TRIES: usize = 3;
/// The smallest number of blocks. The checksum of a key selects one block.
pub(super) const FEWEST_BLOCKS: usize = 16;
/// The header has this length, with spaces after its JSON text.
pub(super) const HEADER_BYTES: usize = 4_096;
/// The first bytes of the index, because the layout is the first field of its header.
pub(super) const HEADER_START: &[u8] = br#"{"layout":"#;
/// The name of the index in the folder of the staff record.
pub(super) const INDEX_FILE: &str = "staff.index.json";
pub(super) const INDEX_MODE: u32 = 0o600;
pub(super) const LAYOUT: u64 = 1;
/// The wait before the next try to lock the folder of the index.
pub(super) const LOCK_RETRY: Duration = Duration::from_millis(2);
/// The largest number of blocks. The ranges of more blocks do not fit the header.
pub(super) const MOST_BLOCKS: usize = 128;
/// The largest staff record that a build reads. The read limit of an attempt does not apply to it.
pub(super) const RECORD_BYTES: usize = 16_777_216;
/// The largest staff row that a build accepts and a lookup reads.
pub(super) const ROW_BYTES: usize = 16_384;
pub(super) const ROW_LIMITS: ShapeLimits = ShapeLimits {
    bytes:  ROW_BYTES,
    depth:  16,
    values: 1_024,
};
/// The rows that a build keeps for one key. A second row makes the key ambiguous. A conversation
/// has this number for each agent family, because the family is not in its key.
pub(super) const ROWS_PER_KEY: usize = 8;
/// A build doubles the number of blocks while a block is larger.
pub(super) const SPLIT_BYTES: usize = BLOCK_BYTES / 2;

// sender
/// The variable with the ID of the Codex conversation that started the command.
pub(super) const CODEX_THREAD: &str = "CODEX_THREAD_ID";
/// The parent processes that can have the session record of the sender.
pub(super) const PARENT_STEPS: usize = 32;
/// The processes that have no parent. The system gives `0` as the parent of the first process.
pub(super) const TOP_PROCESSES: [u32; 2] = [0, 1];

// staff record
pub(super) const CLAUDE_DELIVERY: &str = "claude-delivery";
/// The start of the folder name of a Claude account.
pub(super) const CLAUDE_FOLDER: &str = ".claude";
pub(super) const CODEX_DELIVERY: &str = "codex-delivery";
/// The start of the folder name of a Codex account.
pub(super) const CODEX_FOLDER: &str = ".codex";
/// The kinds that direct other members.
pub(super) const DIRECTOR_KINDS: [&str; 3] = [PRODUCER, "showrunner", "unit"];
pub(super) const PRODUCER: &str = "producer";
/// The one known form of the staff record.
pub(super) const STAFF_SCHEMA: u64 = 2;
pub(super) const TEST_KIND_PREFIX: &str = "test_";
/// The director of a worker delivers its messages.
pub(super) const WORKER: &str = "worker";
