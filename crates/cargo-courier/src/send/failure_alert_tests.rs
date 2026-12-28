//! Scenarios of the marks and of the alerts, with a scripted mailbox of the owner.

use std::collections::BTreeSet;
use std::fs;
use std::fs::File;
use std::io;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Barrier;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;
use std::time::SystemTime;

use serde_json::Value;
use serde_json::json;
use tempfile::TempDir;

use super::constants::DIRECT_FAILURES_FOLDER;
use super::constants::MACHINE_FAILURES_FOLDER;
use super::constants::OPEN_SUFFIX;
use super::constants::SENT_SUFFIX;
use super::constants::SESSION_RECORDS_MARK;
use super::constants::WAIT_TIMES_MARK;
use super::direct::DirectError;
use super::failure_alert;
use super::failure_alert::AlertError;
use super::failure_alert::AlertTime;
use super::failure_alert::ConditionChange;
use super::failure_alert::FailureAlerts;
use super::failure_alert::Listing;
use super::failure_mark::MarkError;
use crate::budget::tests;
use crate::budget::tests::STOP;
use crate::config::Settings;
use crate::constants::SHUTDOWN_HEADROOM;
use crate::constants::STAFF_MAILBOX_PREFIX;
use crate::identity::Family;
use crate::identity::MailboxId;
use crate::identity::Priority;
use crate::mailbox;
use crate::mailbox::AdmitRefusal;
use crate::mailbox::AdmitRequest;
use crate::mailbox::delivery::Delivered;
use crate::mailbox::fixture;
use crate::mailbox::fixture::Fixture;
use crate::mailbox::fixture::MAILBOX;
use crate::mailbox::fixture::SECOND_MAILBOX;
use crate::message::Hold;
use crate::message::Protection;
use crate::message::QuietPeriod;
use crate::message::Sender;
use crate::message::StoredMessage;
use crate::outcome::Outcome;
use crate::outcome::Report;
use crate::remote::Answer;
use crate::routing::RoutingError;
use crate::shared_fixture;
use crate::transport::RejectionReason;
use crate::transport::RouteError;
use crate::transport::SessionRecords;
use crate::wake::notifier::NoticeError;
use crate::wake::slots::SlotError;
use crate::wake::timer::TimerError;

const BODY: &str = "a text for the recipient only";
const LIMIT: u64 = 1_000;
const THIRD_MAILBOX: &str = "staff-s0a1b2c3d4e8";

const ABOVE_LIMIT: SessionRecords = SessionRecords::AboveLimit { limit: LIMIT };
const NEAR_LIMIT: SessionRecords = SessionRecords::NearLimit {
    bytes: 800,
    limit: LIMIT,
};
const READ_LIMIT: RouteError = RouteError::ReadLimit {
    allowance: 10,
    read:      9,
};

/// Puts something that is not a file in the place of a mark.
type MakeObstacle = fn(&Path) -> io::Result<()>;

/// The state folder of a machine and the mailbox of its owner.
pub(super) struct Scene {
    root:       TempDir,
    settings:   Settings,
    /// The text of each stored alert.
    alerts:     Mutex<Vec<String>>,
    /// The mailbox of the owner takes no alert.
    is_refused: AtomicBool,
    message:    StoredMessage,
}

impl Scene {
    pub(super) fn new() -> Self {
        let root = fixture::folder();
        Self {
            settings: shared_fixture::settings(root.path()),
            root,
            alerts: Mutex::default(),
            is_refused: AtomicBool::new(false),
            message: fixture::message(BODY),
        }
    }

