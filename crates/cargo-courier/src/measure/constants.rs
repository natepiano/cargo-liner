//! The names and the numbers of the scenarios.

use std::ops::Range;
use std::time::Duration;

use rustix::process::Signal;

use super::peers::BUILDER;
use crate::cli::Command;
use crate::cli::arguments::OptionForm;
use crate::prompt::RECORD;
use crate::routing::BUILD;
use crate::transport::claude::SEND_PLACES;
use crate::wake::constants::MAILBOX_OPTION;

// command line
/// The first word of the helper process. The help does not show it.
pub(super) const CHILD: &str = "child";
/// The mark between the words of the helper and those of the measured command.
pub(super) const COMMAND_MARK: &str = "--";
pub(super) const OPTIONS: [(&str, OptionForm); 2] =
    [(OUT, OptionForm::Value), (RUNS, OptionForm::Value)];
pub(super) const OUT: &str = "--out";
pub(super) const RUNS: &str = "--runs";

// commands
pub(super) const HOOK_CHECK: &str = Command::HookCheck.word();
pub(super) const LISTEN: &str = Command::Listen.word();
pub(super) const MEASURE: &str = Command::Measure.word();
pub(super) const PROMPT_RECORD: [&str; 2] = [Command::Prompt.word(), RECORD];
pub(super) const REPAIR: &str = Command::Repair.word();
pub(super) const RESTORE: &str = Command::Restore.word();
pub(super) const SEND: &str = Command::Send.word();
/// The name of a `send` with an urgent message.
pub(super) const SEND_URGENT: &str = "send urgent";
pub(super) const STAFF_INDEX_BUILD: [&str; 2] = [Command::StaffIndex.word(), BUILD];
pub(super) const STATUS: &str = Command::Status.word();
/// The words of a pass over the mailbox of builder.
pub(super) const WAKE: [&str; 3] = [Command::Wake.word(), MAILBOX_OPTION, BUILDER];

// delivery
pub(super) const ONE_MESSAGE: &str = "one message";

// fixture
/// The staff name of builder.
pub(super) const BUILDER_NAME: &str = "builder";
/// The Codex conversation of a sender. Urgent mail from it to a Claude conversation goes through
/// the mailbox.
pub(super) const CODEX_CONVERSATION: &str = "c-1";
/// The account folder below the runtime folder of the private machine.
pub(super) const CODEX_HOME: &str = ".codex";
/// The history record for the start of a Codex turn.
pub(super) const CODEX_STARTED: &str =
    include_str!("../../tests/fixtures/codex_history/started.jsonl");
/// The staff name of the member that delivers mail.
pub(super) const COURIER_NAME: &str = "courier";
/// The conversation that holds the duty of the Claude delivery.
pub(super) const COURIER_SESSION: &str = "00000000-0000-4000-8000-000000000006";
/// The conversation and the turn of a prompt that a mailbox holds.
pub(super) const HELD_PROMPT: &str = "00000000-0000-4000-8000-000000000009";
/// The mailbox of planner.
pub(super) const PLANNER: &str = "staff-s00000000004";
/// The staff name of planner.
pub(super) const PLANNER_NAME: &str = "planner";
/// The conversation of planner, in the form of the option `--native`.
pub(super) const PLANNER_NATIVE_ID: &str = "session:00000000-0000-4000-8000-000000000004";
/// The conversation of builder, which gets the messages of the Claude route.
pub(super) const RECIPIENT_SESSION: &str = "00000000-0000-4000-8000-000000000001";
/// The mailbox of sleeper, which is paused.
pub(super) const SLEEPER: &str = "staff-s00000000008";
/// The staff name of sleeper.
pub(super) const SLEEPER_NAME: &str = "sleeper";
/// The staff name of the sender of mail to planner and builder.
pub(super) const TESTER_NAME: &str = "tester";

