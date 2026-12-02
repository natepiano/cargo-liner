//! Named values of the style reader.

use std::time::Duration;

// blobs
/// The blobs read in parallel before their lines are written. It bounds the memory that waits
/// for stdout.
pub(crate) const BLOB_BATCH_SIZE: usize = 512;

// cache timing
pub(crate) const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const WAL_RETRY_INTERVAL: Duration = Duration::from_millis(10);

// command arguments
pub(crate) const CHECKOUT_FLAG: &str = "--checkout";
pub(crate) const COVERAGE_SUBCOMMAND: &str = "coverage";
/// The flag that names the user's answers on decision files for the declaration reading.
pub(crate) const FINDING_APPROVALS_FLAG: &str = "--approvals";
/// The flag that selects a base commit for finding footprint searches.
pub(crate) const FINDING_BASE_FLAG: &str = "--base";
pub(crate) const FINDING_RENAME_POLICY_FLAG: &str = "--rename-policy";
pub(crate) const FINDING_RULES_FLAG: &str = "--rules";
/// The subcommand argument that Cargo inserts.
pub(crate) const STYLE_SUBCOMMAND: &str = "style";
/// The flag that requests the binary and protocol versions.
pub(crate) const VERSION_FLAG: &str = "--version";

// declaration reading
/// The keywords that a type finding's item head can start with.
pub(crate) const ITEM_HEAD_KEYWORDS: [&str; 9] = [
    "fn", "struct", "enum", "union", "trait", "type", "const", "static", "mod",
];
/// The keywords of a module item that can own an impl or trait member.
pub(crate) const OWNER_KEYWORDS: [&str; 5] = ["struct", "enum", "union", "trait", "type"];

// enclosing items
pub(crate) const ITEMS: &[&str] = &[
    "fn",
    "struct",
    "enum",
    "union",
    "trait",
    "impl",
    "mod",
    "type",
    "const",
    "static",
    "macro_rules",
    "use",
    "extern",
];

// import resolution
pub(crate) const IMPORT_EXPANSION_LIMIT: usize = 32;

// ledger
pub(crate) const LEDGER_SCHEMA_VERSIONS: [i64; 3] = [47, 51, 52];

// lines
/// The line end that Python reads as one boundary, though both characters are boundaries.
pub(crate) const CARRIAGE_RETURN_LINE_FEED: [char; 2] = ['\r', '\n'];
/// The minimum sequence length for Python `SequenceMatcher` to omit popular lines.
pub(crate) const AUTOJUNK_MIN_LINES: usize = 200;
/// The divisor that Python `SequenceMatcher` uses to find popular lines.
pub(crate) const AUTOJUNK_POPULARITY_DIVISOR: usize = 100;

// module queries
/// The output fact name of each module site query.
pub(crate) const MODULE_SITES_FACT: &str = "module_sites";

// protocol
pub(crate) const FINDING_PROOF_REPLY_SCHEMA: u32 = 7;
pub(crate) const FINDING_REPLY_SCHEMA: u32 = 5;
/// The version of the request and reply shapes.
pub(crate) const PROTOCOL_VERSION: u32 = 1;

// python token reader
/// The words of the one attribute that gates an item to test builds.
pub(crate) const CFG_TEST_WORDS: [&str; 7] = ["#", "[", "cfg", "(", "test", ")", "]"];
/// The Python `PUNCTUATION` alternatives of two characters, in pattern order.
pub(crate) const PUNCTUATION_PAIRS: [[char; 2]; 9] = [
    [':', ':'],
    ['-', '>'],
    ['=', '>'],
    ['=', '='],
    ['!', '='],
    ['<', '='],
    ['>', '='],
    ['&', '&'],
    ['|', '|'],
];
/// The Python `PUNCTUATION` class of one character.
pub(crate) const PUNCTUATION_SINGLES: &str = "{}()[];:,.<>!&|+*/%=-?#@'$^~";
/// The token value that the Python reader gives a block comment with no end.
pub(crate) const UNTERMINATED_COMMENT: &str = "unterminated comment";

// revision display
pub(crate) const SHORT_COMMIT_WIDTH: usize = 7;
pub(crate) const SHORT_RULE_BLOB_WIDTH: usize = 8;

// rule components
pub(crate) const UNCOVERED: &str = "#uncovered";

// tip inputs
pub(crate) const IGNORE_FILES: [&str; 3] =
    [".claude/config/berth.toml", "rustfmt.toml", ".rustfmt.toml"];

