//! The name, the limits and the default of each setting.

use std::time::Duration;

use super::rule::Limits;
use super::rule::ListOrder;
use super::rule::Minutes;
use super::rule::Route;
use super::rule::Seconds;
use super::rule::SecondsList;
use super::rule::Text;
use super::rule::Whole;
use crate::mailbox::MAILBOX_MESSAGES;
use crate::mailbox::RECEIPT_PAGE_ENTRIES as LARGEST_RECEIPT_PAGE_ENTRIES;
use crate::mailbox::REPEAT_TEXTS;
use crate::transport::claude;

// alert
pub(super) const OWNER_ALERT_DUTY: Text = Text {
    key:     "courier.alert.duty",
    default: "message-owner-notices",
};

// codex daemon
pub(super) const CODEX_QUEUE_TIMEOUT: Seconds = Seconds {
    key:     "queue_timeout_seconds",
    limits:  SHORTEST,
    default: Duration::from_secs(30),
};
pub(super) const CODEX_REQUEST_TIMEOUT: Seconds = Seconds {
    key:     "timeout_seconds",
    limits:  SHORTEST,
    default: Duration::from_secs(5),
};

// Codex servers
pub(super) const ALL_SERVERS_MEMORY_MIB: Whole = Whole {
    key:     "courier.codex.all_servers_memory_mib",
    limits:  Limits::between(1, u64::MAX / MIB),
    default: 544,
};
pub(super) const MIB: u64 = 1 << 20;
pub(super) const SERVER_MEMORY_MIB: Whole = Whole {
    key:     "courier.codex.server_memory_mib",
    limits:  Limits::between(1, u64::MAX / MIB),
    default: 128,
};
pub(super) const SERVER_MINUTES: Whole = Whole {
    key:     "courier.codex.server_minutes",
    limits:  Limits::between(1, u32::MAX as u64),
    default: 15,
};
pub(super) const SERVER_PAUSE_HOURS: Whole = Whole {
    key:     "courier.codex.server_pause_hours",
    limits:  Limits::between(1, 168),
    default: 6,
};

#[cfg(target_os = "linux")]
pub(crate) const SERVER_TASKS: u64 = 256;
pub(super) const SLICE_RESERVE_MIB: u64 = 32;

// delivery
pub(super) const ATTEMPT_READ_BYTES: Whole = Whole {
    key:     "courier.attempt.read_bytes",
    limits:  Limits::between(1, 2_097_152),
    default: 2_097_152,
};
pub(super) const DELIVERY_TIMEOUT: Seconds = Seconds {
    key:     "delivery_timeout",
    limits:  SHORTEST,
    default: Duration::from_secs(40),
};
pub(super) const REMOTE_TRANSPORT_TIMEOUT: Seconds = Seconds {
    key:     "remote_transport_seconds",
    limits:  SHORTEST,
    default: Duration::from_secs(30),
};
pub(super) const RETRY_DELAYS: SecondsList = SecondsList {
    key:     "courier.retry.delays_seconds",
    order:   ListOrder::Any,
    default: &[30, 60, 120],
};
pub(super) const URGENT_TOTAL: Seconds = Seconds {
    key:     "courier.urgent.total_seconds",
    limits:  Limits::between(1.0, 120.0),
    default: Duration::from_secs(30),
};

// files
/// The characters around a name and a value that are no part of them.
pub(super) const BLANKS: [char; 2] = [' ', '\t'];
pub(super) const CODEX_DAEMON_FILE: &str = "codex_daemon.conf";
/// The largest settings file that the reader accepts.
pub(super) const FILE_BYTES: usize = 64 * 1024;
/// More than the largest settings files and the largest zone file have together.
pub(super) const LOAD_BYTES: u64 = 1_048_576;
pub(super) const MACHINES_FILE: &str = "machines.conf";
pub(super) const REPEAT_FILE: &str = "send_repeat_guard.conf";
pub(crate) const SEND_FILE: &str = "send.conf";
pub(super) const ZONE_FILE: &str = "user_zone.conf";