    /// The alerts of the machine. No recipient has a readable staff record.
    fn failures(&self) -> FailureAlerts<'_> {
        FailureAlerts {
            state_root:   self.root.path().to_owned(),
            store:        Box::new(|text, _| {
                if self.is_refused.load(Ordering::Relaxed) {
                    return Err(NoticeError::NoTimers);
                }
                self.alerts.lock().unwrap().push(text);
                Ok(())
            }),
            find_listing: Box::new(|_, _| Err(RoutingError::NoIndex)),
            alert_time:   AlertTime::Each,
            settings:     &self.settings,
        }
    }

    pub(super) fn with_stopped_timer(
        &self,
        advance: Duration,
        send: impl FnOnce(&StoredMessage, FailureAlerts<'_>),
    ) -> Fixture {
        let (timers, programs) = fixture::scripted(STOP);
        let mailbox = Fixture::new();
        let alerts = FailureAlerts {
            store: Box::new(|text, budget| {
                let mut message = fixture::message(&text);
                message.priority = Priority::Urgent;
                let now = message.sent_at;
                let request = AdmitRequest {
                    message,
                    quiet: QuietPeriod::None,
                    hold: Hold::Active,
                    protection: Protection::Protected,
                };
                tests::after_signal(programs.path(), budget.deadline, advance, || {
                    mailbox::admit_with(
                        mailbox.root(),
                        &request,
                        now,
                        &timers,
                        &mailbox.settings,
                        budget,
                    )
                })?;
                Ok(())
            }),
            ..self.failures()
        };
        send(&self.message, alerts);
        assert_eq!(self.marks(DIRECT_FAILURES_FOLDER), BTreeSet::new());

        let folder = mailbox.root().join(MAILBOX);
        let [_, pending] = fixture::mail_folders(&folder);
        assert!(fs::read_dir(pending).unwrap().next().is_none());
        mailbox
    }

    /// Ends a direct delivery of `message` with `result`.
    fn end_direct(
        &self,
        message: &StoredMessage,
        result: &Result<Report, DirectError>,
    ) -> Result<(), AlertError> {
        self.failures()
            .after_delivery(ConditionChange::after_direct(message, result))
    }

    fn fail(&self, message: &StoredMessage, error: impl Into<DirectError>) {
        self.end_direct(message, &Err(error.into())).unwrap();
    }

    fn confirm(&self, message: &StoredMessage) {
        let confirmed = Report::from(Answer::Confirmed);
        self.end_direct(message, &Ok(confirmed)).unwrap();
    }

    fn end_stored(&self, recipient: &MailboxId, delivered: Delivered) {
        self.failures()
            .after_delivery(ConditionChange::after_stored(recipient, &Ok(delivered)))
            .unwrap();
    }

    fn search(&self, session_records: SessionRecords) {
        self.failures().after_search(session_records).unwrap();
    }

    fn count(&self) -> usize { self.alerts.lock().unwrap().len() }

    fn last_alert(&self) -> String { self.alerts.lock().unwrap().last().unwrap().clone() }

    /// The names of the marks in `folder`, which can be absent.
    fn marks(&self, folder: &str) -> BTreeSet<String> {
        let folder = self.root.path().join(folder);
        if !folder.exists() {
            return BTreeSet::new();
        }
        fs::read_dir(folder)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                assert_eq!(entry.metadata().unwrap().len(), 0);
                entry.file_name().into_string().unwrap()
            })
            .collect()
    }

    /// The path of the open mark of the recipient.
    fn open_mark(&self) -> PathBuf {
        let name = format!("{}{OPEN_SUFFIX}", self.message.mailbox());
        self.root.path().join(DIRECT_FAILURES_FOLDER).join(name)
    }
}

/// The message for the owner of the second mailbox.
fn second_message() -> StoredMessage {
    let message = serde_json::to_string(&fixture::message(BODY)).unwrap();
    let [first, second] = [MAILBOX, SECOND_MAILBOX].map(|mailbox| {
        mailbox
            .strip_prefix(STAFF_MAILBOX_PREFIX)
            .unwrap()
            .to_owned()
    });
    let message: StoredMessage = serde_json::from_str(&message.replace(&first, &second)).unwrap();
    assert_eq!(message.mailbox().to_string(), SECOND_MAILBOX);
    message
}

fn sent_mark(message: &StoredMessage) -> String { format!("{}{SENT_SUFFIX}", message.mailbox()) }

/// Writes an open mark whose last change was at `changed_at`.
fn write_mark(path: &Path, changed_at: SystemTime) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    File::create(path)
        .unwrap()
        .set_modified(changed_at)
        .unwrap();
}

