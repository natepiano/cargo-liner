//! Scenarios of the notices to the senders and the alerts to the owner.

use std::cell::Cell;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::slice;
use std::time::Duration;

use serde_json::Value;
use serde_json::json;

use super::notifier::FindOwner;
use super::notifier::Receiver;
use super::pass::Pass;
use super::pass::PassError;
use super::pass::PassRoute;
use super::pass_tests;
use super::pass_tests::Machine;
use crate::address::Address;
use crate::budget::Budget;
use crate::budget::tests;
use crate::config::Settings;
use crate::identity::MachineName;
use crate::identity::MessageId;
use crate::identity::NativeId;
use crate::identity::Priority;
use crate::mailbox;
use crate::mailbox::AdmitRefusal;
use crate::mailbox::AdmitRequest;
use crate::mailbox::DELAY_MINUTES;
use crate::mailbox::delivery::ReadRecipient;
use crate::mailbox::delivery::RecipientFacts;
use crate::mailbox::delivery_tests;
use crate::mailbox::delivery_tests::Asks;
use crate::mailbox::delivery_tests::Proof;
use crate::mailbox::delivery_tests::QUIET;
use crate::mailbox::delivery_tests::REFUSED;
use crate::mailbox::delivery_tests::Scene;
use crate::mailbox::delivery_tests::ScriptedTransport;
use crate::mailbox::delivery_tests::WRITTEN;
use crate::mailbox::delivery_tests::WriterState;
use crate::mailbox::fixture;
use crate::mailbox::fixture::MAILBOX;
use crate::message::BoundRecipient;
use crate::message::Hold;
use crate::message::Protection;
use crate::message::ReplyAddress;
use crate::message::ReplyRoute;
use crate::message::Sender;
use crate::message::SenderIdentity;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::routing::CurrentDestination;
use crate::routing::IndexBuild;
use crate::routing::RoutingError;
use crate::transport::ReceiptCheck;
use crate::transport::StopReason;
use crate::transport::SubmitResult;

/// Two senders of this machine.
pub(super) const SESSION: &str = "session:00000000-0000-4000-8000-00000000000a";
const STAFF: &str = "staff:s0a1b2c3d4e8";
/// More senders of this machine.
const THIRD: &str = "session:00000000-0000-4000-8000-00000000000b";
const FOURTH: &str = "session:00000000-0000-4000-8000-00000000000c";
/// A sender that the staff record does not have.
pub(super) const UNLISTED: &str = "staff:s0a1b2c3d4e9";
/// The holder of the alert duty.
pub(super) const OWNER: &str = "staff:s0a1b2c3d4e7";
/// A text that is in each message and that no notice can have.
pub(super) const PRIVATE: &str = "a text for the recipient only";
/// The seconds after which a sender learns that its due mail waits.
const LATE: u64 = DELAY_MINUTES * 60;
pub(super) const NO_NOTICE: &str = "did not get a notice";

/// A change of a message before its admission.
type Change = fn(&mut StoredMessage);

/// The mailbox of a recipient, on the machine with the mailboxes of the senders and of the owner.
pub(super) struct Office {
    pub(super) machine: Machine,
    pub(super) scene:   Scene,
}

impl Office {
    pub(super) fn new() -> Self {
        let machine = Machine::new();
        Self {
            scene: machine.mailbox(),
            machine,
        }
    }

    /// A message of the agent `sender` of this machine.
    pub(super) fn message(&self, sender: &str, body: &str, sent_at: Timestamp) -> StoredMessage {
        let address = ReplyAddress::try_from(sender).unwrap();
        let mut message = fixture::message(&format!("{PRIVATE}: {body}"));
        message.from.identity = match &address {
            ReplyAddress::Staff(staff_id) => SenderIdentity::Staff {
                staff_id:  staff_id.clone(),
                native_id: NativeId::try_from(SESSION).unwrap(),
            },
            ReplyAddress::Conversation(native_id) => SenderIdentity::Session {
                native_id: native_id.clone(),
            },
        };
        message.reply_route = Some(ReplyRoute {
            address,
            machine: self.scene.settings.machines.this.clone().unwrap(),
        });
        message.sent_at = sent_at;
        message
    }

    /// Stores a message at the time when its sender sent it.
    fn admit(&self, message: &StoredMessage) {
        self.scene
            .admit(message, &self.machine.timers, message.sent_at);
    }

    /// Runs one pass of the mailbox `scene`.
    fn pass_of(
        &self,
        scene: &Scene,
        route: PassRoute<'_>,
        find_owner: &FindOwner<'_>,
        now: Timestamp,
    ) -> Result<(), PassError> {
        let read_recipient = |_: IndexBuild, _: &mut Budget| Ok(scene.recipient.clone());
        self.pass_that_reads(scene, route, &read_recipient, find_owner, now)
    }

    /// Runs one pass of the mailbox `scene` that finds its recipient with `read_recipient`.
    fn pass_that_reads(
        &self,
        scene: &Scene,
        route: PassRoute<'_>,
        read_recipient: &ReadRecipient<'_>,
        find_owner: &FindOwner<'_>,
        now: Timestamp,
    ) -> Result<(), PassError> {
        self.with_pass(scene, now, |pass| {
            Pass {
                route,
                read_recipient,
                find_owner,
                ..pass
            }
            .run(&scene.recipient)
        })
    }

