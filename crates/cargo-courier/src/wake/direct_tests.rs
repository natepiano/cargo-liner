//! Scenarios of the later checks of direct mail and of the notices after them.

use std::cell::Cell;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::path::PathBuf;
use std::thread;

use serde_json::Value;
use serde_json::json;

use super::notices_tests;
use super::notices_tests::NO_NOTICE;
use super::notices_tests::OWNER;
use super::notices_tests::Office;
use super::notices_tests::PRIVATE;
use super::notices_tests::SESSION;
use super::notices_tests::UNLISTED;
use super::notifier::FindOwner;
use super::pass::Pass;
use super::pass_tests;
use super::restore_tests;
use super::timer::Timers;
use super::wake_check::Checked;
use super::wake_check::WakeCheck;
use crate::budget::Budget;
use crate::budget::tests;
use crate::config::Settings;
use crate::identity::Checksum;
use crate::identity::DeliveryId;
use crate::identity::Family;
use crate::identity::MachineName;
use crate::identity::Priority;
use crate::mailbox::DAMAGED_ITEMS;
use crate::mailbox::DIRECT_CLAIMS;
use crate::mailbox::MailboxError;
use crate::mailbox::SCHEDULE_FILE;
use crate::mailbox::delivery_tests;
use crate::mailbox::delivery_tests::ScriptedTransport;
use crate::mailbox::direct;
use crate::mailbox::direct::KeepError;
use crate::mailbox::direct::QueueRow;
use crate::mailbox::direct::UnprovenMail;
use crate::mailbox::fixture;
use crate::mailbox::fixture::FAILS;
use crate::message::StoredMessage;
use crate::process::ProcessIdentity;
use crate::routing::RoutingError;
use crate::transport::Destination;
use crate::transport::ProvenRoute;
use crate::transport::ReceiptCheck;
use crate::transport::RouteError;
use crate::transport::StopReason;
use crate::transport::Submission;
use crate::transport::Transport;

/// The bytes that the command leaves to the later checks.
const BYTES: u64 = 1_000_000;
/// The seconds of the later checks after the submission.
const CHECKS: [u64; 4] = [30, 90, 300, LAST];
/// The position in the transcript when the command stores the record.
const FIRST_POSITION: u64 = 10;
const LAST: u64 = 900;
const NOT_FOUND: Answer = Answer::Check(ReceiptCheck::NotFound);
/// The seconds after the submission when the command stores the record.
const STORED: u64 = 3;

const ENDED: &str = "The process that had the conversation at the submission ended, and no \
     record in the transcript of that conversation shows that it read the message. If you send it \
     again, a second copy is possible.";
const NO_RECORD: &str = "The process that had the conversation at the submission still runs, and \
     the transcript of that conversation has no record of the message. Ask the recipient before \
     you send it again.";
const QUEUED: &str = "The process that had the conversation at the submission still runs, and \
     the message was in its input queue. It can read the message later. Do not send it again.";

/// A change of a message before its submission.
type Change = fn(&mut StoredMessage);

/// What one check gets from the route.
#[derive(Clone, Copy, Debug)]
enum Answer {
    Check(ReceiptCheck),
    RouteOff,
}

/// An entry in the place of a record.
#[derive(Clone, Copy, Debug)]
enum Damage {
    Content,
    Link,
    Folder,
}

/// When another process changes the record during a pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OtherChange {
    None,
    DuringCheck,
    DuringNotice,
}

/// A direct message that went out with no proof, and the mailbox of its recipient.
struct Direct {
    office:       Office,
    message:      StoredMessage,
    /// The answers to the next checks. After them, each check finds nothing.
    answers:      RefCell<VecDeque<Answer>>,
    other_change: Cell<OtherChange>,
}

impl Direct {
    /// A message that has no record yet.
    fn new(answers: &[Answer]) -> Self {
        let office = Office::new();
        Self {
            message: message(&office),
            answers: RefCell::new(answers.iter().copied().collect()),
            other_change: Cell::new(OtherChange::None),
            office,
        }
    }

    /// A message whose record names `process` as the process of the recipient.
    fn stored(process: &ProcessIdentity, answers: &[Answer]) -> Self {
        let direct = Self::new(answers);
        direct.keep(process, QueueRow::NotSeen, BYTES);
        direct
    }