// folder
/// The records of the helper processes, below the folder of a machine.
pub(super) const RECORDS_FOLDER: &str = "records";
/// One digit keeps the length of the socket paths the same for all runs.
pub(super) const RUNTIME_DIGITS: Range<u8> = 0..10;
/// The longest socket suffix is `/cargo-courier/<32 hexadecimal digits>/req`.
pub(super) const SOCKET_SUFFIX_BYTES: usize = 51;
/// The words of each call of a timer program, below the folder of a machine.
pub(super) const TIMER_CALLS: &str = "timer-calls";

// hook input
/// The longest form of a character of one byte in JSON.
pub(super) const HOOK_CHARACTER: &str = r"\u0061";
/// The text before the message of a tool call that is not a request of the program.
pub(super) const HOOK_HEAD: &str = r#"{"session_id":"c-1","hook_event_name":"PreToolUse","tool_name":"SendMessage","tool_input":{"to":"builder","message":""#;
/// The text after that message.
pub(super) const HOOK_TAIL: &str = r#""}}"#;

// limits
/// The largest memory that a refused JSON text can add.
pub(super) const ADDED_PEAK_BYTES: u64 = 4_194_304;
/// The largest number of bytes that a refused HTTP message can add to the reads of `send`. It is
/// half of `MESSAGE_BYTES`, where a command that ignores the declared length stops its read.
pub(super) const ADDED_READ_BYTES: u64 = SENT_BODY_BYTES as u64 / 4;
/// The largest distance between the cursor and the limit of a check that used all its bytes. The
/// transcript has one small record before the message, and the check ends at a whole record.
pub(super) const CURSOR_DISTANCE: u64 = 64;
/// An allowance that pays for the delivery of one short message. The transcript of
/// `Recording::Queued` has more bytes, so the first check uses all bytes that it can have.
pub(super) const DELIVERY_BYTES: u64 = 524_288;
/// More values than `SCHEDULE_LIMITS` accepts.
pub(super) const JSON_VALUES: usize = 10_000;
/// The time of one receipt check in a case. It is much longer than the check needs, so the check
/// stops at its byte limit on a slow machine too.
pub(super) const LARGE_CHECK_SECONDS: u64 = 60;
/// The length that an HTTP message declares.
pub(super) const LARGE_LENGTH: u64 = 1_260_000_000;
/// The allowance of a `receive` request that ends during the lookup of the recipient.
pub(super) const LOOKUP_BYTES: u64 = 4_096;
/// The part of the body that an HTTP message with `LARGE_LENGTH` sends.
pub(super) const SENT_BODY_BYTES: usize = 131_072;

// listen-idle and listen-short
pub(super) const IDLE_TIME: Duration = Duration::from_secs(60);
/// The last message comes after the first removal of the send limit.
pub(super) const SHORT_WAKES: u32 = SEND_PLACES + 1;
pub(super) const WAKES: u32 = 100;

// process
/// The bytes in one unit of the memory in `/proc`.
pub(super) const KIBIBYTE: u64 = 1_024;
/// The bytes in one unit of `Usage::max_rss`.
pub(super) const PEAK_UNIT: u64 = if cfg!(target_os = "macos") {
    1
} else {
    KIBIBYTE
};
#[cfg(target_os = "linux")]
pub(super) const SELF_IO: &str = "/proc/self/io";
#[cfg(target_os = "linux")]
pub(super) const SELF_STATUS: &str = "/proc/self/status";
/// The helper reports this code when the timer stops the wake.
pub(super) const KILLED_STATUS: i32 = SIGNAL_STATUS_BASE + Signal::KILL.as_raw();
/// The exit code that a shell gives for a signal is this number and the number of the signal.
pub(super) const SIGNAL_STATUS_BASE: i32 = 128;
/// The type of a file system that has its files in memory only.
#[cfg(target_os = "linux")]
pub(super) const TMPFS_MAGIC: i64 = 0x0102_1994;

