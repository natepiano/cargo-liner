//! The decision of `send` for one message. Both routes are off, except where a test sets one on.

#[path = "support/claude_faults.rs"]
mod claude_faults;
#[path = "support/claude_peers.rs"]
mod claude_peers;
#[path = "support/claude_recording.rs"]
mod claude_recording;
#[path = "support/folder.rs"]
mod folder;
#[path = "support/live_process.rs"]
mod live_process;
#[path = "support/machine.rs"]
mod machine;
#[path = "support/mark_names.rs"]
mod mark_names;
#[path = "support/recorded_machine.rs"]
mod recorded_machine;
#[path = "support/recorders.rs"]
mod recorders;
#[path = "support/running_command.rs"]
mod running_command;
#[path = "support/staff_record.rs"]
mod staff_record;
#[path = "support/temporary_machine.rs"]
mod temporary_machine;
#[path = "support/tree.rs"]
mod tree;
#[path = "support/two_machines.rs"]
mod two_machines;

use std::fs;
use std::fs::File;
use std::io;
use std::io::ErrorKind;
use std::io::Read;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Output;
use std::process::Stdio;
use std::str;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use claude_peers::ClaudePeers;
use claude_peers::Scene;
use claude_recording::Recording;
use jiff::Timestamp;
use machine::BUILDER;
use machine::Machine;
use machine::SYSTEMCTL;
use machine::SYSTEMD_RUN;
use machine::THERE;
use mark_names::DIRECT_FAILURES;
use mark_names::MACHINE_FAILURES;
use mark_names::SESSION_RECORDS;
use serde_json::Value;
use serde_json::json;
use staff_record::OWNER_DUTY;
use staff_record::set_duties;
use temporary_machine::TemporaryMachine;
use two_machines::Connection;
use two_machines::SSH;
use two_machines::STAFF_INDEX;
use two_machines::TwoMachines;
use uuid::Uuid;

/// The first word and its text, and then the handoff, the state and the action. An absent line is
/// `None`.
type Lines<'a> = ([&'a str; 2], [Option<&'a str>; 3]);

/// Makes the command that sends an urgent text to builder.
type UrgentCommand = fn(&Machine, &str) -> Command;

/// The default of `courier.attempt.read_bytes`, which is also its largest value.
const ATTEMPT_READ_BYTES: usize = 2_097_152;
const BUILDER_SESSION: &str = "00000000-0000-4000-8000-000000000001";
const CLAUDE_ON: &str = "courier.route.claude=on\n";
const CODEX_THREAD: &str = "CODEX_THREAD_ID";
const UNLISTED: &str = "session:00000000-0000-4000-8000-000000000099";
const COURIER_SESSION: &str = "00000000-0000-4000-8000-000000000006";
const HAS_MESSAGE: Lines<'static> = (
    ["KEPT", "the mailbox has the message"],
    [None, Some("saved"), None],
);
/// The length that a refused HTTP message declares.
const LARGE_LENGTH: u64 = 1_260_000_000;
/// The log of the results below the folder of the state.
const LOG_FILE: &str = "cargo-courier/log/courier.jsonl";
/// The Claude route with one slot for urgent mail.
const ONE_SLOT: &str = "courier.route.claude=on\ncourier.slots.urgent=1\n";
/// Each first word that the command prints, with its exit code and its possible states. These are
/// the rules of the programs that read the result. `SENT` alone does not prove a record, so each
/// test of an arrival also requires the state.
const OUTCOMES: [(&str, i32, &[&str]); 6] = [
    ("FAILED", 3, &["failed"]),
    ("HELD", 4, &[]),
    ("KEPT", 0, &["saved", "submitted"]),
    ("PENDING", 5, &["uncertain", "unknown"]),
    ("REFUSED", 2, &[]),
    ("SENT", 0, &["confirmed", "submitted"]),
];
const PLANNER: &str = "staff-s00000000004";
const PROGRAM: &str = env!("CARGO_BIN_EXE_cargo-courier");
const READER: &str = "staff-s00000000007";
const RECORDED: Lines<'static> = (
    ["SENT", "the recipient recorded the message"],
    [None, Some("confirmed"), None],
);
/// The folder of the send limit below the folder of the state.
const SEND_LIMIT: &str = "cargo-courier/send_limit";
/// The part of the body that a message with `LARGE_LENGTH` sends.
const SENT_BODY_BYTES: usize = 131_072;
const SLEEPER: &str = "staff-s00000000008";
const SLOTS: &str = "cargo-courier/slots";
/// The smallest value that the program accepts for `courier.receipt.check_bytes`. It comes from the
/// default of `courier.batch.bytes`, and the README names it.
const SMALLEST_CHECK_BYTES: u64 = 147_466;
/// The cause when the session records are above the limit of one search.
const TOO_MANY_RECORD_BYTES: &str = "the session records have more than 131072 bytes";
const TRIED_AGAIN: Lines<'static> = (
    ["KEPT", "saved; the mailbox tries again"],
    [None, Some("saved"), None],
);
/// The text of a direct message that no record can have.
const UNPROVEN_TEXT: &str = "private words";
const WAITS: &str = "waits.conf";
const MISSING_FAST: &str = "waits.conf: size.fast.seconds: the setting is missing";

enum CopyRoute {
    Stored,
    Direct,
}

enum InitialRecord {
    Missing,
    Damaged(&'static str),
}

enum CountFailure {
    RecordFolder,
    Stopped,
    NoTimers,
    Busy,
}

enum MailboxBeforeSend {
    RecordFolder,
    Stopped(tree::Tree),
    Absent,
    Locked(File),
}

/// The lines that the command prints. An absent line is `None`.
#[derive(Debug)]
struct SendResult {
    outcome: String,
    detail:  String,
    handoff: Option<String>,
    id:      Option<String>,
    state:   Option<String>,
    action:  Option<String>,
}

impl SendResult {
    /// Reads the lines in their fixed order. Another line, a wrong exit code or a wrong state
    /// fails the test.
    fn read(output: &Output) -> io::Result<Self> {
        let unknown = || io::Error::other(format!("no result: {output:?}"));
        let text = str::from_utf8(&output.stdout).map_err(io::Error::other)?;
        let mut lines = text
            .strip_suffix('\n')
            .unwrap_or(text)
            .split('\n')
            .peekable();
        let first = lines.next().unwrap_or_default();
        let (outcome, detail) = first.split_once(": ").ok_or_else(unknown)?;
        let (_, code, states) = OUTCOMES
            .iter()
            .find(|(word, ..)| *word == outcome)
            .ok_or_else(unknown)?;
        assert_eq!(output.status.code(), Some(*code), "{output:?}");

        let mut take = |prefix: &str| {
            lines
                .next_if(|line| line.starts_with(prefix))
                .and_then(|line| line.strip_prefix(prefix))
                .map(str::to_owned)
        };
        let result = Self {
            outcome: outcome.to_owned(),
            detail:  detail.to_owned(),
            handoff: take("SEND_HANDOFF: "),
            id:      take("SEND_ID: "),
            state:   take("SEND_STATE: "),
            action:  take("SEND_ACTION: "),
        };
        assert_eq!(lines.next(), None, "{text}");
        assert!(
            result
                .handoff
                .as_deref()
                .is_none_or(|handoff| ["batch", "resume"].contains(&handoff)),
            "{text}"
        );
        // Only a result with no state list has no state.
        assert!(
            result
                .state
                .as_deref()
                .map_or(states.is_empty(), |state| states.contains(&state)),
            "{text}"
        );
        // Only a refusal can have no ID.
        assert!(
            result
                .id
                .as_deref()
                .map_or(outcome == "REFUSED", |id| Uuid::parse_str(id).is_ok()),
            "{text}"
        );
        Ok(result)
    }

    fn assert(&self, lines: Lines<'_>) {
        assert_eq!(
            (
                [self.outcome.as_str(), self.detail.as_str()],
                [
                    self.handoff.as_deref(),
                    self.state.as_deref(),
                    self.action.as_deref(),
                ],
            ),
            lines
        );
    }
}

/// The machine of each staff member with its index and with `settings`. It records each call of
/// the service manager and starts no timer.
fn machine(settings: &str) -> io::Result<TemporaryMachine> {
    recorded_machine::new(PROGRAM, settings)
}

/// The Claude route with the fewest bytes that the settings can give to one attempt.
fn fewest_bytes() -> String {
    format!(
        "{CLAUDE_ON}courier.receipt.check_bytes={SMALLEST_CHECK_BYTES}\n\
         courier.attempt.read_bytes={SMALLEST_CHECK_BYTES}\n"
    )
}

/// Sends `text` to `recipient` from a sender with no conversation.
fn send(
    machine: &Machine,
    recipient: &str,
    text: &str,
    options: &[&str],
) -> io::Result<SendResult> {
    let words = [
        "send", "--from", "tester", "--to", recipient, "--text", text,
    ];
    SendResult::read(&machine.run(&[&words[..], options].concat(), b"")?)
}

/// An ID whose time is `time` after 1970.
fn id_of(time: Duration) -> io::Result<String> {
    let milliseconds = u64::try_from(time.as_millis()).map_err(io::Error::other)?;
    let id = uuid::Builder::from_unix_timestamp_millis(milliseconds, &[7; 10]).into_uuid();
    Ok(id.to_string())
}

/// The command that sends the urgent `text` to builder from the conversation of the caller.
fn urgent(machine: &Machine, text: &str) -> Command { urgent_to(machine, "builder", text) }

fn urgent_to(machine: &Machine, recipient: &str, text: &str) -> Command {
    let mut command = machine.command(&["send", "--to", recipient, "--urgent", "--text", text]);
    command.stdin(Stdio::null());
    command
}

/// The same from a Codex conversation.
fn urgent_from_codex(machine: &Machine, text: &str) -> Command {
    let mut command = urgent(machine, text);
    command.env(CODEX_THREAD, "c-1");
    command
}

/// Show the command time if the alert misses its deadline.
fn owner_alert(machine: &Machine, start: Instant) -> io::Result<Value> {
    let time = start.elapsed();
    let alerts = machine.pending(READER)?.len();
    assert_eq!(alerts, 1, "the commands took {time:?}");
    only_message(machine, READER)
}

/// The Courier and builder on `machine`. This process is then a Claude conversation.
fn peers(machine: &Machine) -> io::Result<ClaudePeers<'_>> {
    ClaudePeers::start(Scene {
        command:   Box::new(|words| machine.command(words)),
        home:      machine.root(),
        runtime:   machine.runtime(),
        courier:   COURIER_SESSION,
        recipient: BUILDER_SESSION,
    })
}

/// Runs `command` while `peers` deliver its message, and gives its result and the text that
/// arrived.
fn send_through(
    peers: &ClaudePeers<'_>,
    command: Command,
    recording: Recording,
) -> io::Result<(SendResult, String)> {
    let (output, text) =
        running_command::output_during(command, || peers.deliver_next(recording, || {}))?;
    Ok((SendResult::read(&output)?, text))
}