// limits
/// The limits of a time that has no upper limit.
const SHORTEST: Limits<f64> = Limits::from(SHORTEST_SECONDS);
const SHORTEST_SECONDS: f64 = 0.001;

// log
pub(super) const LOG_FILES: Whole = Whole {
    key:     "courier.log.files",
    limits:  Limits::from(1),
    default: 4,
};
pub(super) const LOG_FILE_BYTES: Whole = Whole {
    key:     "courier.log.file_bytes",
    limits:  Limits::from(1),
    default: 1_048_576,
};
pub(super) const LOG_KEEP_DAYS: Whole = Whole {
    key:     "courier.log.keep_days",
    limits:  Limits::from(1),
    default: 7,
};

// machines
pub(super) const MACHINE_ALIASES: &str = "aliases";
pub(super) const PEER_CONNECT_TIMEOUT: Seconds = Seconds {
    key:     "peer.connect_seconds",
    limits:  Limits::between(1.0, 60.0),
    default: Duration::from_secs(5),
};

// mail
pub(super) const BATCH_BYTES: Whole = Whole {
    key:     "courier.batch.bytes",
    limits:  Limits::from(1),
    default: 32_768,
};
pub(super) const BATCH_MESSAGES: Whole = Whole {
    key:     "courier.batch.messages",
    limits:  Limits::between(1, LARGEST_BATCH_MESSAGES),
    default: LARGEST_BATCH_MESSAGES,
};
pub(super) const BODY_BYTES: Whole = Whole {
    key:     "courier.message.body_bytes",
    limits:  Limits::between(1, 16_384),
    default: 16_384,
};
/// The messages of the largest group that a delivery can have.
pub(super) const LARGEST_BATCH_MESSAGES: u64 = 32;
pub(super) const MAILBOX_ROUTINE_BYTES: Whole = Whole {
    key:     "courier.mailbox.routine_bytes",
    limits:  Limits::from(1),
    default: 2_097_152,
};
pub(super) const MAILBOX_ROUTINE_MESSAGES: Whole = Whole {
    key:     "courier.mailbox.routine_messages",
    limits:  Limits::between(1, MAILBOX_MESSAGES as u64),
    default: 256,
};
pub(super) const MAILBOX_URGENT_BYTES: Whole = Whole {
    key:     "courier.mailbox.urgent_bytes",
    limits:  Limits::from(1),
    default: 262_144,
};
pub(super) const MAILBOX_URGENT_MESSAGES: Whole = Whole {
    key:     "courier.mailbox.urgent_messages",
    limits:  Limits::between(1, MAILBOX_MESSAGES as u64),
    default: 8,
};
pub(super) const PRODUCER_QUIET: Minutes = Minutes {
    key:     "producer_batch_minutes",
    limits:  SHORTEST,
    default: 15.0,
};
pub(super) const SESSION_QUIET: Minutes = Minutes {
    key:     "session_batch_minutes",
    limits:  SHORTEST,
    default: 15.0,
};
pub(super) const TEMPORARY_EXPIRE_MINUTES: Whole = Whole {
    key:     "courier.temporary.expire_minutes",
    limits:  Limits::from(1),
    default: 15,
};