// removal
/// A process ID that no process has. It is above the largest one of the system.
pub(super) const ABSENT_PROCESS: u32 = 4_194_305;
/// The age of a temporary file that the cleanup removes. The default of
/// `courier.temporary.expire_minutes` is shorter.
pub(super) const EXPIRED_AGE: Duration = Duration::from_secs(3_600);
/// More entries than the default of `courier.wake.cleanup_entries`, which is 64.
pub(super) const EXPIRED_ENTRIES: u32 = 69;
/// The system can give the timer another parent before the script starts.
/// Use the system search path because the fixture has only its own programs.
#[cfg(target_os = "linux")]
pub(super) const CHECK_WAKE: &str =
    r#"printf '%s\000' "$@" | command -p cmp -s - "/proc/$parent/cmdline" || exit 0"#;
#[cfg(target_os = "macos")]
pub(super) const CHECK_WAKE: &str = r#"actual=$(command -p ps -ww -p "$parent" -o command=) || exit 0
[ -n "$actual" ] && [ "$actual" = "$*" ] || exit 0"#;
/// A time that is over.
pub(super) const PAST: &str = "2026-01-01T00:00:00Z";

// report
pub(super) const FACT_TABLE_HEAD: &str = "\
| Result | Number |
| --- | ---: |
";
pub(super) const GROUP_TABLE_HEAD: &str = "\
| Commands | Number | Longest | Largest CPU | Largest Read | Largest Written | Largest Peak | CPU of all | Read of all | Written of all |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
";
pub(super) const MEMORY_TABLE_HEAD: &str = "\
| Memory of `listen` | Resident | Added | In swap |
| --- | ---: | ---: | ---: |
";
pub(super) const REPORT_JSON: &str = "report.json";
/// What a reader of the table must know about the numbers.
pub(super) const REPORT_NOTES: &str = "\
Each time is in microseconds, and each amount of memory or data is in bytes.
`Read` and `Written` are the counts of the system. They have no bytes that the program took from a \
socket.
`Counted` is the count of the readers of the program, which has the bytes from a socket too. The \
text of `--text` is in it, although the system reads nothing for it. The header of `receive` \
counts at its reader and not at the pipe.
`Started` is the number of processes that the command started. The timer programs of a private \
machine are small fixtures that start no timer, so the times and the memory of the real ones are \
not in the report.
The `Floor` is the peak of the helper process before it starts the command. On Linux, the `Peak` \
starts at about the `Floor`, so a `Peak` near it does not show how much less the command used. It \
can be a little below the `Floor`. On macOS, the `Peak` does not include the `Floor`.
In a sum, the `Peak` is the largest one.
A sum with an incomplete part is incomplete.
The times of a delivery are those of the program only, because no model has a part in them.
The time of the first input ends at the approved request, before the command writes the message to \
the recipient.
";
pub(super) const REPORT_TABLE: &str = "report.md";
pub(super) const STORAGE_TABLE_HEAD: &str = "\
| Part of the mailbox | Files | Length | Largest file | On the disk |
| --- | ---: | ---: | ---: | ---: |
";
pub(super) const TABLE_HEAD: &str = "\
| Command | End | Elapsed | User CPU | System CPU | Peak | Floor | Read | Written | Counted | Started |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
";

// settings
/// Slow file calls must not make two receipt checks due at one time.
/// Keep receipts past the last check and all retry delays.
pub(super) const CHECK_AGES: &str = "courier.receipt.check_age_seconds=0 1000000 2000000 3000000 4000000\n\
    courier.receipt.keep_hours=1200\n";
pub(super) const CLAUDE_ON: &str = "courier.route.claude=on\n";
/// The Codex route with the default time limits.
pub(super) const CODEX_ON: &str = "courier.route.codex=on\n";
/// The Codex route with a quiet period of 60 milliseconds.
pub(super) const CODEX_SHORT_QUIET: &str = "courier.route.codex=on\nsession_batch_minutes=0.001\n";
/// Keep routine mail pending while slow file calls delay the next command.
pub(super) const LONG_QUIET: &str = "producer_batch_minutes=20000\nsession_batch_minutes=20000\n";
/// The Claude route with a quiet period of 60 milliseconds.
pub(super) const SHORT_QUIET: &str = "courier.route.claude=on\nsession_batch_minutes=0.001\n";
/// The Claude route with a deadline of 1 second for urgent mail.
pub(super) const SHORT_URGENT: &str =
    "courier.route.claude=on\nsize.short.seconds=1\nsize.fast.seconds=8\n";