    /// Gives `work` a pass of the mailbox `scene` with its route off and a holder of the alert
    /// duty.
    pub(super) fn with_pass<T>(
        &self,
        scene: &Scene,
        now: Timestamp,
        work: impl FnOnce(Pass<'_>) -> T,
    ) -> T {
        work(Pass {
            root: self.machine.fixture.root(),
            mailbox: &scene.mailbox,
            route: PassRoute::Off,
            find_route: &|_, _| Ok(Box::new(confirms())),
            read_recipient: &|_, _| Ok(scene.recipient.clone()),
            find_owner: &|_, _| Ok(pass_tests::owner()),
            find_sender: &|address, _, _| find_sender(address),
            failure_alerts: &self.machine.failure_alerts(&scene.settings, now),
            slots: &scene.slots,
            timers: &self.machine.timers,
            used_unit: None,
            settings: &scene.settings,
            now,
        })
    }

    /// Runs one pass of the mailbox of the recipient, with a holder of the alert duty.
    fn pass_on(&self, route: PassRoute<'_>, now: Timestamp) {
        let owner = |_: &Settings, _: &mut Budget| Ok(pass_tests::owner());
        self.pass_of(&self.scene, route, &owner, now).unwrap();
    }

    fn pass(&self, transport: &ScriptedTransport<'_>, now: Timestamp) {
        self.pass_on(PassRoute::On(transport), now);
    }

    /// The time of the pass after one at `now`.
    pub(super) fn next_pass(&self, now: Timestamp) -> Timestamp {
        pass_tests::stored_wake(&self.scene).map_or(now, |wake| wake.armed_for.max(now))
    }

    /// Runs each pass of a delivery until one asks for a notice. It gives the time of the pass that
    /// sends the notice.
    fn end_delivery(&self, transport: &ScriptedTransport<'_>) -> Timestamp {
        let mut now = delivery_tests::due();
        for _ in 0..=self.scene.settings.receipts.check_ages.len() {
            self.pass(transport, now);
            now = self.next_pass(now);
            if !self.states().is_empty() {
                break;
            }
        }
        assert_eq!(self.states(), ["open"]);
        now
    }

    /// The state of each notice of the mailbox.
    fn states(&self) -> Vec<String> {
        self.scene.schedule()["notices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|notice| notice["state"].as_str().unwrap().to_owned())
            .collect()
    }

    /// The state of the one notice of the mailbox, with the messages of its sent parts.
    fn sent_parts(&self) -> Value {
        let schedule = self.scene.schedule();
        assert_eq!(schedule["notices"].as_array().unwrap().len(), 1);
        schedule["notices"][0]["state"].clone()
    }

    /// The kind of each notice of the mailbox.
    fn kinds(&self) -> Vec<String> {
        self.scene.schedule()["notices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|notice| notice["condition"]["kind"].as_str().unwrap().to_owned())
            .collect()
    }

    /// The messages that show which senders know about a delay.
    fn markers(&self) -> Vec<MessageId> {
        self.scene.schedule()["notices"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|notice| notice["condition"]["kind"] == "delayed")
            .map(|notice| serde_json::from_value(notice["condition"]["message"].clone()).unwrap())
            .collect()
    }

    /// Keeps one due message with `transport` and proves that its sender gets one notice, which
    /// names `cause`. The owner gets `alerts` from the first pass.
    fn assert_one_delay_notice(
        &self,
        transport: &ScriptedTransport<'_>,
        cause: &str,
        alerts: usize,
    ) {
        let message = self.message(SESSION, "body", delivery_tests::arrival());
        self.admit(&message);
        for (seconds, notices) in [(0, 0), (LATE - 1, 0), (LATE, 1), (LATE + 300, 1)] {
            self.pass(transport, delivery_tests::after(seconds));
            assert_eq!(self.counts(), [notices, 0, alerts], "{cause}: {seconds}");
        }
        assert_eq!(self.scene.unclaimed(), 1);
        let notice = self.one_notice(SESSION);
        assert!(notice.contains(&message.id.to_string()), "{notice}");
        assert!(notice.contains(cause), "{notice}");
    }

    /// Admits an urgent message of the agent `sender` at `now`.
    fn admit_urgent(&self, sender: &str, body: &str, now: Timestamp) -> StoredMessage {
        let mut message = self.message(sender, body, now);
        message.priority = Priority::Urgent;
        self.admit(&message);
        message
    }

    pub(super) fn change_schedule(&self, change: impl FnOnce(&mut Value)) {
        let mut schedule = self.scene.schedule();
        change(&mut schedule);
        fs::write(fixture::schedule_file(&self.folder()), schedule.to_string()).unwrap();
    }

    /// Leaves the schedule of a process that stopped after the store of its notices and before
    /// their marks.
    fn reopen_notices(&self, now: Timestamp) {
        self.change_schedule(|schedule| {
            for notice in schedule["notices"].as_array_mut().unwrap() {
                notice["state"] = json!("open");
            }
            schedule["deadlines"]["notice"] = json!(now);
        });
    }

    /// Checks that a pass after such a stop stores no second copy of the one notice.
    fn assert_no_second_copy(&self, now: Timestamp) {
        let counts = self.counts();
        self.reopen_notices(now);
        self.pass_on(PassRoute::Off, now);
        assert_eq!(
            (self.counts(), self.states()),
            (counts, vec!["sent".to_owned()])
        );
    }

    /// The folder of the mailbox.
    pub(super) fn folder(&self) -> PathBuf { self.machine.fixture.root().join(MAILBOX) }

    /// The folder of the mailbox of the agent `address`.
    pub(super) fn folder_of(&self, address: &str) -> PathBuf {
        let name = address.replace(':', "-");
        self.machine.fixture.root().join(name)
    }

    /// Removes the notices of the agent `address` with their receipts.
    fn forget_notices(&self, address: &str) {
        fs::remove_dir_all(self.folder_of(address)).unwrap();
    }

    /// The notices in the mailbox of the agent `address`. None has the text of a message.
    pub(super) fn notices(&self, address: &str) -> Vec<StoredMessage> {
        let notices = pass_tests::messages(&self.machine, &address.replace(':', "-"));
        for StoredMessage { body, .. } in &notices {
            assert!(!body.contains(PRIVATE), "{body}");
        }
        notices
    }

    /// The text of the one notice in the mailbox of the agent `address`.
    pub(super) fn one_notice(&self, address: &str) -> String {
        let mut notices = self.notices(address);
        assert_eq!(notices.len(), 1, "{address}: {notices:?}");
        notices.remove(0).body
    }

    /// The number of notices in the mailboxes of `SESSION`, `STAFF` and `OWNER`.
    pub(super) fn counts(&self) -> [usize; 3] {
        [SESSION, STAFF, OWNER].map(|address| self.notices(address).len())
    }
}

/// The agent `address` of this machine, with no quiet period.
fn receiver(address: &ReplyAddress) -> Receiver {
    let (address, bound) = match address.clone() {
        ReplyAddress::Staff(staff_id) => (
            Address::Staff(staff_id.clone()),
            BoundRecipient::Staff { staff_id },
        ),
        ReplyAddress::Conversation(native_id) => (
            Address::Conversation(native_id.clone()),
            BoundRecipient::Conversation { native_id },
        ),
    };
    Receiver {
        address,
        bound,
        ..pass_tests::owner()
    }
}

/// Finds each sender but `UNLISTED`.
pub(super) fn find_sender(address: &ReplyAddress) -> Result<Receiver, RoutingError> {
    if *address == ReplyAddress::try_from(UNLISTED).unwrap() {
        return Err(RoutingError::Unknown(UNLISTED.to_owned()));
    }
    Ok(receiver(address))
}

/// Nobody has the alert duty.
pub(super) fn no_owner(settings: &Settings, _: &mut Budget) -> Result<Receiver, RoutingError> {
    Err(RoutingError::Unknown(settings.alert_duty.clone()))
}

fn confirms() -> ScriptedTransport<'static> {
    ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed])
}

/// The one record in `folder`. Its file has the name of the ID in the field `id`.
fn only_record(folder: &Path, id: &str) -> Value {
    let files: Vec<_> = fs::read_dir(folder)
        .unwrap()
        .map(|file| file.unwrap().path())
        .collect();
    assert_eq!(files.len(), 1, "{files:?}");
    let record: Value = serde_json::from_slice(&fs::read(&files[0]).unwrap()).unwrap();
    let name = format!("{}.json", record[id].as_str().unwrap());
    assert!(files[0].ends_with(&name), "{files:?}");
    record
}

/// A transport that finds no live conversation.
fn not_live() -> ScriptedTransport<'static> {
    ScriptedTransport {
        proof: Proof::NotLive,
        ..ScriptedTransport::new()
    }
}