/// The file holds the slot until it closes.
fn take_slot(machine: &Machine, name: &str) -> io::Result<File> {
    let slots = machine.state().join(SLOTS);
    fs::create_dir_all(&slots)?;
    let slot = File::create(slots.join(name))?;
    slot.try_lock()?;
    Ok(slot)
}

/// A machine with one free urgent slot. Reader has urgent mail and waits for that slot, because it
/// was in use.
fn machine_with_waiting_reader() -> io::Result<TemporaryMachine> {
    let machine = machine(ONE_SLOT)?;
    let _slot = take_slot(&machine, "urgent-1.lock")?;
    send(&machine, "reader", "first", &["--urgent"])?.assert(TRIED_AGAIN);
    assert_wakes(&machine, READER, 2)?;
    Ok(machine)
}

/// Makes the start of each timer write `record` as the staff record. An admission starts its timer
/// after the first lookup of the recipient and before the message has its file.
fn change_staff_at_wake(machine: &Machine, record: &str) -> io::Result<()> {
    let staff = machine.staff_file();
    machine.add_recorder(
        SYSTEMD_RUN,
        &format!("printf '%s' '{record}' > '{}'\n", staff.display()),
    )
}

/// A file of the mailbox `mailbox`.
fn stored(machine: &Machine, mailbox: &str, file: &str) -> io::Result<Value> {
    read_json(&machine.mailbox(mailbox).join(file))
}

fn read_json(path: &Path) -> io::Result<Value> { Ok(serde_json::from_slice(&fs::read(path)?)?) }

/// The names of the marks of the alerts, first those of the recipients.
fn alert_marks(machine: &Machine) -> io::Result<[Vec<String>; 2]> {
    let names = |folder: &str| -> io::Result<Vec<String>> {
        let path = machine.state().join("cargo-courier").join(folder);
        if !path.exists() {
            return Ok(Vec::new());
        }
        fs::read_dir(path)?
            .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
            .collect()
    };
    Ok([names(DIRECT_FAILURES)?, names(MACHINE_FAILURES)?])
}

/// The one waiting message of the mailbox `mailbox`.
fn only_message(machine: &Machine, mailbox: &str) -> io::Result<Value> {
    let files = machine.pending(mailbox)?;
    assert_eq!(files.len(), 1, "{files:?}");
    read_json(&files[0])
}

/// The last line of the log.
fn last_event(machine: &Machine) -> io::Result<Value> {
    let log = fs::read_to_string(machine.state().join(LOG_FILE))?;
    Ok(serde_json::from_str(
        log.lines().last().unwrap_or_default(),
    )?)
}

/// The time of the next delivery in the mailbox `mailbox`.
fn deadline(machine: &Machine, mailbox: &str) -> io::Result<String> {
    let schedule = stored(machine, mailbox, "schedule.json")?;
    let deadline = schedule["deadlines"]["delivery"].as_str();
    Ok(deadline.unwrap_or_default().to_owned())
}

/// The text of a result for mail that is due at `deadline`. The machine has no zone setting.
fn due(deadline: &str) -> String {
    let minute: String = deadline.chars().take("2026-01-01T00:00".len()).collect();
    format!("saved; due {} UTC", minute.replace('T', " "))
}

/// The time since 1970 in the unit of a stored time.
fn now() -> io::Result<Duration> {
    let since_1970 = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?;
    Ok(Duration::from_micros(micros(since_1970.as_micros())?))
}

fn micros(count: impl TryInto<u64>) -> io::Result<u64> {
    count.try_into().map_err(|_| ErrorKind::InvalidData.into())
}

/// Requires that `starts` timers started for the mailbox `mailbox`. Only the last one remains, and
/// the schedule names it.
fn assert_wakes(machine: &Machine, mailbox: &str, starts: usize) -> io::Result<()> {
    let prefix = format!("cargo-courier-wake-{THERE}-{mailbox}-");
    let started = machine.calls(SYSTEMD_RUN)?;
    let started: Vec<_> = started
        .split_whitespace()
        .filter_map(|word| word.strip_prefix("--unit="))
        .filter(|unit| unit.starts_with(&prefix))
        .collect();
    let stopped = machine.calls(SYSTEMCTL)?;
    let stopped: Vec<_> = stopped
        .split_whitespace()
        .filter_map(|word| word.strip_suffix(".timer"))
        .filter(|unit| unit.starts_with(&prefix))
        .collect();
    assert_eq!(started.len(), starts, "{started:?}");
    let (last, earlier) = started
        .split_last()
        .ok_or_else(|| io::Error::other("no timer started"))?;
    assert_eq!(stopped, earlier);
    let schedule = stored(machine, mailbox, "schedule.json")?;
    assert_eq!(schedule["wake"]["unit"], *last);
    Ok(())
}

/// Requires that builder has one private record of the direct message `UNPROVEN_TEXT`, with no part
/// of its text, and one timer for the next check.
fn assert_only_direct_record(machine: &Machine) -> io::Result<()> {
    let records: Vec<PathBuf> = fs::read_dir(machine.mailbox(BUILDER).join("delivery"))?
        .map(|entry| Ok(entry?.path()))
        .collect::<io::Result<_>>()?;
    assert_eq!(records.len(), 1, "{records:?}");
    let mode = fs::metadata(&records[0])?.permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let record = fs::read_to_string(&records[0])?;
    assert!(!record.contains(UNPROVEN_TEXT), "{record}");
    assert_eq!(read_json(&records[0])?["state"], "direct");
    assert_eq!(machine.pending(BUILDER)?, Vec::<PathBuf>::new());
    assert_wakes(machine, BUILDER, 1)
}

/// Requires that no file is below the folder of the state, except the files of the slots and of the
/// send limit, and that no timer started.
fn assert_nothing_stored(machine: &Machine) -> io::Result<()> { assert_state_files(machine, &[]) }

/// The count stores no message and starts no timer.
fn assert_count_only(machine: &Machine, texts: usize) -> io::Result<()> {
    let files = [".lock", "index.json", "repeat.json", "schedule.json"]
        .map(|name| machine.mailbox(BUILDER).join(name));
    assert_state_files(machine, &files)?;
    assert_count_entries(machine, texts)
}

fn assert_count_entries(machine: &Machine, texts: usize) -> io::Result<()> {
    let record = stored(machine, BUILDER, "repeat.json")?;
    assert_eq!(record["entries"].as_array().map(Vec::len), Some(texts));
    Ok(())
}

fn assert_state_files(machine: &Machine, expected: &[PathBuf]) -> io::Result<()> {
    let files: Vec<PathBuf> = machine
        .tree()?
        .into_keys()
        .filter(|path| path.starts_with(machine.state()) && path.is_file())
        .filter(|path| {
            [SLOTS, SEND_LIMIT]
                .iter()
                .all(|folder| !path.starts_with(machine.state().join(folder)))
        })
        .collect();
    assert_eq!(files, expected);
    assert_eq!(machine.calls(SYSTEMD_RUN)?, "");
    Ok(())
}

/// Requires that the command of `output` printed no cause to stderr. Each command prints the faults
/// of the settings, and a lookup with a result prints nothing more.
fn assert_no_cause(machine: &Machine, output: &Output) -> io::Result<()> {
    let lookup = machine.run(&["staff-index", "lookup", "builder"], b"")?;
    assert!(lookup.status.success(), "{lookup:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&lookup.stderr)
    );
    Ok(())
}

/// Takes each place of the one pair that has a file of the send limit. A time that is too late
/// counts as the time when all places are in use.
fn take_places(machine: &Machine) -> io::Result<()> {
    let mut changed = 0;
    for entry in fs::read_dir(machine.state().join(SEND_LIMIT))? {
        let path = entry?.path();
        // The lock file has no record.
        let Ok(Value::Object(mut record)) = read_json(&path) else {
            continue;
        };
        for value in record.values_mut() {
            let time = value.as_str().map(str::parse::<Timestamp>);
            if matches!(time, Some(Ok(_))) {
                *value = json!("2100-01-01T00:00:00Z");
                changed += 1;
            }
        }
        fs::write(path, Value::Object(record).to_string())?;
    }
    assert_eq!(changed, 1);
    Ok(())
}

#[test]
fn a_routine_message_for_a_producer_waits_for_its_batch() -> io::Result<()> {
    let machine = machine("")?;
    let result = send(&machine, "planner", "text", &[])?;
    let due = due(&deadline(&machine, PLANNER)?);
    result.assert((["KEPT", &due], [Some("batch"), Some("saved"), None]));
    let message = only_message(&machine, PLANNER)?;
    assert_eq!(message["id"].as_str(), result.id.as_deref());
    assert_eq!(message["body"], "text");
    assert_eq!(message["priority"], "routine");
    assert_wakes(&machine, PLANNER, 1)
}

#[test]
fn a_routine_message_with_no_quiet_period_is_due_now() -> io::Result<()> {
    let machine = machine("")?;
    let start = now()?;
    let result = send(&machine, "reader", "text", &[])?;
    let end = now()?;
    let deadline = deadline(&machine, READER)?;
    result.assert((["KEPT", &due(&deadline)], [None, Some("saved"), None]));
    let time: Timestamp = deadline
        .parse()
        .map_err(|error| io::Error::other(format!("{deadline}: {error}")))?;
    let time = Duration::from_micros(micros(time.as_microsecond())?);
    assert!((start..=end).contains(&time), "{deadline}");
    only_message(&machine, READER)?;
    Ok(())
}

#[test]
fn a_message_for_a_paused_member_waits_for_its_return() -> io::Result<()> {
    let machine = machine("")?;
    send(&machine, "sleeper", "text", &[])?.assert((
        ["KEPT", "saved; the recipient is paused"],
        [Some("resume"), Some("saved"), None],
    ));
    only_message(&machine, SLEEPER)?;
    Ok(())
}

#[test]
fn an_address_with_no_mailbox_is_refused_and_stores_nothing() -> io::Result<()> {
    let machine = machine("")?;
    for (address, reason) in [
        (
            "twin",
            "`twin` is more than one staff member, for example staff:s00000000002 (session), \
             staff:s00000000003 (session)",
        ),
        ("nobody", "no staff member has the address `nobody`"),
        ("helper", "`s00000000005` is a worker; use send.py"),
    ] {
        for options in [&[][..], &["--urgent"]] {
            let result = send(&machine, address, "text", options)?;
            result.assert((["REFUSED", reason], [None; 3]));
            assert_eq!(result.id, None);
        }
    }
    assert_nothing_stored(&machine)
}

fn short_search(machine: &Machine) -> io::Result<()> {
    fs::OpenOptions::new()
        .append(true)
        .open(machine.settings().join("send.conf"))?
        .write_all(b"courier.recipient.search_interval_milliseconds=5\n")?;
    fs::write(
        machine.settings().join(WAITS),
        "size.short.seconds=30\nsize.fast.seconds=0.1\n",
    )
}