    fn keep(&self, process: &ProcessIdentity, queue_row: QueueRow, read_bytes_left: u64) {
        let Office { machine, scene } = &self.office;
        let mail = Mail {
            message: &self.message,
            process,
            queue_row,
            read_bytes_left,
        };
        mail.keep(machine.fixture.root(), &machine.timers, &scene.settings)
            .unwrap();
    }

    fn find_route(&self, family: Family) -> Result<Box<dyn Transport>, RouteError> {
        self.change_at(OtherChange::DuringCheck);
        let answer = self.answers.borrow_mut().pop_front();
        match answer.unwrap_or(NOT_FOUND) {
            Answer::Check(check) => Ok(Box::new(ScriptedTransport {
                on_check: &advance,
                ..ScriptedTransport::with(&[], &[check])
            })),
            Answer::RouteOff => Err(RouteError::Off(family)),
        }
    }

    /// Runs one pass of the mailbox `seconds` after the submission.
    fn pass(&self, seconds: u64) { self.pass_with(&|_, _| Ok(pass_tests::owner()), seconds); }

    fn pass_with(&self, find_owner: &FindOwner<'_>, seconds: u64) {
        let Office { scene, .. } = &self.office;
        let ended = self
            .office
            .with_pass(scene, delivery_tests::after(seconds), |pass| {
                Pass {
                    find_route: &|family, _| self.find_route(family),
                    find_owner,
                    find_sender: &|address, _, _| {
                        self.change_at(OtherChange::DuringNotice);
                        notices_tests::find_sender(address)
                    },
                    ..pass
                }
                .run(&scene.recipient)
            });
        ended.unwrap();
    }

    /// Puts the record of a later submission in the place of this one when its time is `now`.
    fn change_at(&self, now: OtherChange) {
        if self.other_change.get() != now {
            return;
        }
        let mut record = self.record();
        record["submitted_at"] = json!(delivery_tests::after(LAST));
        record["checks_done"] = json!(1);
        record["direct"]["stage"] = json!({ "kind": "checking" });
        fs::write(self.file(), record.to_string()).unwrap();
    }

    /// Runs the pass of each later check. No notice comes before the last one.
    fn end_checks(&self) {
        let mut now = delivery_tests::after(STORED);
        for seconds in CHECKS {
            assert_eq!(self.office.counts(), [0, 0, 0], "{seconds}");
            assert_eq!(self.records().len(), 1, "{seconds}");
            now = self.office.next_pass(now);
            assert_eq!(now, delivery_tests::after(seconds));
            self.pass(seconds);
        }
    }

    fn records(&self) -> Vec<PathBuf> { records(&self.office) }

    /// The file of the one record.
    fn file(&self) -> PathBuf {
        let mut records = self.records();
        assert_eq!(records.len(), 1, "{records:?}");
        records.remove(0)
    }

    /// The place of the record `file` in the damaged items.
    fn kept(&self, file: &Path) -> PathBuf {
        fixture::damaged_folder(&self.office.folder()).join(file.file_name().unwrap())
    }

    /// The content of the one record.
    fn record(&self) -> Value { serde_json::from_slice(&fs::read(self.file()).unwrap()).unwrap() }

    /// The first part of each notice about the message.
    fn head(&self, elapsed: &str) -> String {
        format!(
            "Direct message {} from builder to director has no proof of a read {elapsed} after \
             its submission.",
            self.message.id
        )
    }
}

/// What the command knows about a message with no proof.
struct Mail<'a> {
    message:         &'a StoredMessage,
    process:         &'a ProcessIdentity,
    queue_row:       QueueRow,
    read_bytes_left: u64,
}

impl Mail<'_> {
    /// Stores the record as the command does.
    fn keep(&self, root: &Path, timers: &Timers, settings: &Settings) -> Result<(), KeepError> {
        let now = delivery_tests::after(STORED);
        let deadline = tests::ample().deadline;
        self.store(|mail| direct::keep(root, mail, now, timers, deadline, settings))
    }

    /// Gives `store` the facts that the command has.
    fn store<T>(&self, store: impl FnOnce(&UnprovenMail<'_>) -> T) -> T {
        let text = self.message.body.clone();
        let destination: Destination = serde_json::from_value(json!({
            "native_id": "session:11111111-1111-4111-8111-111111111111",
            "owner": { "kind": "staff", "staff_id": "s0a1b2c3d4e5" },
        }))
        .unwrap();
        store(&UnprovenMail {
            message:         self.message,
            destination:     &destination,
            submission:      &Submission {
                delivery: DeliveryId::new(),
                checksum: Checksum::of(&text),
                text,
            },
            route:           route(self.process),
            queue_row:       self.queue_row,
            submitted_at:    delivery_tests::due(),
            read_bytes_left: self.read_bytes_left,
        })
    }
}