#[test]
fn one_condition_gives_one_alert_until_a_message_arrives() {
    let scene = Scene::new();
    let message = &scene.message;
    scene.fail(message, SlotError::Busy);
    let alert = scene.last_alert();
    let start = format!(
        "The direct message {} to staff:{} failed, and this command sent nothing to the \
         recipient. \
         Cause: each slot is in use. ",
        message.id,
        MAILBOX.strip_prefix(STAFF_MAILBOX_PREFIX).unwrap()
    );
    assert!(alert.starts_with(&start), "{alert}");
    assert!(!alert.contains(BODY), "{alert}");
    assert!(!alert.contains('\n'), "{alert}");

    scene.fail(message, RouteError::NoCourier);
    let uncertain = Report::new(Outcome::Pending, "uncertain".to_owned());
    scene.end_direct(message, &Ok(uncertain)).unwrap();
    scene.fail(message, RouteError::NoCourier);
    assert_eq!(scene.count(), 1);
    let second = second_message();
    scene.fail(&second, RouteError::NoCourier);
    assert_eq!(scene.count(), 2);

    scene.confirm(message);
    let marks = scene.marks(DIRECT_FAILURES_FOLDER);
    assert_eq!(marks, BTreeSet::from([sent_mark(&second)]));
    scene.fail(message, SlotError::Busy);
    assert_eq!(scene.count(), 3);

    // The recipient has the complete message, also when it did not read it yet.
    let submitted = Report::new(Outcome::Sent, "submitted".to_owned());
    scene.end_direct(message, &Ok(submitted)).unwrap();
    scene.fail(message, SlotError::Busy);
    assert_eq!(scene.count(), 4);
}

#[test]
fn only_a_fault_gives_an_alert() {
    let now = fixture::message(BODY).sent_at;
    let no_faults: [DirectError; 6] = [
        DirectError::Moved,
        DirectError::Later(now),
        RouteError::Off(Family::Claude).into(),
        RouteError::NotLive.into(),
        RejectionReason::Stopped.into(),
        RoutingError::Unknown("builder".to_owned()).into(),
    ];
    // The search for the session records gives these two their alert.
    let machine_faults = [
        RouteError::SessionRecordsTooLarge(LIMIT).into(),
        RejectionReason::SessionRecordsTooLarge(LIMIT).into(),
    ];
    let scene = Scene::new();
    for error in no_faults.into_iter().chain(machine_faults) {
        scene.fail(&scene.message, error);
    }
    assert_eq!(scene.count(), 0);
    assert_eq!(scene.marks(DIRECT_FAILURES_FOLDER), BTreeSet::new());

    let faults: [DirectError; 6] = [
        SlotError::Busy.into(),
        RouteError::NoCourier.into(),
        RouteError::UnknownAccount.into(),
        RejectionReason::NothingWritten("a cause".to_owned()).into(),
        RejectionReason::Refused.into(),
        RoutingError::NoIndex.into(),
    ];
    for error in faults {
        let scene = Scene::new();
        let text = error.to_string();
        scene.fail(&scene.message, error);
        assert_eq!(scene.count(), 1, "{text}");
        assert!(scene.last_alert().contains(&text), "{text}");
    }
}

#[test]
fn a_notice_that_fails_gives_no_alert() {
    let mut scene = Scene::new();
    scene.message.from = Sender::delivery_service();
    scene.fail(&scene.message, SlotError::Busy);
    assert_eq!(scene.count(), 0);
    assert_eq!(scene.marks(DIRECT_FAILURES_FOLDER), BTreeSet::new());
}