fn empty_conversations(machine: &Machine) -> io::Result<()> {
    fs::create_dir_all(machine.root().join(".claude/sessions"))?;
    fs::create_dir_all(machine.root().join(".claude/projects"))
}

fn assert_wait_notice(machine: &Machine, fault: &str) -> io::Result<()> {
    let notice = only_message(machine, READER)?;
    assert_eq!(notice["priority"], "urgent");
    let body = notice["body"].as_str().unwrap_or_default();
    assert!(body.contains(fault), "{body}");
    assert_eq!(
        alert_marks(machine)?,
        [Vec::new(), vec!["wait-times.sent".to_owned()]]
    );
    Ok(())
}

#[test]
fn faulty_waits_stop_urgent_mail_and_give_one_notice() -> io::Result<()> {
    for (contents, fault) in [
        ("", "waits.conf: "),
        ("size.short.seconds=30\n", MISSING_FAST),
        (
            "size.fast.seconds=8\r\n\r\nsize.short.seconds=121\r\n",
            "waits.conf line 3: size.short.seconds: ",
        ),
        (
            "size.fast.seconds=bad\nsize.short.seconds=30\n",
            "waits.conf line 1: size.fast.seconds: ",
        ),
    ] {
        let machine = machine(CLAUDE_ON)?;
        set_duties(&machine, &[("reader", &[OWNER_DUTY])])?;
        let peers = peers(&machine)?;
        let file = machine.settings().join(WAITS);
        if contents.is_empty() {
            fs::remove_file(file)?;
        } else {
            fs::write(file, contents)?;
        }
        let id = Uuid::now_v7().to_string();
        for (text, options, outcome) in [
            ("first", &[][..], "FAILED"),
            ("second", &[][..], "FAILED"),
            ("third", &["--id", id.as_str()][..], "PENDING"),
        ] {
            let output = urgent(&machine, text).args(options).output()?;
            let result = SendResult::read(&output)?;
            assert_eq!(result.outcome, outcome, "{result:?}");
            assert!(result.detail.contains(fault), "{result:?}");
            if outcome == "PENDING" {
                assert_eq!(result.id.as_deref(), Some(id.as_str()));
                assert_eq!(result.action.as_deref(), Some("ask with status"));
            }
            peers.assert_no_arrival();
            assert!(!machine.mailbox(BUILDER).try_exists()?);
            assert!(
                !machine
                    .state()
                    .join(SLOTS)
                    .join("urgent-1.lock")
                    .try_exists()?
            );
            assert_wait_notice(&machine, fault)?;
        }
    }
    Ok(())
}

#[test]
fn routine_mail_needs_valid_waits_only_for_a_search() -> io::Result<()> {
    let machine = machine("")?;
    set_duties(&machine, &[("reader", &[OWNER_DUTY])])?;
    empty_conversations(&machine)?;
    let file = machine.root().join(".claude/sessions/recipient.json");
    let session = UNLISTED.trim_start_matches("session:");
    let record = json!({ "sessionId": session, "pid": 1, "procStart": "1" });
    fs::write(&file, record.to_string())?;
    fs::write(machine.settings().join(WAITS), "size.short.seconds=30\n")?;
    let mailbox = UNLISTED.replace(':', "-");
    for (recipient, name) in [("builder", BUILDER), (UNLISTED, mailbox.as_str())] {
        let output = machine.run(
            &[
                "send", "--from", "tester", "--to", recipient, "--text", "text",
            ],
            b"",
        )?;
        let result = SendResult::read(&output)?;
        assert_eq!(result.outcome, "KEPT", "{result:?}");
        assert!(!result.detail.contains(WAITS), "{result:?}");
        assert!(
            !String::from_utf8_lossy(&output.stderr).contains(WAITS),
            "{output:?}"
        );
        assert_eq!(
            only_message(&machine, name)?["id"].as_str(),
            result.id.as_deref()
        );
        assert_eq!(machine.pending(READER)?, Vec::<PathBuf>::new());
    }
    fs::remove_file(file)?;
    let id = Uuid::now_v7().to_string();
    for (options, outcome) in [(&[][..], "FAILED"), (&["--id", id.as_str()][..], "PENDING")] {
        let result = send(&machine, UNLISTED, "new", options)?;
        assert_eq!(result.outcome, outcome, "{result:?}");
        assert!(result.detail.contains(MISSING_FAST), "{result:?}");
        assert_eq!(only_message(&machine, &mailbox)?["body"], "text");
        assert_wait_notice(&machine, MISSING_FAST)?;
    }
    Ok(())
}

#[test]
fn corrected_waits_clear_the_mark_for_the_next_fault() -> io::Result<()> {
    let machine = machine("")?;
    set_duties(&machine, &[("reader", &[OWNER_DUTY])])?;
    let file = machine.settings().join(WAITS);
    let correct = fs::read(&file)?;
    fs::remove_file(&file)?;
    let first = send(&machine, "builder", "first", &["--urgent"])?;
    assert_eq!(first.outcome, "FAILED", "{first:?}");
    assert_wait_notice(&machine, WAITS)?;
    fs::write(&file, correct)?;
    let status = machine.run(
        &[
            "status",
            "--to",
            "builder",
            "--id",
            &Uuid::now_v7().to_string(),
        ],
        b"",
    )?;
    assert_eq!(status.status.code(), Some(5), "{status:?}");
    assert_eq!(alert_marks(&machine)?, [Vec::<String>::new(), Vec::new()]);
    fs::remove_file(file)?;
    let second = send(&machine, "builder", "second", &["--urgent"])?;
    assert_eq!(second.outcome, "FAILED", "{second:?}");
    assert_eq!(machine.pending(READER)?.len(), 2);
    Ok(())
}

#[test]
fn wake_delivers_stored_mail_but_waits_for_a_valid_read_time() -> io::Result<()> {
    let machine = machine(ONE_SLOT)?;
    set_duties(&machine, &[("reader", &[OWNER_DUTY])])?;
    let peers = peers(&machine)?;
    let slot = take_slot(&machine, "urgent-1.lock")?;
    SendResult::read(&urgent_from_codex(&machine, "text").output()?)?.assert(TRIED_AGAIN);
    drop(slot);

    fs::write(machine.settings().join(WAITS), "size.short.seconds=30\n")?;
    let pass = machine.command(&["wake", "--mailbox", BUILDER]);
    let (output, text) =
        running_command::output_during(pass, || peers.deliver_next(Recording::Written, || {}))?;
    assert!(output.status.success(), "{output:?}");
    assert!(text.contains("URGENT: text"), "{text}");
    let index = stored(&machine, BUILDER, "index.json")?;
    let delivery = index["entries"][0]["delivery"]
        .as_str()
        .ok_or(ErrorKind::InvalidData)?;
    let claim = stored(&machine, BUILDER, &format!("delivery/{delivery}.json"))?;
    assert_eq!(claim["state"], "submitting");
    assert_eq!(claim["checks_done"], 0);
    assert_wait_notice(&machine, MISSING_FAST)
}

#[test]
fn commands_that_need_no_waits_ignore_a_fault() -> io::Result<()> {
    let id = Uuid::now_v7().to_string();
    for (words, input, code) in [
        (
            &["status", "--id", &id, "--to", "builder", "--from", "tester"][..],
            "",
            5,
        ),
        (
            &[
                "prompt",
                "record",
                "--native",
                UNLISTED,
                "--at",
                "2026-02-28T10:12:00Z",
            ],
            "",
            0,
        ),
        (
            &["hook-check"],
            r#"{"tool_name":"Bash","tool_input":{"command":"a"}}"#,
            0,
        ),
    ] {
        let machine = machine("")?;
        let expected = machine.run(words, input.as_bytes())?;
        assert_eq!(expected.status.code(), Some(code), "{expected:?}");
        assert!(
            !String::from_utf8_lossy(&expected.stderr).contains(WAITS),
            "{expected:?}"
        );
        fs::write(machine.settings().join(WAITS), "size.fast.seconds=bad\n")?;
        let actual = machine.run(words, input.as_bytes())?;
        assert_eq!(actual, expected, "{words:?}");
    }
    Ok(())
}

#[test]
fn an_absent_conversation_leaves_no_state() -> io::Result<()> {
    let machine = machine("")?;
    short_search(&machine)?;
    let peers = peers(&machine)?;
    let before = machine.tree()?;
    let id = Uuid::now_v7().to_string();
    let reason = format!(
        "no session record or transcript on this machine has {UNLISTED}. The message is not stored. \
         Use --machine to name another machine."
    );
    let direct = urgent_to(&machine, UNLISTED, "text").output()?;
    for result in [
        SendResult::read(&direct)?,
        send(&machine, UNLISTED, "text", &[])?,
        send(&machine, UNLISTED, "text", &["--id", &id])?,
    ] {
        result.assert((["REFUSED", &reason], [None; 3]));
    }
    peers.assert_no_arrival();
    assert_eq!(machine.tree()?, before);
    assert_nothing_stored(&machine)
}

#[test]
fn too_little_time_for_the_default_search_keeps_the_message_for_a_repeat() -> io::Result<()> {
    let machine = machine("")?;
    empty_conversations(&machine)?;
    let id = Uuid::now_v7().to_string();
    // Half the message time cannot cover the search. The timer still has time to start.
    let first = send(&machine, UNLISTED, "text", &["--id", &id, "--timeout", "1"])?;
    assert_eq!(first.outcome, "KEPT", "{first:?}");
    let repeat = send(&machine, UNLISTED, "text", &["--id", &id])?;
    repeat.assert(HAS_MESSAGE);
    assert_eq!(repeat.id, first.id);
    let words = [
        "send", "--from", "other", "--to", UNLISTED, "--text", "text", "--id", &id,
    ];
    let reused = SendResult::read(&machine.run(&words, b"")?)?;
    reused.assert((["REFUSED", "another message has this ID"], [None; 3]));
    assert_eq!(reused.id, first.id);
    assert_eq!(
        only_message(&machine, &UNLISTED.replace(':', "-"))?["id"],
        id
    );
    Ok(())
}

#[test]
fn an_unlisted_conversation_accepts_mail_with_either_record_or_transcript() -> io::Result<()> {
    let session = UNLISTED.trim_start_matches("session:");
    let record = json!({ "sessionId": session, "pid": 1, "procStart": "1" });
    for (file, contents) in [
        (
            ".claude/sessions/recipient.json".to_owned(),
            record.to_string(),
        ),
        (
            format!(".claude/projects/project/{session}.jsonl"),
            String::new(),
        ),
    ] {
        let machine = machine("")?;
        short_search(&machine)?;
        empty_conversations(&machine)?;
        fs::create_dir(machine.root().join(".claude/projects/project"))?;
        fs::write(machine.root().join(&file), contents)?;
        let result = send(&machine, UNLISTED, "text", &[])?;
        assert_eq!(result.outcome, "KEPT", "{file}: {result:?}");
        let message = only_message(&machine, &UNLISTED.replace(':', "-"))?;
        assert_eq!(message["id"].as_str(), result.id.as_deref());
    }
    Ok(())
}