/// An urgent message of `SESSION`.
fn message(office: &Office) -> StoredMessage {
    let mut message = office.message(SESSION, "body", delivery_tests::due());
    message.priority = Priority::Urgent;
    message
}

/// The records in the mailbox of the recipient.
fn records(office: &Office) -> Vec<PathBuf> {
    let [claims, _] = fixture::mail_folders(&office.folder());
    let files = fs::read_dir(claims).unwrap();
    files.map(|file| file.unwrap().path()).collect()
}

/// A route to a conversation of `process`.
fn route(process: &ProcessIdentity) -> ProvenRoute {
    serde_json::from_value(json!({
        "kind": "claude",
        "session": "session:11111111-1111-4111-8111-111111111111",
        "process": process,
        "courier": {
            "staff_id": "s00000000001",
            "session": "session:22222222-2222-4222-8222-222222222222",
            "generation": 1,
            "machine": "natedev",
        },
        "cursor": {
            "path": "/a.jsonl",
            "identity": { "device": 1, "inode": 2 },
            "position": { "after": { "offset": 3, "byte": FIRST_POSITION } },
        },
    }))
    .unwrap()
}

/// Moves the position of `route`, as each check of a transcript does.
fn advance(route: &mut ProvenRoute, _: &mut Budget) {
    let mut next = serde_json::to_value(&*route).unwrap();
    next["cursor"]["position"]["after"]["byte"] = json!(position(&next) + 1);
    *route = serde_json::from_value(next).unwrap();
}

/// The position of a stored route.
fn position(route: &Value) -> u64 {
    route["cursor"]["position"]["after"]["byte"]
        .as_u64()
        .unwrap()
}

/// This process, which runs during the whole test.
fn running() -> ProcessIdentity { ProcessIdentity::current(&mut tests::ample()).unwrap() }

/// A process that ended. A new process has its number.
fn ended() -> ProcessIdentity {
    ProcessIdentity {
        start: serde_json::from_value(json!("another start")).unwrap(),
        ..running()
    }
}

#[test]
fn a_message_with_no_proof_has_one_private_record_and_one_wake() {
    let direct = Direct::stored(&running(), &[]);
    let file = &direct.file();
    // No other user can read the record.
    assert_eq!(fs::metadata(file).unwrap().permissions().mode() & 0o077, 0);
    let content = fs::read_to_string(file).unwrap();
    assert!(content.contains(&direct.message.id.to_string()));
    assert!(!content.contains(PRIVATE), "{content}");
    let wake = pass_tests::stored_wake(&direct.office.scene).unwrap();
    assert_eq!(wake.armed_for, delivery_tests::after(CHECKS[0]));
    assert_eq!(pass_tests::starts(&direct.office.machine.calls()), 1);
}

#[test]
fn a_proof_at_each_later_check_ends_the_record_with_no_notice() {
    // With a process that ended, the last check still reads the transcript after the process.
    for process in [running(), ended()] {
        for (checks, seconds) in CHECKS.into_iter().enumerate() {
            let mut answers = vec![NOT_FOUND; checks];
            answers.push(Answer::Check(ReceiptCheck::Confirmed));
            let direct = Direct::stored(&process, &answers);
            for (number, earlier) in (0..).zip(&CHECKS[..checks]) {
                direct.pass(*earlier);
                // The next check starts at the new position.
                assert_eq!(
                    position(&direct.record()["route"]),
                    FIRST_POSITION + number + 1
                );
            }
            direct.pass(seconds);
            assert_eq!(direct.records(), Vec::<PathBuf>::new(), "{seconds}");
            assert_eq!(direct.office.counts(), [0, 0, 0], "{seconds}");
            assert!(direct.answers.borrow().is_empty(), "{seconds}");
        }
    }
}