#[test]
fn an_alert_that_is_not_stored_leaves_no_mark() {
    let scene = Scene::new();
    scene.is_refused.store(true, Ordering::Relaxed);
    let result = scene.end_direct(&scene.message, &Err(SlotError::Busy.into()));
    assert!(matches!(
        result,
        Err(AlertError::Store(NoticeError::NoTimers))
    ));
    assert_eq!(scene.marks(DIRECT_FAILURES_FOLDER), BTreeSet::new());

    // A timer that stops during admission must also leave the next alert free to start.
    let time = Duration::from_secs(1);
    let deadline = tests::controlled(time);
    let mailbox = scene.with_stopped_timer(time / 2, |message, mut alerts| {
        alerts.alert_time = AlertTime::Until(deadline);
        let failed = Err(SlotError::Busy.into());
        let result = alerts.after_delivery(ConditionChange::after_direct(message, &failed));
        assert!(
            matches!(
                result,
                Err(AlertError::Store(NoticeError::Admission(
                    AdmitRefusal::WakeFailed(TimerError::Deadline(_))
                )))
            ),
            "{result:?}"
        );
    });
    assert_eq!(
        deadline.clock.now(),
        tests::end(deadline).checked_sub(time / 2).unwrap()
    );
    let folder = mailbox.root().join(MAILBOX);
    let schedule: Value =
        serde_json::from_slice(&fs::read(fixture::schedule_file(&folder)).unwrap()).unwrap();
    assert_eq!(schedule["reservations"], json!([]));

    scene.is_refused.store(false, Ordering::Relaxed);
    scene.fail(&scene.message, SlotError::Busy);
    assert_eq!(scene.count(), 1);
}

#[test]
fn the_alerts_of_one_command_end_at_the_same_time() {
    let scene = Scene::new();
    let stores = AtomicUsize::new(0);
    let failure_alerts = FailureAlerts {
        // This store ends only at the deadline.
        store: Box::new(|_, budget| {
            stores.fetch_add(1, Ordering::Relaxed);
            let left = budget.deadline.remaining().map_err(TimerError::from)?;
            budget.deadline.clock.advance(left);
            budget.deadline.remaining().map_err(TimerError::from)?;
            Ok(())
        }),
        alert_time: AlertTime::Until(tests::controlled(
            SHUTDOWN_HEADROOM + Duration::from_millis(50),
        )),
        ..scene.failures()
    };
    let failed = Err(SlotError::Busy.into());
    let condition_change = ConditionChange::after_direct(&scene.message, &failed);
    let first = failure_alerts.after_search(NEAR_LIMIT);
    assert!(matches!(first, Err(AlertError::Store(_))), "{first:?}");
    let second = failure_alerts.after_delivery(condition_change);
    assert!(matches!(second, Err(AlertError::Time(_))), "{second:?}");
    assert_eq!(stores.load(Ordering::Relaxed), 1);
    for folder in [DIRECT_FAILURES_FOLDER, MACHINE_FAILURES_FOLDER] {
        assert_eq!(scene.marks(folder), BTreeSet::new());
    }

    scene.fail(&scene.message, SlotError::Busy);
    assert_eq!(scene.count(), 1);
}

#[test]
fn senders_that_fail_at_the_same_time_give_one_alert() {
    // The runner ends the test before a current mark can become old.
    let time_limit = Duration::from_hours(1);
    // Without a mark, with an abandoned one, and with one that a process uses.
    for (age, expected) in [(None, 1), (Some(time_limit), 1), (Some(Duration::ZERO), 0)] {
        let mut scene = Scene::new();
        scene.settings.waits.short = Ok(time_limit);
        if let Some(age) = age {
            write_mark(&scene.open_mark(), SystemTime::now() - age);
        }
        let start = Barrier::new(4);
        thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    start.wait();
                    scene.fail(&scene.message, SlotError::Busy);
                });
            }
        });
        assert_eq!(scene.count(), expected, "{age:?}");
    }
}

#[test]
fn a_mark_with_a_time_after_now_is_abandoned() {
    let scene = Scene::new();
    write_mark(
        &scene.open_mark(),
        SystemTime::now() + Duration::from_hours(1),
    );
    scene.fail(&scene.message, SlotError::Busy);
    assert_eq!(scene.count(), 1);
    let marks = scene.marks(DIRECT_FAILURES_FOLDER);
    assert_eq!(marks, BTreeSet::from([sent_mark(&scene.message)]));
}