#[test]
fn other_routes_need_no_local_record_or_transcript() -> io::Result<()> {
    let machines = TwoMachines::new(Connection::Works, PROGRAM)?;
    let here = &machines.here;
    empty_conversations(here)?;
    short_search(here)?;
    for (address, options) in [
        (UNLISTED, &["--machine", THERE][..]),
        ("codex:00000000-0000-4000-8000-000000000099", &[]),
    ] {
        let result = send(here, address, "text", options)?;
        assert_eq!(result.outcome, "KEPT", "{result:?}");
    }
    let local = machine("")?;
    short_search(&local)?;
    empty_conversations(&local)?;
    let result = send(&local, &format!("session:{BUILDER_SESSION}"), "text", &[])?;
    assert_eq!(result.outcome, "KEPT", "{result:?}");
    Ok(())
}

#[test]
fn the_body_can_come_from_an_open_input() -> io::Result<()> {
    let machine = machine("")?;
    let mut send = machine.start(&["send", "--from", "tester", "--to", "reader"])?;
    let mut input = send.input().ok_or(ErrorKind::BrokenPipe)?;
    input.write_all(b"First line.\n")?;
    input.write_all(b"Last line.\n\n")?;
    drop(input);
    let mut text = String::new();
    send.output()
        .ok_or(ErrorKind::BrokenPipe)?
        .read_to_string(&mut text)?;
    assert!(text.starts_with("KEPT: "), "{text}");
    assert_eq!(
        only_message(&machine, READER)?["body"],
        "First line.\nLast line."
    );
    Ok(())
}

#[test]
fn an_absent_or_old_index_is_built_before_the_lookup() -> io::Result<()> {
    for scope in [&[][..], &["--here"], &["--machine", THERE]] {
        let absent = machine("")?;
        fs::remove_file(absent.staff_file().with_file_name(STAFF_INDEX))?;
        let old = machine("")?;
        let mut record = fs::read(old.staff_file())?;
        record.push(b'\n');
        fs::write(old.staff_file(), record)?;
        for machine in [absent, old] {
            let result = send(&machine, "reader", "text", scope)?;
            assert_eq!(result.outcome, "KEPT", "{scope:?}: {result:?}");
            only_message(&machine, READER)?;
        }
    }
    Ok(())
}

#[test]
fn a_damaged_staff_record_is_a_failure_and_stores_nothing() -> io::Result<()> {
    let machine = machine("")?;
    fs::write(machine.staff_file(), "{")?;
    for options in [&[][..], &["--urgent"]] {
        let result = send(&machine, "reader", "text", options)?;
        assert_eq!(result.outcome, "FAILED", "{result:?}");
    }
    assert_nothing_stored(&machine)
}

#[test]
fn a_message_with_no_confirmed_wake_is_not_kept() -> io::Result<()> {
    let machine = machine("")?;
    machine.add_recorder(SYSTEMD_RUN, "exit 1\n")?;
    let result = send(&machine, "reader", "text", &[])?;
    assert_eq!(result.outcome, "FAILED", "{result:?}");
    assert!(
        result.detail.starts_with("no wake is confirmed: "),
        "{result:?}"
    );
    assert_eq!(machine.pending(READER)?, Vec::<PathBuf>::new());
    Ok(())
}

#[test]
fn a_full_mailbox_refuses_routine_mail_and_takes_urgent_mail() -> io::Result<()> {
    let machine = machine("courier.mailbox.routine_messages=1\n")?;
    assert_eq!(send(&machine, "builder", "first", &[])?.outcome, "KEPT");
    let refused = send(&machine, "builder", "second", &[])?;
    refused.assert((
        ["REFUSED", "the mailbox has no room for routine mail"],
        [None; 3],
    ));
    assert!(refused.id.is_some(), "{refused:?}");
    send(&machine, "builder", "third", &["--urgent"])?.assert(TRIED_AGAIN);
    assert_eq!(machine.pending(BUILDER)?.len(), 2);
    Ok(())
}

fn repeat_machine(settings: &str) -> io::Result<TemporaryMachine> {
    let machine = machine(settings)?;
    fs::write(
        machine.settings().join("send_repeat_guard.conf"),
        format!("window_seconds={}\n", u64::MAX),
    )?;
    Ok(machine)
}

#[test]
fn the_third_copy_of_a_message_is_held() -> io::Result<()> {
    let machine = repeat_machine("")?;
    for _ in 0..2 {
        assert_eq!(send(&machine, "builder", "text", &[])?.outcome, "KEPT");
    }
    send(&machine, "builder", "text", &[])?
        .assert((["HELD", "repeat guard: copy 3 held"], [None; 3]));
    assert_eq!(machine.pending(BUILDER)?.len(), 2);
    Ok(())
}

#[test]
fn the_third_direct_copy_is_held_and_logged() -> io::Result<()> {
    let machine = repeat_machine(CLAUDE_ON)?;
    let peers = peers(&machine)?;
    for _ in 0..2 {
        assert_direct(&peers, urgent(&machine, "text"))?;
    }
    assert!(!machine.state().join(LOG_FILE).try_exists()?);
    assert_eq!(
        stored(&machine, BUILDER, "repeat.json")?["entries"][0]["count"],
        2
    );
    let third = SendResult::read(&urgent(&machine, "text").output()?)?;
    third.assert((["HELD", "repeat guard: copy 3 held"], [None; 3]));
    peers.assert_no_arrival();
    let event = last_event(&machine)?;
    assert_eq!(event["command"], "admission");
    assert_eq!(event["outcome"], "repeat_held");
    assert_eq!(event["message"], json!(third.id));
    Ok(())
}

/// A routine message from the same conversation as the direct messages.
fn routine(machine: &Machine) -> Command {
    machine.command(&["send", "--to", "builder", "--text", "text"])
}

fn assert_direct(peers: &ClaudePeers<'_>, command: Command) -> io::Result<()> {
    let (result, text) = send_through(peers, command, Recording::Written)?;
    result.assert(RECORDED);
    assert!(text.contains("URGENT: text"), "{text}");
    Ok(())
}