#[test]
fn each_result_of_the_last_check_gives_its_text_one_time() {
    let queued = Answer::Check(ReceiptCheck::Queued);
    let shorter = Answer::Check(ReceiptCheck::Stopped(StopReason::Truncated));
    let stopped = |cause: &dyn ToString| {
        format!(
            "The last check did not end: {}. The result is not known. Ask the recipient before \
             you send it again.",
            cause.to_string()
        )
    };
    let cases: [(ProcessIdentity, QueueRow, &[Answer], String); 8] = [
        (ended(), QueueRow::NotSeen, &[], ENDED.to_owned()),
        (ended(), QueueRow::Seen, &[], ENDED.to_owned()),
        (running(), QueueRow::Seen, &[], QUEUED.to_owned()),
        // Only the first later check sees the row.
        (running(), QueueRow::NotSeen, &[queued], QUEUED.to_owned()),
        (running(), QueueRow::NotSeen, &[], NO_RECORD.to_owned()),
        // A check that stops is not the last one.
        (
            running(),
            QueueRow::NotSeen,
            &[shorter, Answer::RouteOff],
            NO_RECORD.to_owned(),
        ),
        (
            running(),
            QueueRow::NotSeen,
            &[NOT_FOUND, NOT_FOUND, NOT_FOUND, shorter],
            stopped(&StopReason::Truncated),
        ),
        (
            ended(),
            QueueRow::NotSeen,
            &[Answer::RouteOff; 4],
            stopped(&RouteError::Off(Family::Claude)),
        ),
    ];
    for (process, queue_row, answers, text) in cases {
        let direct = Direct::new(answers);
        direct.keep(&process, queue_row, BYTES);
        direct.end_checks();
        let expected = format!("{} {text}", direct.head("15 minutes"));
        // The later passes empty the mailbox and find nothing.
        for seconds in [LAST, LAST + 60] {
            direct.pass(seconds);
            assert_eq!(direct.office.counts(), [1, 0, 0], "{text}");
            assert_eq!(direct.office.one_notice(SESSION), expected);
        }
        let notice = direct.office.notices(SESSION).remove(0);
        assert_eq!(notice.priority, Priority::Urgent);
        assert_eq!(notice.reply_route, None);
    }
}

fn codex_route() -> ProvenRoute {
    serde_json::from_str(include_str!(
        "../../tests/fixtures/codex_history/route.json"
    ))
    .unwrap()
}

fn assert_codex_notice(queue_row: QueueRow, last: Answer, text: &str) {
    let direct = Direct::new(&[NOT_FOUND, NOT_FOUND, NOT_FOUND, last]);
    let Office { machine, scene } = &direct.office;
    let destination: Destination = serde_json::from_value(json!({
        "native_id": "codex:01900000-0000-7000-8000-000000000001",
        "owner": { "kind": "staff", "staff_id": "s00000000001" },
    }))
    .unwrap();
    let delivery = DeliveryId::new();
    let text_sent = format!("{}\n\nDelivery ID: {delivery}", direct.message.body);
    let mail = UnprovenMail {
        message: &direct.message,
        destination: &destination,
        submission: &Submission {
            delivery,
            checksum: Checksum::of(&text_sent),
            text: text_sent,
        },
        route: codex_route(),
        queue_row,
        submitted_at: delivery_tests::due(),
        read_bytes_left: BYTES,
    };
    direct::keep(
        machine.fixture.root(),
        &mail,
        delivery_tests::after(STORED),
        &machine.timers,
        tests::ample().deadline,
        &scene.settings,
    )
    .unwrap();
    direct.end_checks();
    assert_eq!(direct.office.counts(), [1, 0, 0]);
    assert_eq!(
        direct.office.one_notice(SESSION),
        format!("{} {text}", direct.head("15 minutes"))
    );
}

#[test]
fn a_codex_queue_reply_tells_the_sender_to_avoid_a_second_copy() {
    assert_codex_notice(
        QueueRow::Seen,
        NOT_FOUND,
        "The Codex queue of that conversation accepted the message and keeps it, also when the \
         process ends. It can still arrive. Do not send it again.",
    );
}

#[test]
fn no_codex_queue_reply_tells_the_sender_to_ask_the_recipient() {
    assert_codex_notice(
        QueueRow::NotSeen,
        NOT_FOUND,
        "Nothing shows that the Codex queue of that conversation has the message. It can still \
         arrive. Ask the recipient before you send it again.",
    );
}

#[test]
fn a_stopped_codex_check_reports_the_cause_even_after_a_queue_reply() {
    assert_codex_notice(
        QueueRow::Seen,
        Answer::Check(ReceiptCheck::Stopped(StopReason::Truncated)),
        &format!(
            "The last check did not end: {}. The result is not known. Ask the recipient before \
             you send it again.",
            StopReason::Truncated
        ),
    );
}