#[test]
fn a_link_or_a_folder_in_the_place_of_a_mark_is_an_error() {
    let make_link: MakeObstacle = |path| symlink(path.with_extension("absent"), path);
    let make_folder: MakeObstacle = |path| fs::create_dir(path);
    for make in [make_link, make_folder] {
        for ending in [OPEN_SUFFIX, SENT_SUFFIX] {
            let scene = Scene::new();
            let name = format!("{}{ending}", scene.message.mailbox());
            let path = scene.open_mark().with_file_name(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            make(&path).unwrap();
            let error = scene
                .end_direct(&scene.message, &Err(SlotError::Busy.into()))
                .unwrap_err();
            assert!(
                matches!(
                    &error,
                    AlertError::Mark(MarkError::Unusable { path: found, .. }) if *found == path
                ),
                "{error}"
            );
            assert_eq!(scene.count(), 0);
        }
    }
}

#[test]
fn a_mark_that_cannot_be_removed_keeps_no_other_one() {
    let scene = Scene::new();
    for message in [&scene.message, &second_message()] {
        scene.fail(message, SlotError::Busy);
    }
    let folder = scene.root.path().join(DIRECT_FAILURES_FOLDER);
    let stuck = [OPEN_SUFFIX, SENT_SUFFIX].map(|ending| format!("{THIRD_MAILBOX}{ending}"));
    for name in &stuck {
        fs::create_dir(folder.join(name)).unwrap();
    }
    let failure_alerts = FailureAlerts {
        find_listing: Box::new(|_, _| Ok(Listing::Unlisted)),
        ..scene.failures()
    };
    let result = failure_alerts.expire_marks(8, &mut tests::ample());
    assert!(
        matches!(result, Err(AlertError::Mark(MarkError::Unusable { .. }))),
        "{result:?}"
    );
    let left: BTreeSet<_> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(left, BTreeSet::from(stuck));
}

#[test]
fn the_cleanup_removes_only_the_marks_of_unlisted_recipients() {
    let scene = Scene::new();
    let second = second_message();
    let [first_mark, second_mark] = [sent_mark(&scene.message), sent_mark(&second)];
    for message in [&scene.message, &second] {
        scene.fail(message, SlotError::Busy);
    }
    scene.search(NEAR_LIMIT);
    let folder = scene.root.path().join(DIRECT_FAILURES_FOLDER);
    fs::write(folder.join("other"), "").unwrap();

    let expire = |failure_alerts: FailureAlerts<'_>, limit| {
        let result = failure_alerts.expire_marks(limit, &mut tests::ample());
        (result.is_ok(), scene.marks(DIRECT_FAILURES_FOLDER).len())
    };
    // The staff record cannot be read.
    assert_eq!(expire(scene.failures(), 8), (false, 3));
    let first = scene.message.mailbox();
    let with_first = || FailureAlerts {
        find_listing: Box::new(|recipient, _| {
            Ok(if *recipient == first {
                Listing::Listed
            } else {
                Listing::Unlisted
            })
        }),
        ..scene.failures()
    };
    assert_eq!(expire(with_first(), 0), (true, 3));
    assert_eq!(expire(with_first(), 8), (true, 2));
    let marks = scene.marks(DIRECT_FAILURES_FOLDER);
    assert!(marks.contains(&first_mark) && !marks.contains(&second_mark));
    let marks = scene.marks(MACHINE_FAILURES_FOLDER);
    assert_eq!(
        marks,
        BTreeSet::from([format!("{SESSION_RECORDS_MARK}{SENT_SUFFIX}")])
    );

    // A machine with no failed delivery has no folder for the marks.
    let scene = Scene::new();
    let result = scene.failures().expire_marks(8, &mut tests::ample());
    assert!(result.is_ok());
}

#[test]
fn large_session_records_give_one_alert_for_the_machine() {
    let scene = Scene::new();
    for records in [SessionRecords::NotSearched, SessionRecords::Small] {
        scene.search(records);
        assert_eq!(scene.count(), 0);
        assert!(!scene.root.path().join(MACHINE_FAILURES_FOLDER).exists());
    }
    scene.search(NEAR_LIMIT);
    let start = "The session records of Claude on this machine have 800 bytes. The limit is 1000 \
                 bytes. ";
    let alert = scene.last_alert();
    assert!(alert.starts_with(start), "{alert}");

    // The next steps of the same condition, for two recipients.
    scene.search(ABOVE_LIMIT);
    scene.fail(&scene.message, RouteError::SessionRecordsTooLarge(LIMIT));
    scene.fail(
        &second_message(),
        RejectionReason::SessionRecordsTooLarge(LIMIT),
    );
    // A delivery with no search does not end the condition, and a confirmed one also does not.
    scene.search(SessionRecords::NotSearched);
    scene.confirm(&scene.message);
    scene.search(NEAR_LIMIT);
    assert_eq!(scene.count(), 1);
    assert_eq!(scene.marks(DIRECT_FAILURES_FOLDER), BTreeSet::new());

    scene.search(SessionRecords::Small);
    assert_eq!(scene.marks(MACHINE_FAILURES_FOLDER), BTreeSet::new());
    scene.search(ABOVE_LIMIT);
    assert_eq!(scene.count(), 2);
    let alert = scene.last_alert();
    assert!(alert.contains(" have more than 1000 bytes. "), "{alert}");
}