#[test]
fn stored_and_direct_copies_share_one_count() -> io::Result<()> {
    for initial in [
        InitialRecord::Missing,
        InitialRecord::Damaged(""),
        InitialRecord::Damaged(r#"{"entries":["#),
    ] {
        for (first, third, pending) in [
            (CopyRoute::Stored, CopyRoute::Direct, 1),
            (CopyRoute::Direct, CopyRoute::Stored, 0),
        ] {
            let machine = repeat_machine(CLAUDE_ON)?;
            set_duties(&machine, &[("reader", &[OWNER_DUTY])])?;
            if let InitialRecord::Damaged(contents) = initial {
                let folder = machine.mailbox(BUILDER);
                fs::create_dir_all(&folder)?;
                fs::write(folder.join("repeat.json"), contents)?;
            }
            let peers = peers(&machine)?;
            match first {
                CopyRoute::Stored => assert_eq!(
                    SendResult::read(&routine(&machine).output()?)?.outcome,
                    "KEPT"
                ),
                CopyRoute::Direct => assert_direct(&peers, urgent(&machine, "text"))?,
            }
            assert_eq!(
                stored(&machine, BUILDER, "repeat.json")?["entries"][0]["count"],
                1
            );
            assert_direct(&peers, urgent(&machine, "text"))?;
            let mut command = match third {
                CopyRoute::Stored => routine(&machine),
                CopyRoute::Direct => urgent(&machine, "text"),
            };
            SendResult::read(&command.output()?)?
                .assert((["HELD", "repeat guard: copy 3 held"], [None; 3]));
            peers.assert_no_arrival();
            assert_eq!(machine.pending(BUILDER)?.len(), pending);
            assert_eq!(machine.pending(READER)?, Vec::<PathBuf>::new());
            assert_eq!(alert_marks(&machine)?, [Vec::<String>::new(), Vec::new()]);
        }
    }
    Ok(())
}

#[test]
fn a_protected_direct_copy_and_a_known_id_add_no_copy() -> io::Result<()> {
    let machine = repeat_machine(CLAUDE_ON)?;
    let peers = peers(&machine)?;
    let protected = || {
        let mut command = urgent(&machine, "text");
        command.arg("--human");
        command
    };
    assert_direct(&peers, protected())?;
    assert_nothing_stored(&machine)?;
    let id = id_of(now()?)?;
    for _ in 0..2 {
        let mut command = urgent(&machine, "text");
        command.args(["--id", &id]);
        assert_direct(&peers, command)?;
    }
    assert_eq!(
        stored(&machine, BUILDER, "repeat.json")?["entries"][0]["count"],
        1
    );
    assert_direct(&peers, urgent(&machine, "text"))?;
    let before = tree::below(&machine.mailbox(BUILDER))?;
    assert_direct(&peers, protected())?;
    assert_eq!(tree::below(&machine.mailbox(BUILDER))?, before);
    Ok(())
}

#[test]
fn a_failed_direct_copy_leaves_room_for_the_third_send() -> io::Result<()> {
    for failed in [1, 2] {
        let machine = repeat_machine(CLAUDE_ON)?;
        let peers = peers(&machine)?;
        for copy in 1..=3 {
            let mut command = urgent(&machine, "text");
            if copy == failed {
                peers.add_large_records()?;
                assert_eq!(SendResult::read(&command.output()?)?.outcome, "FAILED");
                peers.remove_large_records()?;
            } else {
                assert_direct(&peers, command)?;
            }
        }
        assert_eq!(
            stored(&machine, BUILDER, "repeat.json")?["entries"][0]["count"],
            2
        );
    }
    Ok(())
}

#[test]
fn stored_mail_after_a_direct_attempt_counts_once() -> io::Result<()> {
    for uncertain in [false, true] {
        let machine = repeat_machine(if uncertain { CLAUDE_ON } else { "" })?;
        let peers = peers(&machine)?;
        let mut command = urgent(&machine, "text");
        let output = if uncertain {
            running_command::output_during(command, || peers.deliver_with_empty_transcript())?.0
        } else {
            command.output()?
        };
        let first = SendResult::read(&output)?;
        assert_eq!(first.outcome, if uncertain { "PENDING" } else { "FAILED" });
        assert_count_entries(&machine, usize::from(uncertain))?;
        let id = first.id.ok_or_else(|| io::Error::other("missing ID"))?;
        if uncertain {
            assert_eq!(
                stored(&machine, BUILDER, "repeat.json")?["entries"][0]["count"],
                1
            );
            // Fail the reservation commit, then fail the wake after the reservation.
            let path = machine.mailbox(BUILDER).join("schedule.json");
            let original = fs::read(&path)?;
            machine.add_recorder(SYSTEMD_RUN, "exit 1\n")?;
            for (field, value, cause) in [
                (
                    "version",
                    json!(u64::MAX),
                    "the schedule has the last version",
                ),
                ("wake", Value::Null, "no wake is confirmed"),
            ] {
                let mut schedule: Value = serde_json::from_slice(&original)?;
                schedule[field] = value;
                fs::write(&path, schedule.to_string())?;
                let failed = SendResult::read(&routine(&machine).args(["--id", &id]).output()?)?;
                assert_eq!(failed.outcome, "PENDING", "{failed:?}");
                assert!(failed.detail.contains(cause), "{failed:?}");
                assert_eq!(machine.pending(BUILDER)?, Vec::<PathBuf>::new());
                assert_eq!(
                    stored(&machine, BUILDER, "repeat.json")?["entries"][0]["count"],
                    1
                );
            }
            machine.add_recorder(SYSTEMD_RUN, "")?;
            fs::write(path, original)?;
        }
        let stored_copy = routine(&machine).args(["--id", &id]).output()?;
        assert_eq!(SendResult::read(&stored_copy)?.outcome, "KEPT");
        assert_eq!(only_message(&machine, BUILDER)?["id"], id);
        assert_count_entries(&machine, 1)?;
        assert_eq!(
            stored(&machine, BUILDER, "repeat.json")?["entries"][0]["count"],
            1
        );
    }
    Ok(())
}

#[test]
fn a_direct_message_still_arrives_when_the_count_fails() -> io::Result<()> {
    for failure in [
        CountFailure::RecordFolder,
        CountFailure::Stopped,
        CountFailure::NoTimers,
        CountFailure::Busy,
    ] {
        let machine = machine(CLAUDE_ON)?;
        fs::write(
            machine.settings().join(WAITS),
            "size.short.seconds=120\nsize.fast.seconds=8\n",
        )?;
        let peers = peers(&machine)?;
        let folder = machine.mailbox(BUILDER);
        let mut command = urgent(&machine, "text");
        let (cause, before) = match failure {
            CountFailure::RecordFolder => {
                fs::create_dir_all(folder.join("repeat.json"))?;
                ("cannot be stored", MailboxBeforeSend::RecordFolder)
            },
            CountFailure::Stopped => {
                let stop = machine.run(&["move", "stop", "--mailbox", BUILDER], b"")?;
                assert!(stop.status.success(), "{stop:?}");
                (
                    "the mailbox is stopped",
                    MailboxBeforeSend::Stopped(tree::below(&folder)?),
                )
            },
            CountFailure::NoTimers => {
                command.env_remove("PATH");
                assert!(!folder.try_exists()?);
                ("no folder of `PATH`", MailboxBeforeSend::Absent)
            },
            CountFailure::Busy => {
                fs::create_dir_all(&folder)?;
                let lock = File::create(folder.join(".lock"))?;
                lock.try_lock()?;
                command.env_remove("COURIER_TEST_CLOCK");
                (
                    "another process holds the lock",
                    MailboxBeforeSend::Locked(lock),
                )
            },
        };
        let (output, _) = running_command::output_during(command, || {
            peers.deliver_next(Recording::Written, || {})
        })?;
        SendResult::read(&output)?.assert(RECORDED);
        let stderr = String::from_utf8_lossy(&output.stderr);
        if matches!(before, MailboxBeforeSend::Locked(_)) {
            // With the real clock, the count deadline can pass before the first lock attempt.
            assert!(
                stderr.lines().any(|line| line
                    .strip_prefix("cargo-courier send: ")
                    .is_some_and(|error| error == cause || error == "the deadline passed")),
                "{stderr}"
            );
        } else {
            assert!(stderr.contains(cause), "{stderr}");
        }
        match before {
            MailboxBeforeSend::Stopped(snapshot) => {
                assert_eq!(tree::below(&folder)?, snapshot);
                let refusal = SendResult::read(&routine(&machine).output()?)?;
                assert_eq!(refusal.outcome, "REFUSED");
                assert_eq!(refusal.detail, "the mailbox moved to another writer");
            },
            MailboxBeforeSend::Absent => assert!(!folder.try_exists()?),
            MailboxBeforeSend::RecordFolder => assert!(folder.join("repeat.json").is_dir()),
            MailboxBeforeSend::Locked(lock) => {
                drop(lock);
                assert!(!folder.join("repeat.json").try_exists()?);
            },
        }
    }
    Ok(())
}

#[test]
fn a_repeat_of_routine_mail_gives_the_stored_result() -> io::Result<()> {
    let machine = machine("")?;
    let id = Uuid::now_v7().to_string();
    let options = ["--id", id.as_str()];
    let first = send(&machine, "builder", "text", &options)?;
    assert_eq!(first.outcome, "KEPT", "{first:?}");
    assert_eq!(first.id.as_deref(), Some(id.as_str()));
    // The third command is no third copy.
    for _ in 0..2 {
        let repeat = send(&machine, "builder", "text", &options)?;
        repeat.assert(HAS_MESSAGE);
        assert_eq!(repeat.id, first.id);
    }
    assert_eq!(
        only_message(&machine, BUILDER)?["id"].as_str(),
        Some(id.as_str())
    );
    assert_wakes(&machine, BUILDER, 1)
}

#[test]
fn a_repeat_after_a_lost_result_stores_no_second_copy() -> io::Result<()> {
    let machine = machine("")?;
    let id = Uuid::now_v7().to_string();
    let words = [
        "send", "--from", "tester", "--to", "builder", "--text", "text", "--id", &id,
    ];
    let (reader, writer) = io::pipe()?;
    drop(reader);
    let mut lost = machine.command(&words);
    let status = lost.stdin(Stdio::null()).stdout(writer).status()?;
    assert_eq!(status.code(), Some(5));
    let stored = only_message(&machine, BUILDER)?;

    SendResult::read(&machine.run(&words, b"")?)?.assert(HAS_MESSAGE);
    assert_eq!(only_message(&machine, BUILDER)?, stored);
    Ok(())
}

#[test]
fn an_id_of_another_text_or_of_a_wrong_time_is_refused() -> io::Result<()> {
    let machine = machine("")?;
    let id = Uuid::now_v7().to_string();
    let first = send(&machine, "builder", "text", &["--id", &id])?;
    assert_eq!(first.outcome, "KEPT", "{first:?}");
    let day = Duration::from_hours(24);
    for (id, detail) in [
        (id, "another message has this ID"),
        (
            id_of(now()?.saturating_sub(30 * day))?,
            "the message is older than its receipt can be",
        ),
        (
            id_of(now()? + 30 * day)?,
            "the message has a time in the future",
        ),
    ] {
        let refused = send(&machine, "builder", "other", &["--id", &id])?;
        refused.assert((["REFUSED", detail], [None; 3]));
        assert_eq!(refused.id, Some(id));
    }
    assert_eq!(only_message(&machine, BUILDER)?["body"], "text");
    Ok(())
}

#[test]
fn a_direct_message_with_an_id_of_a_wrong_time_is_refused() -> io::Result<()> {
    let machine = machine(CLAUDE_ON)?;
    let peers = peers(&machine)?;
    let day = Duration::from_hours(24);
    for (id, detail) in [
        (
            id_of(now()?.saturating_sub(30 * day))?,
            "the message is older than its receipt can be",
        ),
        (
            id_of(now()? + 30 * day)?,
            "the message has a time in the future",
        ),
    ] {
        let mut command = urgent(&machine, "text");
        command.args(["--id", &id]);
        let refused = SendResult::read(&command.output()?)?;
        refused.assert((["REFUSED", detail], [None; 3]));
        assert_eq!(refused.id, Some(id));
    }
    peers.assert_no_arrival();
    assert_nothing_stored(&machine)
}

#[test]
fn an_urgent_message_between_families_uses_the_urgent_reserve() -> io::Result<()> {
    let machine = machine("")?;
    let output = urgent_from_codex(&machine, "text").output()?;
    let result = SendResult::read(&output)?;
    result.assert(TRIED_AGAIN);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("the claude route is off"), "{stderr}");
    let message = only_message(&machine, BUILDER)?;
    assert_eq!(message["id"].as_str(), result.id.as_deref());
    assert_eq!(message["priority"], "urgent");
    let counts = stored(&machine, BUILDER, "schedule.json")?["counts"].take();
    assert_eq!(counts["urgent"]["messages"], 1, "{counts}");
    assert_eq!(counts["routine"]["messages"], 0, "{counts}");
    // The route is off, so no delivery ran and only the admission started a timer.
    assert_wakes(&machine, BUILDER, 1)
}

#[test]
fn a_stored_urgent_message_with_no_free_slot_leaves_one_wake() -> io::Result<()> {
    let machine = machine(ONE_SLOT)?;
    let _slot = take_slot(&machine, "urgent-1.lock")?;
    let output = urgent_from_codex(&machine, "text").output()?;
    SendResult::read(&output)?.assert(TRIED_AGAIN);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("each slot is in use"), "{stderr}");
    only_message(&machine, BUILDER)?;
    assert_wakes(&machine, BUILDER, 2)
}

#[test]
fn a_stored_urgent_message_with_too_few_bytes_has_no_claim_and_starts_one_pass() -> io::Result<()> {
    let machine = machine(&fewest_bytes())?;
    let peers = peers(&machine)?;
    let output = urgent_from_codex(&machine, "text").output()?;
    let result = SendResult::read(&output)?;
    result.assert(TRIED_AGAIN);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("the delivery needs "), "{stderr}");
    peers.assert_no_arrival();
    let message = only_message(&machine, BUILDER)?;
    assert_eq!(message["id"].as_str(), result.id.as_deref());
    // The line of an attempt with a claim also has the ID of the delivery.
    let event = last_event(&machine)?;
    assert_eq!(event["command"], "delivery", "{event}");
    assert_eq!(event["outcome"], "route_refused", "{event}");
    assert_eq!(event["messages"], json!([result.id]));
    assert_eq!(event.get("delivery"), None, "{event}");
    // The admission starts the first timer, and the refusal starts one pass.
    assert_wakes(&machine, BUILDER, 2)
}

#[test]
fn urgent_mail_arrives_while_the_only_routine_slot_is_in_use() -> io::Result<()> {
    let machine = machine(&format!("{CLAUDE_ON}courier.slots.routine=1\n"))?;
    let slot = take_slot(&machine, "routine-1.lock")?;
    let routine = send(&machine, "reader", "routine", &[])?;
    assert_eq!(routine.outcome, "KEPT", "{routine:?}");
    let wake = machine.run(&["wake", "--mailbox", READER], b"")?;
    assert!(wake.status.success(), "{wake:?}");
    let pending = only_message(&machine, READER)?;
    assert_eq!(pending["id"].as_str(), routine.id.as_deref());
    let waiting = read_json(&machine.state().join(SLOTS).join("waiting.json"))?;
    assert_eq!(
        waiting["entries"],
        json!([{ "mailbox": READER, "priority": "routine" }])
    );

    let peers = peers(&machine)?;
    let command = urgent_from_codex(&machine, "urgent");
    let (result, _) = send_through(&peers, command, Recording::Written)?;
    result.assert(RECORDED);
    drop(slot);
    Ok(())
}