#[test]
fn a_record_with_no_bytes_left_ends_at_its_first_check() {
    let direct = Direct::new(&[Answer::Check(ReceiptCheck::Confirmed)]);
    direct.keep(&running(), QueueRow::NotSeen, 0);
    direct.pass(CHECKS[0]);
    assert_eq!(
        direct.office.one_notice(SESSION),
        format!(
            "{} The last check did not end: {}. The result is not known. Ask the recipient before \
             you send it again.",
            direct.head("30 seconds"),
            StopReason::Allowance
        )
    );
    assert_eq!(direct.records(), Vec::<PathBuf>::new());
    // No check ran.
    assert_eq!(direct.answers.borrow().len(), 1);
}

#[test]
fn the_owner_gets_an_alert_about_a_sender_that_no_notice_can_reach() {
    let unlisted = RoutingError::Unknown(UNLISTED.to_owned()).to_string();
    let cases: [(Change, &str); 3] = [
        (
            |message| message.reply_route = None,
            "the message has no reply route",
        ),
        (
            |message| {
                message.reply_route.as_mut().unwrap().machine =
                    MachineName::try_from("laptop").unwrap();
            },
            "the sender is on the machine `laptop`",
        ),
        (
            |message| {
                message.reply_route.as_mut().unwrap().address = UNLISTED.try_into().unwrap();
            },
            &unlisted,
        ),
    ];
    for (change, reason) in cases {
        let mut direct = Direct::new(&[]);
        change(&mut direct.message);
        direct.keep(&running(), QueueRow::NotSeen, BYTES);
        for seconds in [CHECKS[0], CHECKS[1], CHECKS[2]] {
            direct.pass(seconds);
        }
        // The record waits for its alert while nobody has the duty.
        direct.pass_with(&notices_tests::no_owner, LAST);
        assert_eq!(direct.office.counts(), [0, 0, 0], "{reason}");
        assert_eq!(direct.records().len(), 1, "{reason}");

        let next = LAST + direct.office.scene.settings.repair_interval.as_secs();
        assert_eq!(
            direct.office.next_pass(delivery_tests::after(LAST)),
            delivery_tests::after(next)
        );
        for _ in 0..2 {
            direct.pass(next);
            assert_eq!(direct.office.counts(), [0, 0, 1], "{reason}");
        }
        assert_eq!(
            direct.office.one_notice(OWNER),
            format!(
                "{} {NO_RECORD}\nThe sender builder {NO_NOTICE}: {reason}.",
                direct.head("15 minutes")
            )
        );
    }
}

#[test]
fn a_stop_after_the_notice_gives_no_second_copy() {
    let direct = Direct::stored(&running(), &[]);
    // A file in the place of the mailbox of the sender refuses the notice.
    let blocked = direct.office.folder_of(SESSION);
    fs::write(&blocked, "").unwrap();
    // A damaged item keeps the files of the mailbox after the end of the record.
    let folder = direct.office.folder();
    let damaged = fixture::damaged_folder(&folder);
    fs::create_dir(&damaged).unwrap();
    fs::write(damaged.join("item"), "").unwrap();
    direct.end_checks();
    assert_eq!(direct.office.counts(), [0, 0, 0]);
    let before = [direct.file(), fixture::schedule_file(&folder)]
        .map(|file| (fs::read(&file).unwrap(), file));

    fs::remove_file(blocked).unwrap();
    let next = LAST + direct.office.scene.settings.repair_interval.as_secs();
    direct.pass(next);
    assert_eq!(direct.office.counts(), [1, 0, 0]);
    assert_eq!(direct.records(), Vec::<PathBuf>::new());

    // The process stopped between the store of the notice and the end of the record.
    for (content, file) in before {
        fs::write(file, content).unwrap();
    }
    direct.pass(next);
    assert_eq!(direct.office.counts(), [1, 0, 0]);
    assert_eq!(direct.records(), Vec::<PathBuf>::new());
}

#[test]
fn a_stop_between_the_record_and_its_wake_is_repaired_by_the_next_pass() {
    let direct = Direct::new(&[]);
    let schedule = fixture::schedule_file(&direct.office.folder());
    let before = fs::read(&schedule).unwrap();
    direct.keep(&running(), QueueRow::NotSeen, BYTES);
    fs::write(schedule, before).unwrap();
    assert_eq!(pass_tests::stored_wake(&direct.office.scene), None);
    direct.pass(STORED);
    direct.end_checks();
    assert_eq!(direct.office.counts(), [1, 0, 0]);
}