// selection database
// A reading is often hundreds of kilobytes, so the table keeps its rowid: a seek in the small
// unique index then reads one reading. A WITHOUT ROWID table compared whole overflowing
// readings at each step of a seek, about ten readings for each lookup.
pub(crate) const CREATE_FACTS: &str = "CREATE TABLE IF NOT EXISTS blob_readings (
    blob_id TEXT NOT NULL,
    reader_version TEXT NOT NULL,
    reading TEXT NOT NULL,
    UNIQUE (blob_id, reader_version)
)";
pub(crate) const FACT_TABLE: &str = "blob_readings";
// The WITHOUT ROWID table of earlier programs. The store is derived, so its rows are dropped.
pub(crate) const DROP_OLD_FACT_TABLE: &str = "DROP TABLE IF EXISTS blob_facts";
pub(crate) const SELECT_FACT: &str =
    "SELECT reading FROM blob_readings WHERE blob_id = ?1 AND reader_version = ?2";
pub(crate) const INSERT_FACT: &str =
    "INSERT OR IGNORE INTO blob_readings (blob_id, reader_version, reading) VALUES (?1, ?2, ?3)";
/// How many reader versions keep their blob facts. The installed program and one branch build
/// share the store, and each version stores a full set of facts.
pub(crate) const KEPT_READER_VERSIONS: i64 = 2;
pub(crate) const CREATE_READER_VERSIONS: &str = "CREATE TABLE IF NOT EXISTS reader_versions (
    reader_version TEXT PRIMARY KEY,
    last_use INTEGER NOT NULL
) WITHOUT ROWID";
pub(crate) const SELECT_READER_VERSION: &str =
    "SELECT 1 FROM reader_versions WHERE reader_version = ?1";
// A counter orders the uses, so a clock change cannot reorder them.
pub(crate) const RECORD_READER_USE: &str = "INSERT INTO reader_versions (reader_version, last_use) \
     VALUES (?1, (SELECT coalesce(max(last_use), 0) + 1 FROM reader_versions)) \
     ON CONFLICT (reader_version) DO UPDATE SET last_use = excluded.last_use";
pub(crate) const FORGET_OLD_READER_VERSIONS: &str = "DELETE FROM reader_versions WHERE reader_version NOT IN \
     (SELECT reader_version FROM reader_versions ORDER BY last_use DESC LIMIT ?1)";
// This also removes the facts of a version that the table does not hold.
pub(crate) const DELETE_OLD_FACTS: &str = "DELETE FROM blob_readings WHERE reader_version NOT IN \
     (SELECT reader_version FROM reader_versions)";
pub(crate) const CREATE_MEMBERSHIP: &str = "CREATE TABLE IF NOT EXISTS membership_summaries (
    summary_key TEXT NOT NULL,
    program_version TEXT NOT NULL,
    membership TEXT NOT NULL,
    PRIMARY KEY (summary_key, program_version)
) WITHOUT ROWID";
pub(crate) const MEMBERSHIP_TABLE: &str = "membership_summaries";
pub(crate) const SELECT_TABLE: &str =
    "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1";
pub(crate) const SELECT_MEMBERSHIP: &str = "SELECT membership FROM membership_summaries \
     WHERE summary_key = ?1 AND program_version = ?2";
// A stored membership is a function of its key, so a new row may replace a damaged one.
pub(crate) const INSERT_MEMBERSHIP: &str = "INSERT OR REPLACE INTO membership_summaries \
     (summary_key, program_version, membership) VALUES (?1, ?2, ?3)";
// One row for each request shape, so that a new key replaces the old row and the table stays
// small. A large summary goes to overflow pages, so the table keeps its rowid.
pub(crate) const CREATE_CELLS: &str = "CREATE TABLE IF NOT EXISTS cell_summaries (
    request TEXT PRIMARY KEY,
    program_version TEXT NOT NULL,
    summary_key TEXT NOT NULL,
    commits TEXT NOT NULL,
    summary BLOB NOT NULL
)";
pub(crate) const CELL_TABLE: &str = "cell_summaries";
pub(crate) const SELECT_CELLS: &str = "SELECT commits, summary FROM cell_summaries \
     WHERE request = ?1 AND program_version = ?2 AND summary_key = ?3";
pub(crate) const INSERT_CELLS: &str = "INSERT OR REPLACE INTO cell_summaries \
     (request, program_version, summary_key, commits, summary) VALUES (?1, ?2, ?3, ?4, ?5)";