#[test]
fn a_delivery_that_frees_its_slot_wakes_the_mailbox_that_waits() -> io::Result<()> {
    let routes: [(&str, UrgentCommand); 2] = [("stored", urgent_from_codex), ("direct", urgent)];
    for (route, command) in routes {
        let machine = machine_with_waiting_reader()?;
        let peers = peers(&machine)?;
        let command = command(&machine, "second");
        let (result, _) = send_through(&peers, command, Recording::Written)?;
        result.assert(RECORDED);
        assert_wakes(&machine, READER, 3)?;
        let waiting = read_json(&machine.state().join(SLOTS).join("waiting.json"))?;
        assert_eq!(waiting["entries"], json!([]), "{route}");
        only_message(&machine, READER)?;
    }
    Ok(())
}

#[test]
fn a_failed_wake_of_a_waiting_mailbox_does_not_change_a_direct_result() -> io::Result<()> {
    let machine = machine_with_waiting_reader()?;
    let wake = stored(&machine, READER, "schedule.json")?["wake"].take();
    machine.add_recorder(SYSTEMD_RUN, "exit 1\n")?;
    let peers = peers(&machine)?;
    let command = urgent(&machine, "second");
    let (result, _) = send_through(&peers, command, Recording::Written)?;
    result.assert(RECORDED);
    peers.assert_no_arrival();
    // The third start failed, so the second timer remains.
    assert_eq!(machine.calls(SYSTEMD_RUN)?.lines().count(), 3);
    let calls = machine.calls(SYSTEMCTL)?;
    let stops = calls.lines().filter(|call| call.contains(" stop "));
    assert_eq!(stops.count(), 1, "{calls}");
    assert_eq!(stored(&machine, READER, "schedule.json")?["wake"], wake);
    only_message(&machine, READER)?;
    Ok(())
}

#[test]
fn a_stored_urgent_message_goes_at_once() -> io::Result<()> {
    let machine = machine(CLAUDE_ON)?;
    let peers = peers(&machine)?;
    let command = urgent_from_codex(&machine, "text");
    let (result, text) = send_through(&peers, command, Recording::Written)?;
    result.assert(RECORDED);
    assert!(text.contains("URGENT: text"), "{text}");
    assert_eq!(machine.pending(BUILDER)?, Vec::<PathBuf>::new());

    // The message took a place of the limit that direct mail has too.
    take_places(&machine)?;
    let direct = SendResult::read(&urgent(&machine, "direct").output()?)?;
    assert_eq!(direct.outcome, "FAILED", "{direct:?}");
    assert!(direct.detail.contains("can go from "), "{direct:?}");
    peers.assert_no_arrival();
    Ok(())
}

#[test]
fn a_repeat_of_delivered_urgent_mail_starts_no_second_delivery() -> io::Result<()> {
    let machine = machine(CLAUDE_ON)?;
    let peers = peers(&machine)?;
    let id = Uuid::now_v7().to_string();
    let command = || {
        let mut command = urgent_from_codex(&machine, "text");
        command.args(["--id", &id]);
        command
    };
    let (result, _) = send_through(&peers, command(), Recording::Written)?;
    result.assert(RECORDED);
    SendResult::read(&command().output()?)?.assert(RECORDED);
    peers.assert_no_arrival();
    assert_eq!(machine.pending(BUILDER)?, Vec::<PathBuf>::new());
    Ok(())
}

#[test]
fn a_stored_urgent_message_goes_to_its_first_owner_after_the_name_moves() -> io::Result<()> {
    let machine = machine(CLAUDE_ON)?;
    let record = fs::read_to_string(machine.staff_file())?
        .replace(r#""name": "builder""#, r#""name": "former-builder""#)
        .replace(r#""name": "reader""#, r#""name": "builder""#);
    change_staff_at_wake(&machine, &record)?;
    let peers = peers(&machine)?;
    let command = urgent_from_codex(&machine, "text");
    let (result, text) = send_through(&peers, command, Recording::Written)?;
    // The proof is in the transcript of the first owner, and a delivery submits one time.
    result.assert(RECORDED);
    assert!(text.contains("URGENT: text"), "{text}");
    peers.assert_no_arrival();
    assert_eq!(machine.pending(BUILDER)?, Vec::<PathBuf>::new());

    let owner = machine.run(&["staff-index", "lookup", "builder"], b"")?;
    let owner: Value = serde_json::from_slice(&owner.stdout)?;
    assert_eq!(owner["recipient"]["mailbox"], READER, "{owner}");
    assert!(!machine.mailbox(READER).exists());
    Ok(())
}

#[test]
fn a_stored_urgent_message_stays_when_the_staff_record_is_damaged() -> io::Result<()> {
    let machine = machine(CLAUDE_ON)?;
    change_staff_at_wake(&machine, "{")?;
    let output = urgent_from_codex(&machine, "text").output()?;
    SendResult::read(&output)?.assert((
        ["KEPT", "saved; the mailbox continues the delivery"],
        [None, Some("saved"), None],
    ));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("the recipient cannot be read"), "{stderr}");
    only_message(&machine, BUILDER)?;
    assert_wakes(&machine, BUILDER, 2)
}

#[test]
fn a_stored_urgent_message_stays_when_the_recipient_ends() -> io::Result<()> {
    let machine = machine(CLAUDE_ON)?;
    let peers = peers(&machine)?;
    let command = urgent_from_codex(&machine, "text");
    let (output, ()) = running_command::output_during(command, || peers.lose_recipient())?;
    SendResult::read(&output)?.assert(TRIED_AGAIN);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("no running Claude process accepts messages for this conversation"),
        "{stderr}"
    );
    peers.assert_no_arrival();
    only_message(&machine, BUILDER)?;
    assert_wakes(&machine, BUILDER, 2)
}

// Keep the first timer in the future until the urgent message stops it.
fn machine_with_pending_mail() -> io::Result<TemporaryMachine> {
    let machine = machine(&format!(
        "{CLAUDE_ON}producer_batch_minutes=20000\nsession_batch_minutes=20000\n"
    ))?;
    assert_eq!(send(&machine, "builder", "first", &[])?.outcome, "KEPT");
    Ok(machine)
}

#[test]
fn a_stored_urgent_message_that_another_task_delivers_goes_one_time() -> io::Result<()> {
    let machine = machine_with_pending_mail()?;
    // The admission of the urgent message stops the timer of the first one. The first stop runs a
    // pass, which finds the urgent message before the command does.
    let marker = machine.root().join("pass");
    machine.add_recorder(
        SYSTEMCTL,
        &format!(
            "[ -e '{marker}' ] && exit 0\n: > '{marker}'\ncargo-courier wake --mailbox {BUILDER}\n",
            marker = marker.display()
        ),
    )?;
    let peers = peers(&machine)?;
    let command = urgent_from_codex(&machine, "second");
    let (result, text) = send_through(&peers, command, Recording::Written)?;
    result.assert((
        ["KEPT", "saved; another task delivers the message"],
        [None, Some("saved"), None],
    ));
    assert!(text.contains("URGENT: second"), "{text}");
    peers.assert_no_arrival();
    assert_eq!(only_message(&machine, BUILDER)?["body"], "first");
    Ok(())
}

#[test]
fn a_stored_urgent_message_with_a_damaged_file_is_a_failure() -> io::Result<()> {
    let machine = machine_with_pending_mail()?;
    // The admission of the urgent message stops the timer of the first one, after the urgent
    // message has its file. The stop damages each file. A JSON error would quote the new content.
    machine.add_recorder(
        SYSTEMCTL,
        &format!(
            "for file in '{}'/*; do printf '\"quoted\"' > \"$file\"; done\n",
            machine.mailbox(BUILDER).join("pending").display()
        ),
    )?;
    let peers = peers(&machine)?;
    let output = urgent_from_codex(&machine, "second").output()?;
    peers.assert_no_arrival();
    let result = SendResult::read(&output)?;
    result.assert((
        [
            "FAILED",
            "the file of the message was lost before the delivery",
        ],
        [None, Some("failed"), None],
    ));
    let id = result.id.unwrap_or_default();
    let stderr = String::from_utf8_lossy(&output.stderr);
    let line = format!(
        "cargo-courier: a stored message is lost: message {id} cannot be read: the file holds no \
         valid message"
    );
    assert_eq!(stderr.lines().filter(|found| *found == line).count(), 1);
    assert_eq!(stderr.matches(&id).count(), 1, "{stderr}");
    assert!(!stderr.contains("quoted"), "{stderr}");
    Ok(())
}

#[test]
fn a_stored_urgent_message_with_no_receipt_leaves_its_checks_to_a_wake() -> io::Result<()> {
    let submitted = (
        ["KEPT", "saved and submitted; receipt checks continue"],
        [None, Some("submitted"), None],
    );
    for (settings, recording, lines) in [
        ("", Recording::Missing, submitted),
        // The queue row does not prove that the conversation has the message.
        ("", Recording::Queued, submitted),
        // The check of the command is the last one.
        (
            "courier.receipt.check_age_seconds=0\n",
            Recording::Missing,
            (
                ["PENDING", "the delivery is uncertain"],
                [
                    None,
                    Some("uncertain"),
                    Some("do not send again; the mailbox keeps the message"),
                ],
            ),
        ),
    ] {
        let machine = machine(&format!("{CLAUDE_ON}{settings}"))?;
        let peers = peers(&machine)?;
        let command = urgent_from_codex(&machine, "text");
        let (result, _) = send_through(&peers, command, recording)?;
        result.assert(lines);
        peers.assert_no_arrival();
        only_message(&machine, BUILDER)?;
        assert_wakes(&machine, BUILDER, 2)?;
    }
    Ok(())
}

#[test]
fn a_direct_message_arrives_one_time_and_stores_only_the_count() -> io::Result<()> {
    let machine = machine(CLAUDE_ON)?;
    let peers = peers(&machine)?;
    // The sender can write the label, and the recipient sees it one time.
    for body in ["stop the first work", "URGENT: stop the second work"] {
        let command = urgent(&machine, body);
        let (output, text) = running_command::output_during(command, || {
            peers.deliver_next(Recording::Written, || {})
        })?;
        SendResult::read(&output)?.assert(RECORDED);
        assert_no_cause(&machine, &output)?;
        let work = body.trim_start_matches("URGENT: ");
        assert!(text.contains(&format!("URGENT: {work}")), "{text}");
        assert_eq!(text.matches("URGENT:").count(), 1, "{text}");
        peers.assert_no_arrival();
    }
    peers.finish()?;
    assert_count_only(&machine, 2)
}

#[test]
fn a_message_with_a_large_declared_length_closes_its_connection() -> io::Result<()> {
    let machine = machine(CLAUDE_ON)?;
    let peers = peers(&machine)?;
    let command = urgent(&machine, "text");
    // The refused call does not end the request, so the message still arrives one time.
    let (output, text) = running_command::output_during(command, || {
        peers.refuse_large_message(LARGE_LENGTH, SENT_BODY_BYTES)
    })?;
    SendResult::read(&output)?.assert(RECORDED);
    assert_no_cause(&machine, &output)?;
    assert!(text.contains("URGENT: text"), "{text}");
    peers.assert_no_arrival();
    assert_count_only(&machine, 1)
}