#[test]
fn a_delivery_without_proof_gives_one_notice_to_each_sender_and_one_alert() {
    let stopped = [ReceiptCheck::Stopped(StopReason::Truncated); 8];
    let queued = [ReceiptCheck::QueuedThenStopped(StopReason::Truncated); 8];
    let uncertain = "is uncertain. Do not send it again. The mailbox keeps the message.";
    let cause = " Last check: the record of the conversation is shorter than before.";
    let cases: [(&[SubmitResult], &[ReceiptCheck], String); 4] = [
        (&[], &[], uncertain.to_owned()),
        (&[], &stopped, format!("{uncertain}{cause}")),
        (&[], &queued, format!("{uncertain}{cause}")),
        (&[REFUSED], &[], "failed after 1 tries: ".to_owned()),
    ];
    for (submits, checks, state) in cases {
        let mut office = Office::new();
        office.scene.settings.delivery.retry_delays = Vec::new();
        let messages = [(SESSION, "first"), (SESSION, "second"), (STAFF, "third")]
            .map(|(sender, body)| office.message(sender, body, delivery_tests::arrival()));
        for message in &messages {
            office.admit(message);
        }
        let transport = ScriptedTransport::with(submits, checks);
        let now = office.end_delivery(&transport);
        assert_eq!(office.counts(), [0, 0, 0], "{state}");
        office.pass(&transport, now);
        assert_eq!(
            (office.counts(), office.states()),
            ([1, 1, 1], vec!["sent".to_owned()])
        );

        for (address, priority, named) in [
            (SESSION, Priority::Routine, [true, true, false]),
            (STAFF, Priority::Routine, [false, false, true]),
            (OWNER, Priority::Urgent, [true, true, true]),
        ] {
            let notice = office.notices(address).remove(0);
            assert_eq!((notice.priority, &notice.reply_route), (priority, &None));
            for (message, is_named) in messages.iter().zip(named) {
                let line = format!(
                    "Delivery of message {} from builder to director {state}",
                    message.id
                );
                assert_eq!(
                    notice.body.contains(&line),
                    is_named,
                    "{line}: {}",
                    notice.body
                );
            }
            assert!(!notice.body.contains(NO_NOTICE), "{}", notice.body);
        }

        // One more pass, and one after a stop between the store of the notices and their marks.
        office.pass(&transport, now);
        office.reopen_notices(now);
        office.pass(&transport, now);
        assert_eq!(
            (office.counts(), office.states()),
            ([1, 1, 1], vec!["sent".to_owned()])
        );
    }
}

/// Another program reads these files, so each text here is a contract with it.
#[test]
fn another_program_can_find_the_alerts_that_wait_for_their_receipt() {
    let office = Office::new();
    office.admit(&office.message(SESSION, "body", delivery_tests::arrival()));
    let transport = ScriptedTransport::new();
    let now = office.end_delivery(&transport);
    office.pass(&transport, now);

    let state = office.machine.fixture.root().parent().unwrap();
    assert_eq!(fixture::damaged_folder(state), state.join("damaged"));
    for (mailbox, priority) in [
        ("staff-s0a1b2c3d4e7", "urgent"),
        ("session-00000000-0000-4000-8000-00000000000a", "routine"),
    ] {
        let pending = state.join("mailboxes").join(mailbox).join("pending");
        let message = only_record(&pending, "id");
        assert_eq!(
            message["from"]["identity"],
            json!({ "kind": "unavailable", "reason": "service_notice" })
        );
        assert_eq!(message["priority"], priority);
        assert_eq!(message["sent_at"], "2026-02-28T10:30:00.000000Z");
    }
}

/// Another program reads these files, so each text here is a contract with it.
#[test]
fn another_program_can_find_the_mail_that_is_not_sent_again() {
    let stored_claim = |office: &Office, message: &StoredMessage| {
        let claim = only_record(&office.folder().join("delivery"), "delivery");
        assert_eq!(claim["messages"], json!([message.id]));
        let stored = only_record(&office.folder().join("pending"), "id");
        assert_eq!(stored["id"], json!(message.id));
        claim
    };
    let cases: [(&[SubmitResult], &str); 2] = [(&[], "uncertain"), (&[REFUSED], "rejected")];
    for (submits, state) in cases {
        let mut office = Office::new();
        office.scene.settings.delivery.retry_delays = Vec::new();
        let message = office.message(SESSION, "body", delivery_tests::arrival());
        office.admit(&message);
        office.end_delivery(&ScriptedTransport::with(submits, &[]));
        let claim = stored_claim(&office, &message);
        assert_eq!(claim["state"], state);
        assert_eq!(claim.get("retry_at"), Some(&Value::Null), "{claim}");
    }

    // With one more try, the claim has the time of this try.
    let office = Office::new();
    let message = office.message(SESSION, "body", delivery_tests::arrival());
    office.admit(&message);
    let transport = ScriptedTransport::with(&[REFUSED], &[]);
    office.pass(&transport, delivery_tests::due());
    let claim = stored_claim(&office, &message);
    assert_eq!(claim["state"], "rejected");
    assert!(claim["retry_at"].is_string(), "{claim}");
}

#[test]
fn a_sender_with_its_notice_gets_no_second_one_when_the_alert_goes_later() {
    let office = Office::new();
    let message = office.message(SESSION, "body", delivery_tests::arrival());
    office.admit(&message);
    let transport = ScriptedTransport::new();
    let now = office.end_delivery(&transport);
    office
        .pass_of(&office.scene, PassRoute::On(&transport), &no_owner, now)
        .unwrap();
    assert_eq!(office.counts(), [1, 0, 0]);
    assert_eq!(office.sent_parts(), json!({ "senders_told": [message.id] }));

    // Without this mailbox, only the stored state shows that the sender got its notice.
    office.forget_notices(SESSION);
    office.pass(&transport, office.next_pass(now));
    assert_eq!(office.counts(), [0, 0, 1]);
    assert_eq!(office.sent_parts(), "sent");
}

#[test]
fn after_the_alert_only_the_sender_without_its_notice_gets_one() {
    let office = Office::new();
    let [told, open] = [(SESSION, "first"), (STAFF, "second")]
        .map(|(sender, body)| office.message(sender, body, delivery_tests::arrival()));
    for message in [&told, &open] {
        office.admit(message);
    }
    let transport = ScriptedTransport::new();
    let now = office.end_delivery(&transport);
    // A file in the place of the mailbox folder refuses each notice.
    let blocked = office.folder_of(STAFF);
    fs::write(&blocked, "").unwrap();
    office.pass(&transport, now);
    assert_eq!(office.counts(), [1, 0, 1]);
    assert_eq!(office.sent_parts(), json!({ "alert_sent": [told.id] }));

    fs::remove_file(blocked).unwrap();
    for address in [SESSION, OWNER] {
        office.forget_notices(address);
    }
    office.pass(&transport, office.next_pass(now));
    assert_eq!(office.counts(), [0, 1, 0]);
    assert_eq!(office.sent_parts(), "sent");
}

#[test]
fn a_notice_with_an_error_goes_behind_the_others() {
    let office = Office::new();
    office.admit(&office.message(SESSION, "body", delivery_tests::arrival()));
    let transport = ScriptedTransport::new();
    let now = office.end_delivery(&transport);
    office.scene.request_notice(now);
    assert_eq!(office.kinds(), ["uncertain", "full"]);
    fs::write(office.folder_of(SESSION), "").unwrap();
    office.pass(&transport, now);
    assert_eq!(office.kinds(), ["full", "uncertain"]);
    assert_eq!(office.scene.schedule()["notices"][0]["state"], "sent");
}