// steps
pub(super) const COLD_START: &str = "cold start";
/// The names of two passes over a mailbox whose recipient is not live.
pub(super) const EACH_WAKE: [&str; 2] = ["the first wake", "the second wake"];
pub(super) const EXHAUSTED_CHECK: &str = "the check with too few bytes left";
pub(super) const FIRST_CHECK: &str = "the first check";
pub(super) const LAST_CHECK: &str = "the last check";
/// The name of the fact with the size of the long Codex notice and its headers.
pub(super) const LONG_NOTICE_FACT: &str = "long notice bytes";
pub(super) const SECOND_CHECK: &str = "the second check";
/// The name of the command that sends the long Codex message.
pub(super) const SEND_LONG_TEXT: &str = "send long text";
/// The name of the command that sends the short Codex message.
pub(super) const SEND_SHORT_TEXT: &str = "send short text";
pub(super) const SEND_WITH_LARGE_MESSAGE: &str = "send with a large message";
pub(super) const SEND_WITHOUT_LARGE_MESSAGE: &str = "send without a large message";
/// The name of the fact with the size of the short Codex notice and its headers.
pub(super) const SHORT_NOTICE_FACT: &str = "short notice bytes";
pub(super) const STATUS_WITH_MANY_VALUES: &str = "status with too many values";
pub(super) const STATUS_WITH_NO_VALUE: &str = "status with no value";
pub(super) const WARM_START: &str = "warm start";

// storage
/// The routine batches of one recipient in one day, one for each quarter of an hour.
pub(super) const DAY_BATCHES: u32 = 96;
pub(super) const DAY_HOURS: u32 = 24;
/// The time that the fixture recipient needs for one message.
pub(super) const DELIVERY_DELAY: Duration = Duration::from_millis(25);
/// The mailboxes that are due at one time.
pub(super) const DUE_MAILBOXES: u32 = 20;
/// The number of held prompts in the mailbox-full scenario.
pub(super) const HELD_PROMPTS: usize = 64;
/// The threads that prepare the mailboxes of a scenario.
pub(super) const PREPARING_THREADS: usize = 8;
pub(super) const RESTORED_MAILBOXES: u32 = 130;
pub(super) const TRAFFIC_MAILBOXES: u32 = 8;
/// The routine messages of one mailbox in one hour. They come in one batch.
pub(super) const TRAFFIC_MESSAGES: u32 = 4;

// text
/// The text that fills a message to its size.
pub(super) const FILL: &str = "a";
/// A full mailbox has at most one tenth of its routine bytes free.
pub(super) const TENTHS_PER_WHOLE: u64 = 10;
/// The number of fill bytes in each routine message. The schedule also counts the other fields.
pub(super) const FULL_ROUTINE_TEXT_BYTES: usize = 7_400;
/// The two texts of a group. Together they have 30,720 bytes, which is below the default of
/// `courier.batch.bytes`. The report gives the size of their notice, which also has the lines of
/// the program.
pub(super) const GROUP_TEXT_BYTES: [usize; 2] = [16_384, 14_336];
pub(super) const LARGE_TEXT_BYTES: usize = 16_384;
/// The error text of a read allowance that is used.
pub(super) const NO_BYTES_LEFT: &str = "0 bytes are left";
/// The text of a message whose size is not important.
pub(super) const SHORT_TEXT: &str = "text";
pub(super) const SMALL_TEXT_BYTES: usize = 512;

// time
/// Longer than the quiet period of both `SHORT_QUIET` and `CODEX_SHORT_QUIET`.
pub(super) const QUIET_WAIT: Duration = Duration::from_millis(100);
/// The time between two looks at the calls of the timer programs.
pub(super) const TIMER_INTERVAL: Duration = Duration::from_millis(1);