// receipts
pub(super) const RECEIPT_CHECK_AGES: SecondsList = SecondsList {
    key:     "courier.receipt.check_age_seconds",
    order:   ListOrder::Ascending,
    default: &[0, 30, 90, 300, 900],
};
pub(super) const RECEIPT_CHECK_BYTES: Whole = Whole {
    key:     "courier.receipt.check_bytes",
    limits:  Limits::from(SMALLEST_RECEIPT_CHECK),
    default: 1_048_576,
};
pub(super) const RECEIPT_CHECK_SECONDS: Whole = Whole {
    key:     "courier.receipt.check_seconds",
    limits:  Limits::from(1),
    default: 2,
};
pub(super) const RECEIPT_KEEP_HOURS: Whole = Whole {
    key:     "courier.receipt.keep_hours",
    limits:  Limits::from(1),
    default: 24,
};
pub(super) const RECEIPT_PAGES: Whole = Whole {
    key:     "courier.receipt.pages",
    limits:  Limits::from(1),
    default: 128,
};
pub(super) const RECEIPT_PAGE_BYTES: Whole = Whole {
    key:     "courier.receipt.page_bytes",
    limits:  Limits::from(1),
    default: 32_768,
};
pub(super) const RECEIPT_PAGE_ENTRIES: Whole = Whole {
    key:     "courier.receipt.page_entries",
    limits:  Limits::between(1, LARGEST_RECEIPT_PAGE_ENTRIES as u64),
    default: 64,
};
/// The minimum of `RECEIPT_CHECK_BYTES`. It is enough for a group of the default size in which JSON
/// escapes no character.
pub(crate) const SMALLEST_RECEIPT_CHECK: u64 = claude::smallest_check(BATCH_BYTES.default);

// recipient
pub(super) const SEARCH_INTERVAL: Whole = Whole {
    key:     "courier.recipient.search_interval_milliseconds",
    limits:  Limits::between(1, 1_000),
    default: 100,
};
pub(super) const SEARCH_TIME: Seconds = Seconds {
    key:     "courier.recipient.search_seconds",
    limits:  Limits::between(SHORTEST_SECONDS, 30.0),
    default: Duration::from_secs(2),
};

// repeats
pub(super) const RECEIVER_RATE_COUNT: Whole = Whole {
    key:     "receiver_rate_count",
    limits:  Limits::from(1),
    default: 100,
};
pub(super) const REPEAT_COUNT: Whole = Whole {
    key:     "repeat_count",
    limits:  Limits::from(3),
    default: 3,
};
pub(super) const REPEAT_KEYS: Whole = Whole {
    key:     "max_keys",
    limits:  Limits::between(1, REPEAT_TEXTS as u64),
    default: 256,
};
pub(super) const REPEAT_WINDOW_SECONDS: Whole = Whole {
    key:     "window_seconds",
    limits:  Limits::from(1),
    default: 1_800,
};

// routes
pub(super) const CLAUDE_ROUTE: Route = Route {
    key: "courier.route.claude",
};
pub(super) const CODEX_ROUTE: Route = Route {
    key: "courier.route.codex",
};

// wake
pub(super) const CLOCK_SKEW_SECONDS: Whole = Whole {
    key:     "courier.clock.skew_seconds",
    limits:  Limits::from(0),
    default: 5,
};
pub(super) const REPAIR_INTERVAL_SECONDS: Whole = Whole {
    key:     "courier.repair.interval_seconds",
    limits:  Limits::from(30),
    default: 300,
};
pub(super) const ROUTINE_SLOTS: Whole = Whole {
    key:     "courier.slots.routine",
    limits:  Limits::between(1, 8),
    default: 2,
};
pub(super) const TIMER_MACHINE: Text = Text {
    key:     "courier.timer.machine",
    default: "natedev",
};
pub(super) const URGENT_SLOTS: Whole = Whole {
    key:     "courier.slots.urgent",
    limits:  Limits::between(1, 8),
    default: 1,
};
pub(super) const WAKE_CLEANUP_ENTRIES: Whole = Whole {
    key:     "courier.wake.cleanup_entries",
    limits:  Limits::from(1),
    default: 64,
};
pub(super) const WAKE_CPU_SECONDS: Whole = Whole {
    key:     "courier.wake.cpu_seconds",
    limits:  Limits::from(1),
    default: 1,
};
pub(super) const WAKE_RETRY_DELAYS: SecondsList = SecondsList {
    key:     "courier.wake.retry_delays_seconds",
    order:   ListOrder::Geometric,
    default: &[30, 60, 120],
};

// zone
pub(super) const ZONE_NAME: &str = "zone";