#[test]
fn an_alert_names_each_sender_that_no_notice_can_reach() {
    let unread = format!("The sender {STAFF} {NO_NOTICE}: the file of the message cannot be read.");
    // The change of the second message, whether its file is damaged, and the line about its sender.
    let cases: [(Change, bool, Option<&str>); 4] = [
        (
            |message| {
                message.reply_route.as_mut().unwrap().machine =
                    MachineName::try_from("laptop").unwrap();
            },
            false,
            Some("The sender builder did not get a notice: the sender is on the machine `laptop`."),
        ),
        (
            |message| message.reply_route = None,
            false,
            Some("The sender builder did not get a notice: the message has no reply route."),
        ),
        (|_| (), true, Some(&unread)),
        // The delivery service expects no notice about its own message.
        (
            |message| message.from = Sender::delivery_service(),
            false,
            None,
        ),
    ];
    for (change, is_damaged, line) in cases {
        let office = Office::new();
        let known = office.message(SESSION, "first", delivery_tests::arrival());
        let mut other = office.message(STAFF, "second", delivery_tests::arrival());
        change(&mut other);
        for message in [&known, &other] {
            office.admit(message);
        }
        let transport = ScriptedTransport::new();
        let now = office.end_delivery(&transport);
        if is_damaged {
            fs::write(office.scene.body_file(other.id), "{").unwrap();
        }
        office.pass(&transport, now);

        assert_eq!(office.counts(), [1, 0, 1], "{line:?}");
        let notice = office.one_notice(SESSION);
        assert!(notice.contains(&known.id.to_string()), "{notice}");
        assert!(!notice.contains(&other.id.to_string()), "{notice}");
        let alert = office.one_notice(OWNER);
        assert!(alert.contains(&other.id.to_string()), "{alert}");
        let lines: Vec<_> = alert
            .lines()
            .filter(|line| line.contains(NO_NOTICE))
            .collect();
        assert_eq!(lines, Vec::from_iter(line), "{alert}");
    }
}

#[test]
fn a_late_proof_removes_the_request_for_a_notice() {
    let office = Office::new();
    office.admit(&office.message(SESSION, "body", delivery_tests::arrival()));
    office.pass(&ScriptedTransport::new(), delivery_tests::due());
    office.scene.doubt_claim();
    let now = office.next_pass(delivery_tests::due());
    office.reopen_notices(now);
    office.pass(&confirms(), now);
    assert_eq!((office.counts(), office.states()), ([0, 0, 0], Vec::new()));
}

#[test]
fn a_damaged_message_gives_one_alert_until_its_file_is_absent() {
    let office = Office::new();
    let now = delivery_tests::arrival();
    office.scene.reserve_urgent(WriterState::Stopped, now);
    let id: MessageId =
        serde_json::from_value(office.scene.schedule()["reservations"][0]["id"].clone()).unwrap();
    fs::write(office.scene.body_file(id), "{}").unwrap();
    for _ in 0..2 {
        office.pass_on(PassRoute::Off, now);
        assert_eq!(office.states(), ["sent"]);
        let alert = office.one_notice(OWNER);
        let text = format!(
            "The stored file of message {id} to {} is damaged and was not delivered. The file is \
             kept at ",
            MAILBOX.replacen('-', ":", 1)
        );
        assert!(alert.starts_with(&text), "{alert}");
    }
    office.assert_no_second_copy(now);

    for item in fs::read_dir(fixture::damaged_folder(&office.folder())).unwrap() {
        fs::remove_file(item.unwrap().path()).unwrap();
    }
    office.pass_on(PassRoute::Off, now);
    assert_eq!((office.counts(), office.states()), ([0, 0, 1], Vec::new()));
}

#[test]
fn a_full_mailbox_gives_one_alert_until_it_has_room() {
    let mut office = Office::new();
    office.scene.settings.mailbox.routine.messages = 1;
    let mut now = delivery_tests::arrival();
    for alerts in 1..=2 {
        office.admit(&office.message(SESSION, &format!("stored {alerts}"), now));
        for number in 0..2 {
            let request = AdmitRequest {
                message:    office.message(SESSION, &format!("refused {alerts} {number}"), now),
                quiet:      office.scene.recipient.quiet,
                hold:       Hold::Active,
                protection: Protection::Normal,
            };
            let refused = mailbox::admit_with(
                office.machine.fixture.root(),
                &request,
                now,
                &office.machine.timers,
                &office.scene.settings,
                &mut tests::ample(),
            );
            assert!(
                matches!(refused, Err(AdmitRefusal::RoutineFull)),
                "{refused:?}"
            );
            // A route that is off keeps no alert back.
            office.pass_on(PassRoute::Off, now);
            assert_eq!(office.counts(), [0, 0, alerts], "{number}");
        }
        office.assert_no_second_copy(now);
        for StoredMessage { body, .. } in office.notices(OWNER) {
            assert!(body.contains(" is full (1 messages, "), "{body}");
        }

        now = now.plus(delivery_tests::QUIET);
        office.pass(&confirms(), now);
        assert_eq!((office.scene.unclaimed(), office.states()), (0, Vec::new()));
    }
}

#[test]
fn an_alert_with_no_receiver_waits_for_the_repair_interval() {
    let office = Office::new();
    let start = delivery_tests::arrival();
    office.scene.request_notice(start);
    office
        .pass_of(&office.scene, PassRoute::Off, &no_owner, start)
        .unwrap();
    assert_eq!(office.states(), ["open"]);
    let interval = office.scene.settings.repair_interval;
    let retry = start.plus(interval);
    assert_eq!(office.next_pass(start), retry);

    let early = start.plus(interval.saturating_sub(Duration::from_secs(1)));
    for (now, state, alerts) in [(early, "open", 0), (retry, "sent", 1)] {
        office.pass_on(PassRoute::Off, now);
        assert_eq!(
            (office.states(), office.counts()),
            (vec![state.to_owned()], [0, 0, alerts])
        );
    }
}

#[test]
fn an_alert_whose_delivery_fails_gives_no_new_alert() {
    let office = Office::new();
    let now = delivery_tests::arrival();
    office.scene.request_notice(now);
    office.pass_on(PassRoute::Off, now);

    let root = office.machine.fixture.root();
    let mut scene = Scene::open_mailbox(root, &OWNER.replace(':', "-"));
    scene.settings.delivery.retry_delays = Vec::new();
    let transport = ScriptedTransport::with(&[REFUSED], &[]);
    let find_owner = |_: &Settings, _: &mut Budget| Ok(pass_tests::owner());
    for _ in 0..2 {
        office
            .pass_of(&scene, PassRoute::On(&transport), &find_owner, now)
            .unwrap();
        let schedule = scene.schedule();
        assert_eq!(schedule["notices"].as_array().unwrap().len(), 1);
        assert_eq!(schedule["notices"][0]["condition"]["kind"], "failed");
        assert_eq!(schedule["notices"][0]["state"], "sent");
        assert_eq!((transport.count(), office.counts()), (1, [0, 0, 1]));
    }
}

#[test]
fn a_pass_that_moves_no_work_gives_one_alert_until_a_pass_does_it_all() {
    let mut office = Office::new();
    let cpu_time = office.scene.settings.wake.cpu_time;
    for body in ["routine", "urgent"] {
        let mut message = office.message(SESSION, body, delivery_tests::arrival());
        if body == "urgent" {
            message.priority = Priority::Urgent;
        }
        office.admit(&message);
    }
    let mut now = delivery_tests::due();
    for (limit, stalls, alerts) in [
        (Duration::ZERO, 1, 1),
        (Duration::ZERO, 1, 1),
        (cpu_time, 0, 1),
        (Duration::ZERO, 1, 2),
    ] {
        office.scene.settings.wake.cpu_time = limit;
        // Without a route, no work moves.
        office.pass_on(PassRoute::Off, now);
        assert_eq!(office.states(), vec!["sent"; stalls]);
        assert_eq!(office.counts(), [0, 0, alerts]);
        now = now.plus(office.scene.settings.repair_interval);
    }
    office.assert_no_second_copy(now);
    let text = format!(
        "A pass of mailbox {MAILBOX} used its processor time of 0 seconds and no work moved. The \
         work after it waits. See cargo-courier review --mailbox {MAILBOX}."
    );
    for StoredMessage { body, .. } in office.notices(OWNER) {
        assert_eq!(body, text);
    }
}