#[test]
fn a_native_request_above_the_allowance_is_not_sent() -> io::Result<()> {
    let machine = machine(CLAUDE_ON)?;
    let peers = peers(&machine)?;
    let command = urgent(&machine, "text");
    // The command also reads other bytes, so this request does not fit.
    let (output, ()) =
        running_command::output_during(command, || peers.submit_large_request(ATTEMPT_READ_BYTES))?;
    let result = SendResult::read(&output)?;
    let detail = format!(
        "the attempt read {ATTEMPT_READ_BYTES} of the {ATTEMPT_READ_BYTES} bytes that it permits \
         before the write"
    );
    result.assert((["FAILED", &detail], [None, Some("failed"), None]));
    peers.assert_no_arrival();
    assert_count_only(&machine, 0)
}

#[test]
fn a_direct_message_with_the_route_off_is_a_failure() -> io::Result<()> {
    let machine = machine("")?;
    let peers = peers(&machine)?;
    SendResult::read(&urgent(&machine, "text").output()?)?.assert((
        ["FAILED", "the claude route is off"],
        [None, Some("failed"), None],
    ));
    peers.assert_no_arrival();
    assert_count_only(&machine, 0)
}

#[test]
fn a_queued_direct_message_is_submitted_and_has_no_cause() -> io::Result<()> {
    // The first check uses the last byte of the command, so the command does no second one.
    let machine = machine(&fewest_bytes())?;
    let peers = peers(&machine)?;
    let command = urgent(&machine, UNPROVEN_TEXT);
    let (output, _) =
        running_command::output_during(command, || peers.deliver_next(Recording::Queued, || {}))?;
    SendResult::read(&output)?.assert((
        [
            "SENT",
            "the input queue of the session has the message; the session can end before it reads it",
        ],
        [
            None,
            Some("submitted"),
            Some(
                "do not send again; a later check sends a notice if it finds no proof. status has \
                 no record of direct mail",
            ),
        ],
    ));
    assert_no_cause(&machine, &output)?;
    peers.assert_no_arrival();
    assert_only_direct_record(&machine)
}

#[test]
fn a_direct_message_is_uncertain_when_its_receipt_cannot_be_checked() -> io::Result<()> {
    let machine = machine(CLAUDE_ON)?;
    let peers = peers(&machine)?;
    let command = urgent(&machine, UNPROVEN_TEXT);
    let (output, _) =
        running_command::output_during(command, || peers.deliver_with_empty_transcript())?;
    SendResult::read(&output)?.assert((
        ["PENDING", "the delivery is uncertain"],
        [
            None,
            Some("unknown"),
            Some(
                "do not send again; a later check sends a notice if it finds no proof. ask the \
                 recipient. status has no record of direct mail",
            ),
        ],
    ));
    let stderr = String::from_utf8_lossy(&output.stderr);
    for cause in [
        "the write of the message is complete, and no proof of its arrival was found",
        "the record of the conversation is shorter than before",
    ] {
        assert!(stderr.contains(cause), "{stderr}");
    }
    peers.assert_no_arrival();
    assert_only_direct_record(&machine)
}

#[test]
fn stored_and_direct_mail_share_the_send_limit() -> io::Result<()> {
    let machine = machine(CLAUDE_ON)?;
    let peers = peers(&machine)?;
    // A confirmed direct message starts no timer, so each timer below comes from the stored one.
    let command = urgent(&machine, "direct");
    let (result, _) = send_through(&peers, command, Recording::Written)?;
    result.assert(RECORDED);

    take_places(&machine)?;
    let direct = SendResult::read(&urgent(&machine, "direct").output()?)?;
    assert_eq!(direct.outcome, "FAILED", "{direct:?}");
    assert!(direct.detail.starts_with("nothing was sent"), "{direct:?}");
    // The machine has no zone setting.
    for part in ["can go from ", " UTC"] {
        assert!(direct.detail.contains(part), "{direct:?}");
    }
    assert_eq!(machine.pending(BUILDER)?, Vec::<PathBuf>::new());

    take_places(&machine)?;
    let stored = SendResult::read(&urgent_from_codex(&machine, "stored").output()?)?;
    assert_eq!(stored.outcome, "KEPT", "{stored:?}");
    assert_eq!(stored.state.as_deref(), Some("saved"), "{stored:?}");
    assert_eq!(only_message(&machine, BUILDER)?["body"], "stored");
    peers.assert_no_arrival();
    // The admission starts one timer, and the refusal starts a pass at once.
    assert_wakes(&machine, BUILDER, 2)
}

#[test]
fn a_direct_message_with_too_many_session_record_bytes_is_a_failure() -> io::Result<()> {
    let machine = machine(CLAUDE_ON)?;
    let peers = peers(&machine)?;
    peers.add_large_records()?;
    SendResult::read(&urgent(&machine, "text").output()?)?.assert((
        ["FAILED", TOO_MANY_RECORD_BYTES],
        [None, Some("failed"), None],
    ));
    peers.assert_no_arrival();
    assert_count_only(&machine, 0)?;

    // The Courier takes its wakes in order. A wake of the refused command would come first, and its
    // request is gone, so this delivery also proves that the refused command sent no wake.
    peers.remove_large_records()?;
    let command = urgent(&machine, "second");
    let (result, text) = send_through(&peers, command, Recording::Written)?;
    result.assert(RECORDED);
    assert!(text.contains("URGENT: second"), "{text}");
    peers.assert_no_arrival();
    assert_count_only(&machine, 1)
}

#[test]
fn repeated_failures_of_direct_mail_give_one_alert_and_the_same_result() -> io::Result<()> {
    let machine = machine(CLAUDE_ON)?;
    let peers = peers(&machine)?;
    // Without a Courier, no direct message can go. Without an owner, the alert cannot go either.
    set_duties(&machine, &[("courier", &[])])?;
    let without_owner = SendResult::read(&urgent(&machine, "private").output()?)?;
    assert_eq!(without_owner.outcome, "FAILED", "{without_owner:?}");
    assert_count_only(&machine, 0)?;

    set_duties(&machine, &[("reader", &[OWNER_DUTY])])?;
    let start = Instant::now();
    let mut ids = Vec::new();
    for _ in 0..2 {
        let result = SendResult::read(&urgent(&machine, "private").output()?)?;
        assert_eq!(
            (&result.outcome, &result.detail, &result.state),
            (
                &without_owner.outcome,
                &without_owner.detail,
                &without_owner.state
            )
        );
        ids.extend(result.id);
    }
    let alert = owner_alert(&machine, start)?;
    let body = alert["body"].as_str().unwrap_or_default();
    let first_words = format!("The direct message {} to staff:s00000000001 failed", ids[0]);
    assert!(body.starts_with(&first_words), "{body}");
    assert!(!body.contains("private"), "{body}");
    assert_eq!(alert["priority"], "urgent");
    assert_eq!(
        alert_marks(&machine)?,
        [vec![format!("{BUILDER}.sent")], Vec::new()]
    );

    set_duties(&machine, &[("courier", &["claude-delivery"])])?;
    let (result, _) = send_through(&peers, urgent(&machine, "second"), Recording::Written)?;
    result.assert(RECORDED);
    assert_eq!(alert_marks(&machine)?, [Vec::<String>::new(), Vec::new()]);
    only_message(&machine, READER)?;
    Ok(())
}

#[test]
fn a_failed_direct_message_prints_its_result_before_the_alert() -> io::Result<()> {
    let machine = machine(CLAUDE_ON)?;
    let peers = peers(&machine)?;
    set_duties(&machine, &[("courier", &[]), ("reader", &[OWNER_DUTY])])?;
    let [result, before_alert] = ["result", "before-alert"].map(|name| machine.root().join(name));
    // The store of the alert starts a timer. This copies the result that the caller has then.
    let copy = format!(
        "while read -r line; do echo \"$line\"; done < '{}' > '{}'\n",
        result.display(),
        before_alert.display()
    );
    machine.add_recorder(SYSTEMD_RUN, &copy)?;
    let result_file = File::create(&result)?;
    let start = Instant::now();
    let status = urgent(&machine, "a").stdout(result_file).status()?;
    assert_eq!(status.code(), Some(3));
    owner_alert(&machine, start)?;
    let result = fs::read_to_string(result)?;
    assert!(result.starts_with("FAILED: "), "{result}");
    assert_eq!(fs::read_to_string(before_alert)?, result);
    peers.assert_no_arrival();
    Ok(())
}

#[test]
fn a_failed_timer_changes_no_result_of_a_failed_direct_message() -> io::Result<()> {
    let machine = machine(CLAUDE_ON)?;
    let peers = peers(&machine)?;
    set_duties(&machine, &[("courier", &[]), ("reader", &[OWNER_DUTY])])?;
    machine.add_recorder(SYSTEMD_RUN, "exit 1\n")?;
    let late = urgent(&machine, "a").output()?;
    let causes = String::from_utf8_lossy(&late.stderr);
    assert!(
        causes.contains("the alert to the owner is not stored"),
        "{causes}"
    );
    assert_eq!(machine.pending(READER)?, Vec::<PathBuf>::new());
    assert_eq!(alert_marks(&machine)?, [Vec::<String>::new(), Vec::new()]);

    // The next failure stores the alert, and the caller gets the same result.
    machine.add_recorder(SYSTEMD_RUN, "")?;
    let start = Instant::now();
    let in_time = urgent(&machine, "a").output()?;
    owner_alert(&machine, start)?;
    for output in [late, in_time] {
        assert_eq!(output.status.code(), Some(3), "{output:?}");
        assert!(output.stdout.starts_with(b"FAILED: "), "{output:?}");
    }
    peers.assert_no_arrival();
    Ok(())
}

#[test]
fn direct_and_stored_mail_share_the_alert_about_the_session_records() -> io::Result<()> {
    let machine = machine(CLAUDE_ON)?;
    let peers = peers(&machine)?;
    set_duties(&machine, &[("reader", &[OWNER_DUTY])])?;
    peers.add_large_records()?;
    let direct = urgent_to(&machine, "planner", "text");
    let stored = urgent_from_codex(&machine, "text");
    for mut command in [direct, stored] {
        let start = Instant::now();
        command.output()?;
        let alert = owner_alert(&machine, start)?;
        let body = alert["body"].as_str().unwrap_or_default();
        assert!(body.contains(" have more than 131072 bytes. "), "{body}");
        let marks = vec![format!("{SESSION_RECORDS}.sent")];
        assert_eq!(alert_marks(&machine)?, [Vec::new(), marks]);
    }

    // The next pass delivers the stored message and finds small records.
    peers.remove_large_records()?;
    let pass = machine.command(&["wake", "--mailbox", BUILDER]);
    let (delivered, _) =
        running_command::output_during(pass, || peers.deliver_next(Recording::Written, || {}))?;
    assert!(delivered.status.success(), "{delivered:?}");
    assert_eq!(alert_marks(&machine)?, [Vec::<String>::new(), Vec::new()]);
    Ok(())
}