#[test]
fn a_restore_arms_the_lost_wake_of_a_record() {
    let direct = Direct::stored(&running(), &[]);
    let Office { machine, scene } = &direct.office;
    let lost = pass_tests::stored_wake(scene).unwrap();
    fixture::forget_unit(machine.programs.path(), &lost.timer().unwrap());
    let checked = WakeCheck {
        now: delivery_tests::after(STORED),
        ..restore_tests::check(machine, &scene.settings)
    }
    .restore(scene.mailbox.id(), &mut tests::ample())
    .unwrap();
    assert_eq!(checked, Checked::Armed);
    let wake = pass_tests::stored_wake(scene).unwrap();
    assert_eq!(wake.armed_for, delivery_tests::after(CHECKS[0]));
    assert_ne!(wake.unit, lost.unit);
}

#[test]
fn a_cleanup_keeps_a_record_and_empties_the_mailbox_after_its_end() {
    let confirmed = Answer::Check(ReceiptCheck::Confirmed);
    let direct = Direct::stored(&running(), &[confirmed]);
    direct.office.change_schedule(|schedule| {
        schedule["deadlines"]["cleanup"] = json!(delivery_tests::after(STORED));
    });
    direct.pass(STORED);
    assert_eq!(direct.records().len(), 1);

    direct.pass(CHECKS[0]);
    assert_eq!(direct.records(), Vec::<PathBuf>::new());
    direct.pass(CHECKS[0]);
    let folder = direct.office.folder();
    let left: Vec<_> = fs::read_dir(&folder)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(left, [fixture::lock_file(&folder)]);
}

#[test]
fn two_commands_at_the_same_time_pass_no_limit() {
    let process = running();
    for (stored, accepted) in [(0, 2), (DIRECT_CLAIMS - 1, 1)] {
        let office = Office::new();
        let Office { machine, scene } = &office;
        let (root, timers, settings) = (machine.fixture.root(), &machine.timers, &scene.settings);
        let keep = |message: &StoredMessage| {
            Mail {
                message,
                process: &process,
                queue_row: QueueRow::NotSeen,
                read_bytes_left: BYTES,
            }
            .keep(root, timers, settings)
        };
        for _ in 0..stored {
            keep(&message(&office)).unwrap();
        }
        let messages = [message(&office), message(&office)];
        let results = thread::scope(|scope| {
            messages
                .each_ref()
                .map(|message| scope.spawn(move || keep(message)))
                .map(|command| command.join().unwrap())
        });
        for result in &results {
            assert!(
                matches!(
                    result,
                    Ok(()) | Err(KeepError::NoRecord(MailboxError::DirectClaimsFull))
                ),
                "{result:?}"
            );
        }
        assert_eq!(
            results.iter().filter(|result| result.is_ok()).count(),
            accepted
        );
        assert_eq!(records(&office).len(), stored + accepted);
    }
}

#[test]
fn a_store_that_fails_leaves_no_record() {
    let direct = Direct::new(&[]);
    let Office { machine, scene } = &direct.office;
    let process = running();
    let mail = Mail {
        message:         &direct.message,
        process:         &process,
        queue_row:       QueueRow::NotSeen,
        read_bytes_left: BYTES,
    };
    let root = machine.fixture.root();
    let [claims, _] = fixture::mail_folders(&direct.office.folder());
    let refused = fixture::with_fixed_names(&claims, || {
        mail.keep(root, &machine.timers, &scene.settings)
    });
    assert!(
        matches!(refused, Err(KeepError::NoRecord(_))),
        "{refused:?}"
    );
    assert_eq!(direct.records(), Vec::<PathBuf>::new());

    // The record is in its folder when the store of the schedule fails.
    let refused = fixture::with_fixed_names(&direct.office.folder(), || {
        mail.keep(root, &machine.timers, &scene.settings)
    });
    let error = refused.unwrap_err();
    assert!(matches!(error, KeepError::NoRecord(_)), "{error:?}");
    let cause = error.to_string();
    assert!(cause.contains(SCHEDULE_FILE), "{cause}");
    assert_eq!(direct.records(), Vec::<PathBuf>::new());

    let (timers, _programs) = fixture::scripted(FAILS);
    let refused = mail.keep(root, &timers, &scene.settings);
    assert!(
        matches!(refused, Err(KeepError::NoRecord(MailboxError::Wake(_)))),
        "{refused:?}"
    );
    assert_eq!(direct.records(), Vec::<PathBuf>::new());
}