#[test]
fn a_pass_that_moves_work_or_has_no_other_work_gives_no_alert() {
    let transport = confirms();
    for (route, urgent) in [(PassRoute::On(&transport), 2), (PassRoute::Off, 1)] {
        let mut office = Office::new();
        office.scene.settings.wake.cpu_time = Duration::ZERO;
        for number in 0..urgent {
            let body = number.to_string();
            office.scene.add_urgent(&body, delivery_tests::arrival());
        }
        office.pass_on(route, delivery_tests::arrival());
        // The mail that waits shows that the time ended after the first work.
        assert_eq!(office.scene.unclaimed(), 1);
        assert_eq!((office.counts(), office.states()), ([0, 0, 0], Vec::new()));
    }
}

#[test]
fn a_damaged_receipt_page_gives_one_alert_and_stops_no_pass() {
    let office = Office::new();
    office.admit(&office.message(SESSION, "body", delivery_tests::arrival()));
    office.pass(&confirms(), delivery_tests::due());
    let pages = office.folder().join("receipts/routine");
    let page = fs::read_dir(pages).unwrap().next().unwrap().unwrap().path();
    fs::write(&page, "{").unwrap();

    // The first of these passes does the cleanup, and the last one does the next cleanup.
    let mut now = delivery_tests::due().plus(office.scene.settings.receipts.keep);
    for alerts in [0, 1, 1] {
        office.pass_on(PassRoute::Off, now);
        assert_eq!(office.counts(), [0, 0, alerts]);
        now = office.next_pass(now);
    }
    office.assert_no_second_copy(now);
    assert_eq!(
        office.one_notice(OWNER),
        format!(
            "The receipt page {} of mailbox {MAILBOX} is damaged. The cleanup does not change it.",
            page.display()
        )
    );
    assert_eq!(fs::read_to_string(page).unwrap(), "{");
}

#[test]
fn a_sender_learns_one_time_that_its_recipient_is_not_live() {
    let listed = delivery_tests::active_recipient();
    let unlisted = RecipientFacts {
        destination: CurrentDestination::None,
        ..listed
    };
    // The staff record has no conversation, or the route does not find the conversation.
    for (absent, proof) in [(unlisted, Proof::Given), (listed.clone(), Proof::NotLive)] {
        let mut office = Office::new();
        office.scene.recipient = absent.clone();
        let first = office.message(SESSION, "first", delivery_tests::arrival());
        office.admit(&first);
        let transport = ScriptedTransport {
            proof,
            ..ScriptedTransport::new()
        };
        for (seconds, notices) in [
            (0, 0),
            (LATE - 1, 0),
            (LATE, 1),
            (LATE + 300, 1),
            (LATE + 600, 1),
        ] {
            office.pass(&transport, delivery_tests::after(seconds));
            assert_eq!(office.counts(), [notices, 0, 0], "{seconds}");
        }
        assert_eq!(
            office.one_notice(SESSION),
            format!(
                "Message {} from builder to director waits for {DELAY_MINUTES} minutes or \
                 more. Cause: the recipient is not live. The mailbox keeps the message and tries \
                 again. Do not send it again.",
                first.id
            )
        );
        assert_eq!(transport.count(), 0);

        // A process stopped between the store of the notice and its marker.
        office.change_schedule(|schedule| schedule["notices"] = json!([]));
        office.pass(&transport, delivery_tests::after(LATE + 600));
        assert_eq!(office.counts(), [1, 0, 0]);
        assert_eq!(office.markers(), [first.id]);

        // The recipient is live again and gets its mail.
        office.scene.recipient = listed.clone();
        let live = confirms();
        let back = delivery_tests::after(LATE + 900);
        office.pass(&live, back);
        assert_eq!((live.count(), office.scene.unclaimed()), (1, 0));
        assert_eq!(
            office.scene.schedule()["delay"],
            json!({ "kind": "not_delayed" })
        );
        assert_eq!(office.states(), [""; 0]);

        // A new delay gives a new notice.
        office.scene.recipient = absent;
        office.admit(&office.message(SESSION, "second", back));
        let due = back.plus(delivery_tests::QUIET);
        for (seconds, notices) in [(0, 1), (LATE - 1, 1), (LATE, 2)] {
            office.pass(&transport, due.plus(Duration::from_secs(seconds)));
            assert_eq!(office.counts(), [notices, 0, 0], "{seconds}");
        }
    }
}

#[test]
fn one_alert_names_the_senders_that_no_notice_about_a_delay_can_reach() {
    let mut office = Office::new();
    office.scene.recipient.destination = CurrentDestination::None;
    let [known, mut away, mut no_route, unlisted, unread] =
        [SESSION, THIRD, STAFF, UNLISTED, FOURTH]
            .map(|sender| office.message(sender, sender, delivery_tests::arrival()));
    away.reply_route.as_mut().unwrap().machine = MachineName::try_from("laptop").unwrap();
    no_route.reply_route = None;
    let messages = [known, away, no_route, unlisted, unread];
    for message in &messages {
        office.admit(message);
    }
    let transport = ScriptedTransport::new();
    office.pass(&transport, delivery_tests::due());
    fs::write(office.scene.body_file(messages[4].id), "{").unwrap();
    office.pass(&transport, delivery_tests::after(LATE - 1));
    assert_eq!(office.counts(), [0, 0, 0]);

    let assert_one_alert = |seconds, senders| {
        office.pass(&transport, delivery_tests::after(seconds));
        assert_eq!(office.counts(), [1, 0, 1], "{seconds}");
        assert_eq!(office.markers().len(), senders, "{seconds}");
    };
    assert_one_alert(LATE, 5);
    let alert = office.one_notice(OWNER);
    let first = alert.lines().next().unwrap();
    assert!(
        first.ends_with(&format!(
            "waits for {DELAY_MINUTES} minutes or more. Cause: the recipient is not live. The \
             mailbox keeps the mail and tries again."
        )),
        "{alert}"
    );
    let mut lines: Vec<_> = alert
        .lines()
        .filter(|line| line.contains(NO_NOTICE))
        .collect();
    lines.sort_unstable();
    let mut expected = [
        "the sender is on the machine `laptop`".to_owned(),
        "the message has no reply route".to_owned(),
        RoutingError::Unknown(UNLISTED.to_owned()).to_string(),
    ]
    .map(|reason| format!("The sender builder {NO_NOTICE}: {reason}."))
    .to_vec();
    expected.push(format!(
        "The sender {FOURTH} {NO_NOTICE}: the file of the message cannot be read."
    ));
    expected.sort_unstable();
    assert_eq!(lines, expected, "{alert}");

    assert_one_alert(LATE + 300, 5);
    // A process stopped between the store of the notices and their markers.
    office.change_schedule(|schedule| schedule["notices"] = json!([]));
    assert_one_alert(LATE + 600, 5);

    // A sender whose mail is late after the alert gives no second one.
    let later = delivery_tests::after(LATE + 600);
    let mut other = office.message(
        "session:00000000-0000-4000-8000-00000000000d",
        "later",
        later,
    );
    other.reply_route = None;
    office.admit(&other);
    assert_one_alert(2 * LATE + 600, 6);
}

#[test]
fn one_route_to_a_sender_is_sufficient_for_all_of_its_late_mail() {
    let office = Office::new();
    let [mut no_route, mut away, here] = ["no route", "away", "here"]
        .map(|body| office.message(SESSION, body, delivery_tests::arrival()));
    no_route.reply_route = None;
    away.reply_route.as_mut().unwrap().machine = MachineName::try_from("laptop").unwrap();
    let messages = [no_route, away, here];
    for message in &messages {
        office.admit(message);
    }
    let transport = not_live();
    for (seconds, notices) in [(0, 0), (LATE, 1), (LATE + 300, 1)] {
        office.pass(&transport, delivery_tests::after(seconds));
        assert_eq!(office.counts(), [notices, 0, 0], "{seconds}");
    }
    let notice = office.one_notice(SESSION);
    for message in &messages {
        assert!(notice.contains(&message.id.to_string()), "{notice}");
    }
}