#[test]
fn the_read_limit_gives_one_alert_for_direct_and_stored_mail() {
    let scene = Scene::new();
    let recipient = scene.message.mailbox();
    // The search ends no condition of a recipient.
    scene.fail(&scene.message, READ_LIMIT);
    scene.search(SessionRecords::Small);
    let too_large = RouteError::ReadsTooLarge {
        allowance: 10,
        required:  20,
    };
    for error in [READ_LIMIT, too_large] {
        scene.end_stored(&recipient, Delivered::RouteRefused(error));
    }
    assert_eq!(scene.count(), 1);
    let alert = scene.last_alert();
    let end = "because the files that it must read are too large. Cause: the attempt read 9 of \
               the 10 bytes that it permits before the write. Stored mail waits, and direct mail \
               fails.";
    assert!(alert.ends_with(end), "{alert}");

    // Another recipient, another cause and a delivery with no proof do not end the condition.
    scene.end_stored(&second_message().mailbox(), Delivered::Confirmed);
    for delivered in [
        Delivered::Submitted,
        Delivered::SlotBusy,
        Delivered::RouteRefused(RouteError::NoCourier),
    ] {
        scene.end_stored(&recipient, delivered);
    }
    scene.end_stored(&recipient, Delivered::RouteRefused(READ_LIMIT));
    assert_eq!(scene.count(), 1);

    scene.search(NEAR_LIMIT);
    assert_eq!(scene.count(), 2);
    scene.end_stored(&recipient, Delivered::Confirmed);
    assert_eq!(scene.marks(DIRECT_FAILURES_FOLDER), BTreeSet::new());
    scene.end_stored(&recipient, Delivered::RouteRefused(READ_LIMIT));
    assert_eq!(scene.count(), 3);
}

#[cfg(target_os = "linux")]
#[test]
fn the_third_end_opens_one_alert_for_direct_and_stored_mail() {
    let scene = Scene::new();
    let message = &scene.message;
    let recipient = message.mailbox();
    let third = || RouteError::ThirdEnd {
        until:   "12:00".to_owned(),
        account: "/example/account".to_owned(),
        cause:   "oom-kill, status 9".to_owned(),
        peak:    "456 bytes".to_owned(),
    };
    scene.fail(message, RouteError::ServerPaused("12:00".to_owned()));
    scene.end_stored(&recipient, Delivered::RouteRefused(third()));
    scene.fail(message, third());
    assert_eq!(scene.count(), 1);
    for fact in ["/example/account", "oom-kill", "456 bytes"] {
        assert!(scene.last_alert().contains(fact));
    }
    scene.confirm(message);
    scene.fail(message, third());
    assert_eq!(scene.count(), 2);
}

#[test]
fn a_wait_fault_has_one_notice_until_repair() {
    let mut scene = Scene::new();
    scene.settings.waits.short = Settings::load(fixture::folder().path()).waits.short;
    for _ in 0..2 {
        scene.failures().wait_times("send");
    }
    assert_eq!(scene.count(), 1);
    assert_eq!(
        scene.marks(MACHINE_FAILURES_FOLDER),
        BTreeSet::from([format!("{WAIT_TIMES_MARK}{SENT_SUFFIX}")])
    );
    failure_alert::clear_wait_mark(scene.root.path()).unwrap();
    scene.failures().wait_times("wake");
    assert_eq!(scene.count(), 2);
}