#[test]
fn a_record_that_cannot_be_removed_after_a_failed_wake_still_has_its_checks() {
    let direct = Direct::new(&[]);
    let Office { machine, scene } = &direct.office;
    let folder = direct.office.folder();
    // The start of the timer fails, and then no file of the mailbox can change.
    let (timers, _programs) =
        fixture::scripted(&format!("chmod 500 '{}'; {FAILS}", folder.display()));
    let mail = Mail {
        message:         &direct.message,
        process:         &running(),
        queue_row:       QueueRow::NotSeen,
        read_bytes_left: BYTES,
    };
    let kept = mail.keep(machine.fixture.root(), &timers, &scene.settings);
    // This makes the folder writable again.
    fixture::with_fixed_names(&folder, || ());
    assert!(
        matches!(kept, Err(KeepError::RecordStays(MailboxError::Wake(_)))),
        "{kept:?}"
    );
    assert_eq!(direct.records().len(), 1);
    for seconds in CHECKS {
        assert_eq!(direct.office.counts(), [0, 0, 0], "{seconds}");
        direct.pass(seconds);
    }
    assert_eq!(direct.office.counts(), [1, 0, 0]);
    assert_eq!(direct.records(), Vec::<PathBuf>::new());
}

#[test]
fn a_record_of_a_mailbox_that_a_cleanup_emptied_is_stored_at_the_second_try() {
    let direct = Direct::new(&[]);
    let Office { machine, scene } = &direct.office;
    let folder = direct.office.folder();
    let opened = Cell::new(0);
    let open = |budget: &mut Budget| {
        let mailbox = fixture::open_at(machine.fixture.root(), &scene.settings, budget);
        opened.set(opened.get() + 1);
        if opened.get() == 1 {
            // A cleanup leaves only the lock file.
            for entry in fs::read_dir(&folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    fs::remove_dir_all(path).unwrap();
                } else if path != fixture::lock_file(&folder) {
                    fs::remove_file(path).unwrap();
                }
            }
        }
        mailbox
    };
    let mail = Mail {
        message:         &direct.message,
        process:         &running(),
        queue_row:       QueueRow::NotSeen,
        read_bytes_left: BYTES,
    };
    let now = delivery_tests::after(STORED);
    let deadline = tests::ample().deadline;
    let timers = &machine.timers;
    mail.store(|mail| direct::keep_in(open, mail, now, timers, deadline, &scene.settings))
        .unwrap();
    assert_eq!(opened.get(), 2);
    assert_eq!(direct.records().len(), 1);
    direct.end_checks();
    assert_eq!(direct.office.counts(), [1, 0, 0]);
}

#[test]
fn a_record_that_another_process_changed_stays() {
    // The proof belongs to the submission before the change.
    let confirmed = Answer::Check(ReceiptCheck::Confirmed);
    let direct = Direct::stored(&running(), &[confirmed]);
    direct.other_change.set(OtherChange::DuringCheck);
    direct.pass(CHECKS[0]);
    assert!(direct.answers.borrow().is_empty());
    assert_eq!(direct.office.counts(), [0, 0, 0]);
    let later = json!(delivery_tests::after(LAST));
    assert_eq!(direct.record()["submitted_at"], later);

    let direct = Direct::stored(&running(), &[]);
    direct.other_change.set(OtherChange::DuringNotice);
    direct.end_checks();
    assert_eq!(direct.office.counts(), [1, 0, 0]);
    assert_eq!(direct.record()["submitted_at"], later);
}

#[test]
fn a_damaged_record_that_cannot_move_gives_one_alert_and_stays() {
    for is_full in [true, false] {
        let direct = Direct::stored(&running(), &[]);
        let path = direct.file();
        fs::write(&path, "{").unwrap();
        let damaged = fixture::damaged_folder(&direct.office.folder());
        if is_full {
            fs::create_dir(&damaged).unwrap();
            for item in 0..DAMAGED_ITEMS {
                fs::write(damaged.join(item.to_string()), "").unwrap();
            }
        } else {
            fs::write(&damaged, "").unwrap();
        }
        for seconds in [STORED, CHECKS[0], CHECKS[1], LAST] {
            direct.pass(seconds);
        }
        assert_eq!(direct.office.counts(), [0, 0, 1], "{is_full}");
        assert_names(&direct.office.one_notice(OWNER), &path);
        assert_eq!(direct.records(), [path]);
        // No later pass sends the alert again.
        let schedule = direct.office.scene.schedule();
        assert_eq!(schedule["notices"][0]["state"], "sent");
        assert_eq!(schedule["deadlines"]["notice"], Value::Null);
    }
}