#[test]
fn each_delay_without_a_notice_gives_one_alert_when_an_owner_is_there() {
    let office = Office::new();
    let admit = |office: &Office, body, at| {
        let mut message = office.message(SESSION, body, at);
        message.reply_route = None;
        office.admit(&message);
        message.id
    };
    let first = admit(&office, "first", delivery_tests::arrival());
    let transport = not_live();
    office.pass(&transport, delivery_tests::due());
    // The sender is not told while nobody has the alert.
    let late = delivery_tests::after(LATE);
    office
        .pass_of(&office.scene, PassRoute::On(&transport), &no_owner, late)
        .unwrap();
    assert_eq!((office.counts(), office.markers()), ([0, 0, 0], Vec::new()));
    office.pass(&transport, delivery_tests::after(LATE + 300));
    assert_eq!(
        (office.counts(), office.markers()),
        ([0, 0, 1], vec![first])
    );

    // The recipient is live for some time, and then a new delay starts.
    let back = delivery_tests::after(LATE + 600);
    office.pass(&confirms(), back);
    assert_eq!(office.scene.unclaimed(), 0);
    admit(&office, "second", back);
    let due = back.plus(QUIET);
    for (seconds, alerts) in [(0, 1), (LATE - 1, 1), (LATE, 2), (LATE + 300, 2)] {
        office.pass(&transport, due.plus(Duration::from_secs(seconds)));
        assert_eq!(office.counts(), [0, 0, alerts], "{seconds}");
    }
}

#[test]
fn each_cause_that_keeps_due_mail_gives_one_notice_with_its_text() {
    let later = SubmitResult::Later(delivery_tests::due());
    // The owner gets an alert only when the files of the delivery are too large.
    let cases = [
        // The proof reads all bytes of the attempt.
        (
            ScriptedTransport {
                proof_reads: u64::MAX,
                ..ScriptedTransport::new()
            },
            "bytes left",
            1,
        ),
        (
            ScriptedTransport {
                on_submit: &|budget: &mut Budget| budget.reads.debit(u64::MAX),
                ..ScriptedTransport::new()
            },
            "bytes that it permits before the write",
            1,
        ),
        (
            ScriptedTransport {
                proof: Proof::Refused,
                ..ScriptedTransport::new()
            },
            "no server is proved to own the conversation",
            0,
        ),
        (
            ScriptedTransport::with(&vec![later; 4], &[]),
            "the send limit of the recipient is reached",
            0,
        ),
    ];
    for (transport, cause, alerts) in cases {
        let office = Office::new();
        office.assert_one_delay_notice(&transport, cause, alerts);
        assert_eq!(transport.count(), 0, "{cause}");
    }

    let office = Office::new();
    let _slots = office.scene.take_slots();
    office.assert_one_delay_notice(&ScriptedTransport::new(), "each slot is in use", 0);
}

#[test]
fn a_new_cause_of_the_same_delay_gives_no_second_notice() {
    let office = Office::new();
    office.admit(&office.message(SESSION, "body", delivery_tests::arrival()));
    let transport = |proof| ScriptedTransport {
        proof,
        ..ScriptedTransport::new()
    };
    for (proof, seconds, notices) in [
        (Proof::NotLive, 0, 0),
        (Proof::Refused, LATE - 1, 0),
        (Proof::NotLive, LATE, 1),
        (Proof::Refused, LATE + 300, 1),
    ] {
        office.pass(&transport(proof), delivery_tests::after(seconds));
        assert_eq!(office.counts(), [notices, 0, 0], "{seconds}");
    }
    let notice = office.one_notice(SESSION);
    assert!(notice.contains("no server is proved"), "{notice}");
}

#[test]
fn an_attempt_that_comes_to_the_recipient_ends_the_delay() {
    let refuses = |asks| ScriptedTransport {
        asks,
        ..ScriptedTransport::with(&[REFUSED], &[])
    };
    let delayed = json!({
        "kind": "delayed",
        "since": delivery_tests::due(),
        "cause": "the recipient refused a message",
    });
    let ended = json!({ "kind": "not_delayed" });
    for (transport, notices, delay) in [
        (refuses(Asks::Once), 1, &delayed),
        (refuses(Asks::Never), 1, &delayed),
        (ScriptedTransport::new(), 0, &ended),
    ] {
        let office = Office::new();
        office.admit(&office.message(SESSION, "body", delivery_tests::arrival()));
        let absent = not_live();
        office.pass(&absent, delivery_tests::due());
        // The notice is due in the pass with this attempt.
        office.pass(&transport, delivery_tests::after(LATE));
        assert_eq!(transport.count(), 1);
        assert_eq!(office.counts(), [notices, 0, 0], "{:?}", transport.asks);
        assert_eq!(&office.scene.schedule()["delay"], delay);
    }
}

#[test]
fn a_delivery_of_other_mail_keeps_the_delay_of_a_retry_that_waits() {
    let office = Office::new();
    let kept = office.admit_urgent(SESSION, "kept", delivery_tests::due());
    office.pass(
        &ScriptedTransport::with(&[REFUSED], &[]),
        delivery_tests::due(),
    );
    // The refusal starts the delay. The first retry changes the cause.
    let first_retry = office.scene.settings.delivery.retry_delays[0].as_secs();
    let interval = office.scene.settings.repair_interval.as_secs();
    let mut alerts = 0;
    for round in 0..=2 * LATE / interval {
        let seconds = first_retry + round * interval;
        let too_large = ScriptedTransport {
            proof_reads: u64::MAX,
            ..ScriptedTransport::new()
        };
        office.pass(&too_large, delivery_tests::after(seconds));
        let notices = usize::from(seconds >= LATE);
        // The delivery of the other mail ends the alert, so the next try gives a new one.
        alerts += 1;
        assert_eq!(office.counts(), [notices, 0, alerts], "{seconds}");

        // This pass delivers other mail between two tries of the retry.
        let between = delivery_tests::after(seconds + 60);
        office.admit_urgent(STAFF, &format!("other {round}"), between);
        let live = confirms();
        office.pass(&live, between);
        assert_eq!(live.count(), 1, "{seconds}");
        assert_eq!(office.counts(), [notices, 0, alerts], "{seconds}");
        assert_eq!(
            office.scene.schedule()["delay"]["since"],
            json!(delivery_tests::due())
        );
        assert_eq!(office.markers(), vec![kept.id; notices]);
    }
}

#[test]
fn a_pass_that_delivers_only_a_part_of_the_mail_gives_the_notice_about_the_other_part() {
    let later = SubmitResult::Later(delivery_tests::due());
    // The route keeps the routine message of the first case and the urgent one of the second.
    for (routine, urgent, submits) in [
        (SESSION, STAFF, [WRITTEN, later.clone()]),
        (STAFF, SESSION, [later.clone(), WRITTEN]),
    ] {
        let office = Office::new();
        office.admit(&office.message(routine, "routine", delivery_tests::arrival()));
        office.admit_urgent(urgent, "urgent", delivery_tests::due());
        let transport = ScriptedTransport::with(&submits, &[ReceiptCheck::Confirmed]);
        office.pass(&transport, delivery_tests::due());
        assert_eq!((transport.count(), office.scene.unclaimed()), (1, 1));
        for (seconds, notices) in [(LATE - 1, 0), (LATE, 1), (LATE + 300, 1)] {
            let transport = ScriptedTransport::with(slice::from_ref(&later), &[]);
            office.pass(&transport, delivery_tests::after(seconds));
            assert_eq!(office.counts(), [notices, 0, 0], "{routine}: {seconds}");
        }
    }
}