#[test]
fn direct_mail_arrives_near_the_limit_of_the_session_records_and_gives_one_alert() -> io::Result<()>
{
    let machine = machine(CLAUDE_ON)?;
    let peers = peers(&machine)?;
    set_duties(&machine, &[("reader", &[OWNER_DUTY])])?;
    peers.add_records_near_limit()?;
    for text in ["first", "second"] {
        let start = Instant::now();
        let (result, _) = send_through(&peers, urgent(&machine, text), Recording::Written)?;
        result.assert(RECORDED);
        let alert = owner_alert(&machine, start)?;
        let body = alert["body"].as_str().unwrap_or_default();
        assert!(body.contains(" The limit is 131072 bytes. "), "{body}");
        assert!(!body.contains(" more than 131072 bytes"), "{body}");
        let marks = vec![format!("{SESSION_RECORDS}.sent")];
        assert_eq!(alert_marks(&machine)?, [Vec::new(), marks]);
    }
    Ok(())
}

#[test]
fn a_stored_message_waits_while_the_session_records_have_too_many_bytes() -> io::Result<()> {
    let machine = machine(CLAUDE_ON)?;
    let peers = peers(&machine)?;
    peers.add_large_records()?;
    // The message has its file, and no delivery has it. A used attempt would leave a claim.
    let assert_waits = |output: &Output, command: &str| -> io::Result<()> {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let line = format!("cargo-courier {command}: {TOO_MANY_RECORD_BYTES}");
        assert!(stderr.lines().any(|found| found == line), "{stderr}");
        peers.assert_no_arrival();
        assert_eq!(only_message(&machine, BUILDER)?["body"], "text");
        let index = stored(&machine, BUILDER, "index.json")?;
        assert_eq!(index["entries"][0]["state"], "pending", "{index}");
        Ok(())
    };

    let sent = urgent_from_codex(&machine, "text").output()?;
    SendResult::read(&sent)?.assert(TRIED_AGAIN);
    assert_waits(&sent, "send")?;
    assert_wakes(&machine, BUILDER, 2)?;

    let pass = ["wake", "--mailbox", BUILDER];
    let refused = machine.run(&pass, b"")?;
    assert!(refused.status.success(), "{refused:?}");
    assert_waits(&refused, "wake")?;

    // Urgent mail is due at each pass, so this one needs no wait. The Courier takes its wakes in
    // order. A wake of a refused command would come first, and its request is gone, so this
    // delivery also proves that the refused commands sent no wake.
    peers.remove_large_records()?;
    let (delivered, text) = running_command::output_during(machine.command(&pass), || {
        peers.deliver_next(Recording::Written, || {})
    })?;
    assert!(delivered.status.success(), "{delivered:?}");
    assert!(text.contains("URGENT: text"), "{text}");
    peers.assert_no_arrival();
    assert_eq!(machine.pending(BUILDER)?, Vec::<PathBuf>::new());
    Ok(())
}

#[test]
fn a_message_for_the_other_machine_is_stored_there() -> io::Result<()> {
    let machines = TwoMachines::new(Connection::Works, PROGRAM)?;
    let result = send(&machines.here, "planner", "text", &[])?;
    let due = due(&deadline(&machines.there, PLANNER)?);
    result.assert((["KEPT", &due], [Some("batch"), Some("saved"), None]));
    let message = only_message(&machines.there, PLANNER)?;
    assert_eq!(message["id"].as_str(), result.id.as_deref());
    assert_eq!(message["body"], "text");
    assert_nothing_stored(&machines.here)?;
    assert_eq!(machines.ssh_calls()?.lines().count(), 1);
    Ok(())
}

#[test]
fn an_urgent_message_for_the_other_machine_uses_the_reserve_there() -> io::Result<()> {
    let machines = TwoMachines::new(Connection::Works, PROGRAM)?;
    // The sender and the recipient have the same family.
    let peers = peers(&machines.here)?;
    let output = urgent(&machines.here, "text").output()?;
    let result = SendResult::read(&output)?;
    let due = due(&deadline(&machines.there, BUILDER)?);
    result.assert((["KEPT", &due], [None, Some("saved"), None]));
    let message = only_message(&machines.there, BUILDER)?;
    assert_eq!(message["sender_family"], "claude");
    assert_eq!(message["priority"], "urgent");
    peers.assert_no_arrival();
    assert_nothing_stored(&machines.here)
}

#[test]
fn a_connection_that_never_was_ready_is_a_failure() -> io::Result<()> {
    // The remote shell ends with 127 when the other machine does not have the program.
    for script in ["exit 255\n", "exit 127\n"] {
        let machines = TwoMachines::new(Connection::Works, PROGRAM)?;
        machines.here.add_recorder(SSH, script)?;
        for machine in [&machines.here, &machines.there] {
            machine.add_recorder(SYSTEMD_RUN, "")?;
        }
        let result = send(&machines.here, "builder", "text", &[])?;
        assert_eq!(result.outcome, "FAILED", "{result:?}");
        assert!(
            result
                .detail
                .starts_with("this command sent nothing and stored nothing"),
            "{script}{result:?}"
        );
        assert!(
            result
                .detail
                .contains("the request did not go to the other machine"),
            "{script}{result:?}"
        );
        assert_eq!(machines.ssh_calls()?.lines().count(), 1);
        assert_nothing_stored(&machines.here)?;
        assert_nothing_stored(&machines.there)?;
    }
    Ok(())
}

#[test]
fn two_lost_replies_leave_one_message_and_an_unknown_result() -> io::Result<()> {
    let machines = TwoMachines::new(Connection::LosesReply, PROGRAM)?;
    let result = send(&machines.here, "builder", "text", &[])?;
    result.assert((
        ["PENDING", "the other machine did not answer"],
        [None, Some("unknown"), Some("ask with status")],
    ));
    assert_eq!(
        only_message(&machines.there, BUILDER)?["id"].as_str(),
        result.id.as_deref()
    );
    assert_eq!(machines.ssh_calls()?.lines().count(), 2);
    Ok(())
}

#[test]
fn a_lost_request_that_left_no_record_is_not_a_failure() -> io::Result<()> {
    let machines = TwoMachines::new(Connection::Works, PROGRAM)?;
    let headers = machines.here.root().join("headers");
    machines.here.add_recorder(
        SSH,
        &answers(&headers, "", &reply(json!({ "result": "no_record" }))),
    )?;
    let result = send(&machines.here, "builder", "text", &["--timeout", "7"])?;
    result.assert((
        [
            "PENDING",
            "the mailbox did not take the message and has no record of it; it can be full",
        ],
        [
            None,
            Some("unknown"),
            Some(
                "ask with status after 7 seconds; no record then means that the message is not \
                 stored",
            ),
        ],
    ));

    let headers = requests(&headers, &result)?;
    assert_eq!(kinds(&headers), ["new", "retry"]);
    // The first request got no more time than the result says.
    let given = headers[0]["remaining"]["milliseconds"].as_u64();
    assert!(given.is_some_and(|given| given <= 7_000), "{given:?}");
    assert_eq!(machines.there.pending(BUILDER)?, Vec::<PathBuf>::new());
    Ok(())
}

#[test]
fn the_answer_of_the_other_machine_decides_the_result() -> io::Result<()> {
    let machines = TwoMachines::new(Connection::Works, PROGRAM)?;
    let in_progress = json!({ "result": "in_progress" });
    let unknown = json!({ "result": "unknown", "detail": "a reason" });
    let ask = [None, Some("unknown"), Some("ask with status")];
    let stores_now = ["PENDING", "another task stores this message now"];
    let saved = [None, Some("saved"), None];
    let failed = [None, Some("failed"), None];
    let first_answers = [
        (in_progress.clone(), (stores_now, ask)),
        (unknown.clone(), (["PENDING", "a reason"], ask)),
    ];
    // The first reply is lost, so these are the answers to the second request.
    let later_answers = [
        (in_progress, (stores_now, ask)),
        (unknown, (["PENDING", "a reason"], ask)),
        (
            json!({ "result": "saved" }),
            (["KEPT", "the mailbox has the message"], saved),
        ),
        (
            json!({ "result": "claimed" }),
            (["KEPT", "a delivery has the message"], saved),
        ),
        (json!({ "result": "confirmed" }), RECORDED),
        (
            json!({ "result": "failed", "detail": "a reason" }),
            (["PENDING", "a reason"], ask),
        ),
        (
            json!({ "result": "delivery_failed", "at": "2026-01-02T03:04:05.000000Z" }),
            (
                [
                    "FAILED",
                    "the delivery failed at 2026-01-02T03:04:05.000000Z",
                ],
                failed,
            ),
        ),
    ];
    let rows =
        first_answers
            .into_iter()
            .map(|(answer, lines)| (reply(answer), String::new(), &["new"][..], lines))
            .chain(later_answers.into_iter().map(|(answer, lines)| {
                (String::new(), reply(answer), &["new", "retry"][..], lines)
            }));
    for (number, (first, later, expected_kinds, lines)) in rows.enumerate() {
        let headers = machines.here.root().join(format!("headers-{number}"));
        machines
            .here
            .add_recorder(SSH, &answers(&headers, &first, &later))?;
        let result = send(&machines.here, "builder", "text", &[])?;
        result.assert(lines);
        let headers = requests(&headers, &result)?;
        assert_eq!(kinds(&headers), expected_kinds, "{first}{later}");
    }
    assert_eq!(machines.there.pending(BUILDER)?, Vec::<PathBuf>::new());
    Ok(())
}

/// The headers in the file `headers`. Each one must have the message of `result`.
fn requests(headers: &Path, result: &SendResult) -> io::Result<Vec<Value>> {
    let headers: Vec<Value> = fs::read_to_string(headers)?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    for header in &headers {
        let id = header["message"]["id"].as_str();
        assert_eq!(id, result.id.as_deref(), "{header}");
    }
    Ok(headers)
}

fn kinds(headers: &[Value]) -> Vec<&str> {
    headers
        .iter()
        .filter_map(|header| header["kind"].as_str())
        .collect()
}

/// The reply line of the other machine with `answer`.
fn reply(mut answer: Value) -> String {
    answer["v"] = json!(1);
    answer["id"] = Value::Null;
    answer["bytes_read"] = json!(0);
    answer.to_string()
}

/// The script of an `ssh` that starts no command. It adds the header of each request to the file
/// `headers`. The first request gets the reply `first`, and each later one gets `later`. An empty
/// reply is a lost one.
fn answers(headers: &Path, first: &str, later: &str) -> String {
    format!(
        r#"headers='{}'
reply='{later}'
[ -e "$headers" ] || reply='{first}'
echo 'cargo-courier receive 1'
IFS= read -r line
printf '%s\n' "$line" >> "$headers"
while IFS= read -r line; do :; done
[ -n "$reply" ] || exit 255
printf '%s\n' "$reply"
"#,
        headers.display()
    )
}