#[test]
fn a_damaged_record_moves_to_the_damaged_items_with_one_alert() {
    for damage in [Damage::Content, Damage::Link, Damage::Folder] {
        let direct = Direct::stored(&running(), &[]);
        let path = direct.file();
        let outside = fixture::folder();
        let target = outside.path().join("record");
        match damage {
            Damage::Content => fs::write(&path, "{").unwrap(),
            // A link to a good record is a good record.
            Damage::Link => {
                fs::write(&path, "{").unwrap();
                fs::rename(&path, &target).unwrap();
                symlink(&target, &path).unwrap();
            },
            Damage::Folder => {
                fs::remove_file(&path).unwrap();
                fs::create_dir(&path).unwrap();
            },
        }
        // The first pass asks for the alert, and the second one sends it.
        for seconds in [STORED, CHECKS[0], CHECKS[1], LAST] {
            direct.pass(seconds);
        }
        assert_eq!(direct.office.counts(), [0, 0, 1], "{damage:?}");
        assert_eq!(direct.records(), Vec::<PathBuf>::new());
        let kept = direct.kept(&path);
        assert_names(&direct.office.one_notice(OWNER), &kept);
        match damage {
            Damage::Content => assert_eq!(fs::read_to_string(&kept).unwrap(), "{"),
            Damage::Link => {
                assert_eq!(fs::read_link(&kept).unwrap(), target);
                assert_eq!(fs::read_to_string(target).unwrap(), "{");
            },
            Damage::Folder => assert!(kept.is_dir()),
        }
        assert_eq!(direct.office.scene.schedule()["notices"], json!([]));
    }
}

#[test]
fn an_alert_after_a_stop_names_the_moved_record() {
    let direct = Direct::stored(&running(), &[]);
    let path = direct.file();
    fs::write(&path, "{").unwrap();
    // The second pass moves the record, and the alert finds no owner.
    for seconds in [STORED, CHECKS[0]] {
        direct.pass_with(&notices_tests::no_owner, seconds);
    }
    let kept = direct.kept(&path);
    assert!(kept.is_file());
    assert_eq!(direct.records(), Vec::<PathBuf>::new());
    assert_eq!(direct.office.counts(), [0, 0, 0]);

    let interval = direct.office.scene.settings.repair_interval;
    direct.pass(CHECKS[0] + interval.as_secs());
    assert_eq!(direct.office.counts(), [0, 0, 1]);
    assert_names(&direct.office.one_notice(OWNER), &kept);
    assert_eq!(direct.office.scene.schedule()["notices"], json!([]));
}

/// Requires that the alert about a damaged record names `path`.
fn assert_names(alert: &str, path: &Path) {
    let start = format!(
        "The delivery record {} is damaged or absent.",
        path.display()
    );
    assert!(alert.starts_with(&start), "{alert}");
}

#[test]
fn a_fast_time_fault_keeps_the_direct_record_until_a_check_can_run() {
    let mut direct = Direct::stored(&running(), &[Answer::Check(ReceiptCheck::Confirmed)]);
    let before = direct.record();
    let fast = direct.office.scene.settings.waits.fast.clone();
    direct.office.scene.settings.waits.fast = Settings::load(fixture::folder().path()).waits.fast;
    let settings = &direct.office.scene.settings;
    let ages = &settings.receipts.check_ages;
    let first = ages[1].as_secs();
    let late = ages.last().unwrap().as_secs() + 1;
    let interval = settings.repair_interval.as_secs();
    for seconds in [first, late, late + interval] {
        direct.pass(seconds);
        assert_eq!(direct.record(), before);
        assert_eq!(direct.answers.borrow().len(), 1);
        assert_eq!(direct.office.counts(), [0, 0, 1]);
        let scene = &direct.office.scene;
        assert_eq!(
            pass_tests::stored_wake(scene).unwrap().armed_for,
            delivery_tests::after(seconds).plus(scene.settings.repair_interval)
        );
    }
    direct.office.scene.settings.waits.fast = fast;
    direct.pass(late + 2 * interval);
    assert_eq!(direct.records(), Vec::<PathBuf>::new());
    assert_eq!(direct.answers.borrow().len(), 0);
    assert_eq!(direct.office.counts(), [0, 0, 1]);
}