#[test]
fn a_pass_that_stops_after_a_delivery_keeps_the_delay_of_the_mail_after_it() {
    let mut office = Office::new();
    let kept = office.message(SESSION, "kept", delivery_tests::arrival());
    office.admit(&kept);
    let absent = not_live();
    for seconds in [0, LATE] {
        office.pass(&absent, delivery_tests::after(seconds));
    }
    assert_eq!(office.counts(), [1, 0, 0]);

    let cpu_time = office.scene.settings.wake.cpu_time;
    office.scene.settings.wake.cpu_time = Duration::ZERO;
    let stopped = delivery_tests::after(LATE + 60);
    office.admit_urgent(STAFF, "urgent", stopped);
    let live = confirms();
    office.pass(&live, stopped);
    assert_eq!((live.count(), office.scene.unclaimed()), (1, 1));
    assert_eq!(office.markers(), [kept.id]);
    assert_eq!(
        office.scene.schedule()["delay"]["since"],
        json!(delivery_tests::due())
    );

    office.scene.settings.wake.cpu_time = cpu_time;
    for seconds in [LATE + 300, 2 * LATE + 600] {
        office.pass(&absent, delivery_tests::after(seconds));
        assert_eq!(office.counts(), [1, 0, 0], "{seconds}");
    }
}

#[test]
fn mail_that_is_not_due_keeps_no_delay() {
    let office = Office::new();
    office.admit_urgent(SESSION, "kept", delivery_tests::due());
    let absent = not_live();
    for seconds in [0, LATE] {
        office.pass(&absent, delivery_tests::after(seconds));
    }
    assert_eq!(office.counts(), [1, 0, 0]);

    // The recipient is live again while a routine message of the same sender is in its quiet
    // period.
    let sent = LATE + 60;
    let routine = office.message(SESSION, "routine", delivery_tests::after(sent));
    office.admit(&routine);
    let live = confirms();
    office.pass(&live, delivery_tests::after(sent + 60));
    assert_eq!((live.count(), office.scene.unclaimed()), (1, 1));
    assert_eq!(office.markers(), []);

    let due = sent + QUIET.as_secs();
    for (seconds, notices) in [(due, 1), (due + LATE - 1, 1), (due + LATE, 2)] {
        office.pass(&absent, delivery_tests::after(seconds));
        assert_eq!(office.counts(), [notices, 0, 0], "{seconds}");
    }
    assert_eq!(office.markers(), [routine.id]);
}

#[test]
fn an_error_before_the_write_is_also_a_cause() {
    let office = Office::new();
    office.admit(&office.message(SESSION, "body", delivery_tests::arrival()));
    let transport = ScriptedTransport::new();
    let unknown = || RoutingError::Unknown(office.scene.settings.alert_duty.clone());
    for (seconds, notices) in [(0, 0), (LATE - 1, 0), (LATE, 1), (LATE + 300, 1)] {
        // Only the first read of the pass, which the delivery makes, has the error.
        let reads = Cell::new(0);
        let read_recipient = |_: IndexBuild, _: &mut Budget| {
            if reads.replace(reads.get() + 1) == 0 {
                Err(unknown())
            } else {
                Ok(office.scene.recipient.clone())
            }
        };
        let result = office.pass_that_reads(
            &office.scene,
            PassRoute::On(&transport),
            &read_recipient,
            &no_owner,
            delivery_tests::after(seconds),
        );
        assert!(matches!(result, Err(PassError::Delivery(_))), "{result:?}");
        assert_eq!(office.counts(), [notices, 0, 0], "{seconds}");
    }
    assert_eq!((transport.count(), office.scene.unclaimed()), (0, 1));
    let notice = office.one_notice(SESSION);
    assert!(notice.contains(&unknown().to_string()), "{notice}");
}

#[test]
fn a_delivered_message_leaves_its_marker_to_other_mail_of_its_sender() {
    let office = Office::new();
    let [first, second] =
        ["first", "second"].map(|body| office.admit_urgent(SESSION, body, delivery_tests::due()));
    let absent = not_live();
    for seconds in [0, LATE] {
        office.pass(&absent, delivery_tests::after(seconds));
    }
    assert_eq!(
        (office.counts(), office.markers()),
        ([1, 0, 0], vec![first.id])
    );

    let later = SubmitResult::Later(delivery_tests::due());
    let transport = ScriptedTransport::with(&[WRITTEN, later.clone()], &[ReceiptCheck::Confirmed]);
    office.pass(&transport, delivery_tests::after(LATE + 300));
    assert_eq!((transport.count(), office.scene.unclaimed()), (1, 1));
    assert_eq!(office.markers(), [second.id]);

    // With no receipt of the notice, only the marker prevents a second copy.
    office.forget_notices(SESSION);
    let transport = ScriptedTransport::with(&[later], &[]);
    office.pass(&transport, delivery_tests::after(LATE + 600));
    assert_eq!(office.counts(), [0, 0, 0]);
}

#[test]
fn a_pass_with_no_time_for_the_mail_after_its_stall_is_also_a_cause() {
    let mut office = Office::new();
    // Each check that the system stops keeps its bytes, and the claim must stay for all checks.
    office.scene.settings.delivery.read_bytes *= 4;
    let sent = office.message(STAFF, "sent", delivery_tests::arrival());
    office.admit(&sent);
    office.pass(&ScriptedTransport::new(), delivery_tests::due());
    let start = delivery_tests::after(1000);
    let kept = office.message(SESSION, "kept", delivery_tests::after(10));
    office.admit(&kept);
    // The check of the first message cannot read it, so its claim stays as it is.
    fixture::make_unreadable(&office.scene.body_file(sent.id));
    office.scene.settings.wake.cpu_time = Duration::ZERO;
    let owner = |_: &Settings, _: &mut Budget| Ok(pass_tests::owner());
    for (seconds, notices) in [(0, 0), (LATE - 1, 0), (LATE, 1), (LATE + 300, 1)] {
        let transport = confirms();
        let now = start.plus(Duration::from_secs(seconds));
        let result = office.pass_of(&office.scene, PassRoute::On(&transport), &owner, now);
        assert!(matches!(result, Err(PassError::Delivery(_))), "{result:?}");
        assert_eq!(office.counts(), [notices, 0, 1], "{seconds}");
    }
    let notice = office.one_notice(SESSION);
    assert!(notice.contains(&kept.id.to_string()), "{notice}");
    assert!(notice.contains("used its processor time"), "{notice}");
}

#[test]
fn a_later_sender_gets_its_own_notice_when_its_mail_is_late() {
    let mut office = Office::new();
    office.scene.recipient.destination = CurrentDestination::None;
    let transport = ScriptedTransport::new();
    office.admit(&office.message(SESSION, "first", delivery_tests::arrival()));
    office.pass(&transport, delivery_tests::due());
    let later = office.message(STAFF, "later", delivery_tests::after(600));
    office.admit(&later);
    // This mail joins the open batch, so it is due when it comes.
    let late = 600 + LATE;
    for (seconds, notices) in [
        (LATE, [1, 0, 0]),
        (late - 1, [1, 0, 0]),
        (late, [1, 1, 0]),
        (late + 300, [1, 1, 0]),
    ] {
        office.pass(&transport, delivery_tests::after(seconds));
        assert_eq!(office.counts(), notices, "{seconds}");
    }
    let notice = office.one_notice(STAFF);
    assert!(notice.contains(&later.id.to_string()), "{notice}");
}