// One row for each unit, so that a new answer replaces the old one and the table stays small.
pub(crate) const CREATE_ANSWERS: &str = "CREATE TABLE IF NOT EXISTS next_answers (
    unit TEXT PRIMARY KEY,
    program_version TEXT NOT NULL,
    answer_key TEXT NOT NULL,
    commits TEXT NOT NULL,
    reads TEXT NOT NULL,
    reply BLOB NOT NULL
)";
pub(crate) const ANSWER_TABLE: &str = "next_answers";
pub(crate) const SELECT_ANSWER: &str = "SELECT commits, reads, reply FROM next_answers \
     WHERE unit = ?1 AND program_version = ?2 AND answer_key = ?3";
pub(crate) const INSERT_ANSWER: &str = "INSERT OR REPLACE INTO next_answers \
     (unit, program_version, answer_key, commits, reads, reply) VALUES (?1, ?2, ?3, ?4, ?5, ?6)";

// One row for each followed finding of a unit. A result is large, so the table keeps its rowid.
pub(crate) const CREATE_MEMOS: &str = "CREATE TABLE IF NOT EXISTS follow_memos (
    unit TEXT NOT NULL,
    finding_id TEXT NOT NULL,
    program_version TEXT NOT NULL,
    memo_key TEXT NOT NULL,
    tip TEXT NOT NULL,
    reads TEXT NOT NULL,
    result BLOB NOT NULL,
    PRIMARY KEY (unit, finding_id)
)";
pub(crate) const MEMO_SCHEMA_CURRENT: &str =
    "SELECT 1 FROM pragma_table_info('follow_memos') WHERE name = 'unit'";
pub(crate) const DROP_OLD_MEMO_TABLE: &str = "DROP TABLE IF EXISTS follow_memos";
// One row for each document, so that a new refs digest replaces the old row.
pub(crate) const CREATE_HISTORIES: &str = "CREATE TABLE IF NOT EXISTS document_histories (
    document TEXT PRIMARY KEY,
    program_version TEXT NOT NULL,
    refs TEXT NOT NULL,
    folders TEXT NOT NULL
)";
pub(crate) const HISTORY_TABLE: &str = "document_histories";
pub(crate) const SELECT_HISTORY: &str = "SELECT folders FROM document_histories \
     WHERE document = ?1 AND program_version = ?2 AND refs = ?3";
pub(crate) const INSERT_HISTORY: &str = "INSERT OR REPLACE INTO document_histories \
     (document, program_version, refs, folders) VALUES (?1, ?2, ?3, ?4)";
pub(crate) const SELECT_MEMOS: &str = "SELECT finding_id, memo_key, tip, reads, result FROM follow_memos \
     WHERE unit = ?1 AND program_version = ?2";
pub(crate) const SELECT_MEMO_IDS: &str = "SELECT finding_id FROM follow_memos WHERE unit = ?1";
pub(crate) const DELETE_MEMO: &str = "DELETE FROM follow_memos WHERE unit = ?1 AND finding_id = ?2";
pub(crate) const INSERT_MEMO: &str = "INSERT INTO follow_memos \
     (unit, finding_id, program_version, memo_key, tip, reads, result) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
     ON CONFLICT (unit, finding_id) DO UPDATE SET program_version = excluded.program_version, \
     memo_key = excluded.memo_key, tip = excluded.tip, reads = excluded.reads, result = excluded.result \
     WHERE (program_version, memo_key, tip, reads, result) IS NOT \
     (excluded.program_version, excluded.memo_key, excluded.tip, excluded.reads, excluded.result)";

pub(crate) const CREATE_CODE_IDENTITIES: &str = "CREATE TABLE IF NOT EXISTS blob_code_identities (
    blob_id TEXT NOT NULL,
    program_version TEXT NOT NULL,
    identity TEXT NOT NULL,
    PRIMARY KEY (blob_id, program_version)
) WITHOUT ROWID";
pub(crate) const CODE_IDENTITY_TABLE: &str = "blob_code_identities";
pub(crate) const SELECT_CODE_IDENTITY: &str = "SELECT identity FROM blob_code_identities \
     WHERE blob_id = ?1 AND program_version = ?2";
pub(crate) const INSERT_CODE_IDENTITY: &str = "INSERT OR REPLACE INTO blob_code_identities \
     (blob_id, program_version, identity) VALUES (?1, ?2, ?3)";