#[test]
fn a_lost_message_leaves_its_marker_to_other_mail_of_its_sender() {
    // The sender of the second message, and the number of the senders.
    for (sender, senders) in [(SESSION, 1), (STAFF, 2)] {
        let office = Office::new();
        let messages = [(SESSION, "first"), (sender, "second")]
            .map(|(sender, body)| office.message(sender, body, delivery_tests::arrival()));
        for message in &messages {
            office.admit(message);
        }
        let ids = messages.map(|message| message.id);
        let transport = not_live();
        for seconds in [0, LATE] {
            office.pass(&transport, delivery_tests::after(seconds));
        }
        assert_eq!(office.markers(), ids[..senders]);
        assert_eq!(office.counts(), [1, senders - 1, 0]);

        fs::write(office.scene.body_file(ids[0]), "{").unwrap();
        // The second pass sends the alert about the lost message.
        for (seconds, alerts) in [(LATE + 300, 0), (LATE + 600, 1), (LATE + 900, 1)] {
            office.pass(&transport, delivery_tests::after(seconds));
            assert_eq!(office.markers(), ids[1..], "{seconds}");
            assert_eq!(office.counts(), [1, senders - 1, alerts], "{seconds}");
        }
    }
}

#[test]
fn mail_in_an_attempt_that_does_not_end_also_waits_for_the_recipient() {
    let mut office = Office::new();
    let message = office.message(SESSION, "body", delivery_tests::arrival());
    office.admit(&message);
    office
        .scene
        .prepare_claim(&message, delivery_tests::arrival());
    office.scene.recipient.destination = CurrentDestination::None;
    for (seconds, notices) in [(0, 0), (LATE - 1, 0), (LATE, 1)] {
        office.pass(&ScriptedTransport::new(), delivery_tests::after(seconds));
        assert_eq!(office.scene.unclaimed(), 0);
        assert_eq!(
            office.scene.schedule()["delay"],
            json!({
                "kind": "delayed",
                "since": delivery_tests::due(),
                "cause": "the recipient is not live",
            })
        );
        assert_eq!(office.counts(), [notices, 0, 0], "{seconds}");
    }
}

#[test]
fn a_delay_from_a_later_time_starts_now() {
    let mut office = Office::new();
    office.scene.recipient.destination = CurrentDestination::None;
    office.admit(&office.message(SESSION, "body", delivery_tests::arrival()));
    // Another setting of the clock gave this time.
    let later = delivery_tests::after(2 * LATE);
    office.change_schedule(|schedule| {
        schedule["delay"] = json!({ "kind": "delayed", "since": later, "cause": "cause" });
    });
    for (seconds, notices) in [(0, 0), (LATE - 1, 0), (LATE, 1)] {
        office.pass(&ScriptedTransport::new(), delivery_tests::after(seconds));
        assert_eq!(
            office.scene.schedule()["delay"]["since"],
            json!(delivery_tests::due())
        );
        assert_eq!(office.counts(), [notices, 0, 0], "{seconds}");
    }
}

#[test]
fn a_prompt_gives_the_notice_about_a_delay_a_later_time() {
    // The recipient is absent from the first attempt or from the retry.
    for absent_from in [0, 30] {
        let mut office = Office::new();
        office.admit(&office.message(SESSION, "body", delivery_tests::arrival()));
        let transport = ScriptedTransport::with(&[REFUSED], &[]);
        for seconds in [0, 30] {
            if seconds == absent_from {
                office.scene.recipient.destination = CurrentDestination::None;
            }
            office.pass(&transport, delivery_tests::after(seconds));
        }
        assert_eq!(transport.count(), usize::from(absent_from > 0));
        // The absence or the refusal starts the delay at the first attempt.
        assert_eq!(
            office.scene.schedule()["delay"]["since"],
            json!(delivery_tests::due())
        );
        office.scene.record_prompt(delivery_tests::after(300));
        // The mail is due after the quiet period of the prompt.
        let late = 300 + delivery_tests::QUIET.as_secs() + LATE;
        for (seconds, notices) in [(LATE, 0), (late - 1, 0), (late, 1)] {
            office.pass(&transport, delivery_tests::after(seconds));
            assert_eq!(office.counts(), [notices, 0, 0], "{absent_from}: {seconds}");
        }
    }
}

#[test]
fn mail_whose_delivery_nobody_expects_gives_no_notice_about_a_delay() {
    let transport = ScriptedTransport::new();
    let on = PassRoute::On(&transport);
    // No notice can reach the sender of this message.
    let no_route: Change = |message| message.reply_route = None;
    let cases: [(Hold, PassRoute<'_>, Change, &str); 7] = [
        (Hold::Paused, on, |_| (), "not_delayed"),
        (Hold::Exited, on, |_| (), "not_delayed"),
        (Hold::Active, PassRoute::Off, |_| (), "not_delayed"),
        (Hold::Paused, on, no_route, "not_delayed"),
        (Hold::Exited, on, no_route, "not_delayed"),
        (Hold::Active, PassRoute::Off, no_route, "not_delayed"),
        // The mail of the delivery service waits also for an absent recipient.
        (
            Hold::Active,
            on,
            |message| message.from = Sender::delivery_service(),
            "delayed",
        ),
    ];
    for (hold, route, change, delay) in cases {
        let mut office = Office::new();
        office.scene.recipient.hold = hold;
        office.scene.recipient.destination = CurrentDestination::None;
        let mut message = office.message(SESSION, "body", delivery_tests::arrival());
        change(&mut message);
        office.admit(&message);
        for seconds in [0, LATE, 2 * LATE] {
            office.pass_on(route, delivery_tests::after(seconds));
            assert_eq!(office.counts(), [0, 0, 0], "{hold:?}");
            assert_eq!(office.scene.schedule()["delay"]["kind"], delay, "{hold:?}");
        }
        assert_eq!(office.scene.unclaimed(), 1);
    }
}

#[test]
fn the_mailbox_of_a_removed_staff_member_still_works() {
    let mut office = Office::new();
    office.admit(&office.message(SESSION, "sent", delivery_tests::arrival()));
    office.pass(&ScriptedTransport::new(), delivery_tests::due());
    let waiting = office.message(STAFF, "waits", delivery_tests::due());
    office.admit(&waiting);

    office.scene.recipient = RecipientFacts::removed();
    // The claim of the first message gets its proof.
    let checked = office.next_pass(delivery_tests::due());
    office.pass_on(PassRoute::OfClaims, checked);
    let receipts = || office.scene.schedule()["counts"]["receipts"]["entries"].clone();
    assert_eq!((receipts(), office.scene.unclaimed()), (json!(1), 1));

    office.pass_on(PassRoute::OfClaims, checked.plus(Duration::from_secs(LATE)));
    let notice = office.one_notice(STAFF);
    assert!(notice.contains(&waiting.id.to_string()), "{notice}");

    // The cleanup removes the receipt, and the mail stays.
    office.pass_on(
        PassRoute::OfClaims,
        checked.plus(office.scene.settings.receipts.keep),
    );
    assert_eq!((receipts(), office.scene.unclaimed()), (json!(0), 1));
    assert_eq!(office.counts(), [0, 1, 0]);
}
