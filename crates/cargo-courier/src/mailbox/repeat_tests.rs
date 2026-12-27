//! Scenarios of the count of repeated texts.

use std::array;
use std::fs;
use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use super::constants::REPEAT_COPIES;
use super::constants::REPEAT_ENTRY_BYTES;
use super::constants::REPEAT_FILE;
use super::constants::REPEAT_TEXTS;
use super::constants::SETTLEMENT_TIME;
use super::delivery::Delivered;
use super::delivery::Mail;
use super::delivery_tests;
use super::delivery_tests::Scene;
use super::delivery_tests::ScriptedTransport;
use super::delivery_tests::WRITTEN;
use super::delivery_tests::WriterState;
use super::fixture;
use super::fixture::Fixture;
use super::lock::MailboxLock;
use super::receipts::ReceiptResult;
use super::recovery_tests;
use super::repeat;
use super::repeat::RepeatDecision;
use super::schedule::DeliveryNoticeState;
use super::settlement;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::budget::ReadAllowance;
use crate::budget::tests;
use crate::config::Settings;
use crate::constants::PRIVATE_FOLDER_MODE;
use crate::identity::Checksum;
use crate::identity::Priority;
use crate::message::Protection;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::transport::ReceiptCheck;

fn start() -> Timestamp { fixture::time("2026-02-28T10:00:00Z") }

fn count(
    lock: &MailboxLock,
    message: &StoredMessage,
    now: Timestamp,
    settings: &Settings,
) -> RepeatDecision {
    let protection = Protection::Normal;
    repeat::count(
        lock,
        message,
        protection,
        now,
        settings,
        &mut fixture::budget(),
    )
    .unwrap()
}

#[test]
fn the_third_copy_inside_the_window_is_held() {
    let mut fixture = Fixture::new();
    let mailbox = fixture.open().unwrap();
    let settings = &fixture.settings;
    let lock = mailbox.lock(&fixture.budget).unwrap();
    let window = settings.repeats.window;
    let mut now = start();
    // The window starts again at each copy.
    for decision in [
        RepeatDecision::Pass,
        RepeatDecision::Pass,
        RepeatDecision::Hold { copy: 3 },
        RepeatDecision::Hold { copy: 4 },
    ] {
        now = now.plus(window.checked_sub(Duration::from_secs(1)).unwrap());
        assert_eq!(
            count(&lock, &fixture::message("text"), now, settings),
            decision
        );
    }
    for other in [
        fixture::message("other"),
        fixture::message_from("session:b", "text"),
    ] {
        assert_eq!(count(&lock, &other, now, settings), RepeatDecision::Pass);
    }

    let person = Protection::Protected;
    let text = fixture::message("text");
    let decision = repeat::count(&lock, &text, person, now, settings, &mut fixture::budget());
    assert_eq!(decision.unwrap(), RepeatDecision::Pass);

    let after = now.plus(window);
    assert_eq!(count(&lock, &text, after, settings), RepeatDecision::Pass);
}

#[test]
fn one_message_is_counted_one_time() {
    let mut fixture = Fixture::new();
    let mailbox = fixture.open().unwrap();
    let settings = &fixture.settings;
    let lock = mailbox.lock(&fixture.budget).unwrap();
    let first = fixture::message("text");
    for _ in 0..4 {
        let decision = count(&lock, &first, start(), settings);
        assert_eq!(decision, RepeatDecision::Pass);
    }
    count(&lock, &fixture::message("text"), start(), settings);
    let third = fixture::message("text");
    for _ in 0..2 {
        let decision = count(&lock, &third, start(), settings);
        assert_eq!(decision, RepeatDecision::Hold { copy: 3 });
    }
}

#[test]
fn each_counted_message_keeps_its_decision() {
    let mut fixture = Fixture::new();
    let mailbox = fixture.open().unwrap();
    let settings = &fixture.settings;
    let lock = mailbox.lock(&fixture.budget).unwrap();
    let copies: [_; REPEAT_COPIES] = array::from_fn(|_| fixture::message("text"));
    let decisions = [
        RepeatDecision::Pass,
        RepeatDecision::Pass,
        RepeatDecision::Hold { copy: 3 },
        RepeatDecision::Hold { copy: 4 },
    ];
    // The second round has the same messages again.
    for round in 1..=2 {
        for (copy, decision) in copies.iter().zip(decisions) {
            let again = count(&lock, copy, start(), settings);
            assert_eq!(again, decision, "round {round}");
        }
    }
    let new = count(&lock, &fixture::message("text"), start(), settings);
    assert_eq!(new, RepeatDecision::Hold { copy: 5 });
}

#[test]
fn a_copy_from_the_future_is_outside_the_window() {
    let mut fixture = Fixture::new();
    let mailbox = fixture.open().unwrap();
    let settings = &fixture.settings;
    let lock = mailbox.lock(&fixture.budget).unwrap();
    let permitted = settings.clock_skew;
    let second = Duration::from_secs(1);
    for (body, ahead, decision) in [
        ("permitted", permitted, RepeatDecision::Hold { copy: 3 }),
        ("later", permitted + second, RepeatDecision::Pass),
    ] {
        for _ in 0..2 {
            let ahead = start().plus(ahead);
            let first = count(&lock, &fixture::message(body), ahead, settings);
            assert_eq!(first, RepeatDecision::Pass);
        }
        let now = count(&lock, &fixture::message(body), start(), settings);
        assert_eq!(now, decision, "{body}");
    }
}

#[test]
fn a_damaged_record_is_replaced_and_stops_no_mail() {
    let mut fixture = Fixture::new();
    let mailbox = fixture.open().unwrap();
    let settings = &fixture.settings;
    let lock = mailbox.lock(&fixture.budget).unwrap();
    let path = mailbox.folder.join(REPEAT_FILE);
    let damaged = "{";
    fs::write(&path, damaged).unwrap();
    // A budget that is used up says nothing about the content.
    let late = Budget {
        deadline: Deadline::after(Duration::ZERO),
        ..fixture::budget()
    };
    let small = Budget {
        reads: ReadAllowance::new(0),
        ..fixture::budget()
    };
    for mut budget in [late, small] {
        let text = fixture::message("text");
        let protection = Protection::Normal;
        let refused = repeat::count(&lock, &text, protection, start(), settings, &mut budget);
        assert!(refused.is_err(), "{refused:?}");
        assert_eq!(fs::read_to_string(&path).unwrap(), damaged);
    }

    for decision in [
        RepeatDecision::Pass,
        RepeatDecision::Pass,
        RepeatDecision::Hold { copy: 3 },
    ] {
        let copy = fixture::message("text");
        assert_eq!(count(&lock, &copy, start(), settings), decision);
    }
}

#[test]
fn a_count_that_cannot_be_flushed_still_gives_its_decision() {
    let mut fixture = Fixture::new();
    let mailbox = fixture.open().unwrap();
    let settings = &fixture.settings;
    let lock = mailbox.lock(&fixture.budget).unwrap();
    let copy = fixture::message("text");
    // The folder takes the new name of the record. Its flush fails, because nothing can open it.
    let folder = mailbox.folder.clone();
    fixture::at_next_flush(move || {
        fs::set_permissions(folder, Permissions::from_mode(0o300)).unwrap();
    });
    let decision = count(&lock, &copy, start(), settings);
    fs::set_permissions(&mailbox.folder, Permissions::from_mode(PRIVATE_FOLDER_MODE)).unwrap();
    assert_eq!(decision, RepeatDecision::Pass);
    let record = fixture::stored(&mailbox.folder, REPEAT_FILE);
    assert_eq!(record["entries"][0]["count"], 1);
}

#[test]
fn a_record_that_cannot_be_stored_stops_no_mail() {
    let mut fixture = Fixture::new();
    let mailbox = fixture.open().unwrap();
    let settings = &fixture.settings;
    let lock = mailbox.lock(&fixture.budget).unwrap();
    let path = mailbox.folder.join(REPEAT_FILE);
    fs::create_dir(&path).unwrap();
    for _ in 0..settings.repeats.count {
        let decision = count(&lock, &fixture::message("text"), start(), settings);
        assert_eq!(decision, RepeatDecision::Pass);
    }
    assert!(path.is_dir());
}

#[test]
fn a_message_that_is_taken_back_is_no_copy_of_any_text() {
    let mut fixture = Fixture::new();
    let mailbox = fixture.open().unwrap();
    let settings = &fixture.settings;
    let lock = mailbox.lock(&fixture.budget).unwrap();
    let message = fixture::message("text");
    let mut other_text = message.clone();
    "other".clone_into(&mut other_text.body);
    for counted in [&fixture::message("text"), &message, &other_text] {
        let decision = count(&lock, counted, start(), settings);
        assert_eq!(decision, RepeatDecision::Pass);
    }
    repeat::take_back(&lock, message.id, settings, fixture.budget.deadline);
    let record = fixture::stored(&mailbox.folder, REPEAT_FILE);
    let entries = record["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["count"], 1);
}

#[test]
fn a_removal_at_the_settlement_end_reads_and_changes_nothing() {
    let mut fixture = Fixture::new();
    let mailbox = fixture.open().unwrap();
    let settings = &fixture.settings;
    let lock = mailbox.lock(&fixture.budget).unwrap();
    let message = fixture::message("text");
    assert_eq!(
        count(&lock, &message, start(), settings),
        RepeatDecision::Pass
    );
    let record = || fixture::stored(&mailbox.folder, REPEAT_FILE);
    let before = record();
    assert_eq!(before["entries"][0]["count"], 1);

    let limit = settings.delivery.timeout;
    let deadline = tests::controlled(limit).settled_within(SETTLEMENT_TIME);
    deadline.clock.advance(limit + SETTLEMENT_TIME);
    let mut budget = settlement::budget_after(deadline, settings);
    let used = budget.reads.used();
    repeat::take_back_all(&lock, &[message.id], &mut budget);
    assert_eq!(budget.reads.used(), used);
    assert_eq!(record(), before);

    repeat::take_back(&lock, message.id, settings, deadline);
    assert_eq!(record(), before);
}

/// Stores two messages with one text, as two sends do.
fn add_copies(scene: &Scene) -> [StoredMessage; 2] {
    let arrival = delivery_tests::arrival();
    array::from_fn(|_| {
        let message = scene.add_new("text", arrival);
        assert_eq!(send(scene, &message, arrival), RepeatDecision::Pass);
        message
    })
}

/// Counts `message` in the mailbox of `scene`.
fn send(scene: &Scene, message: &StoredMessage, now: Timestamp) -> RepeatDecision {
    let lock = scene.mailbox.lock(&fixture::budget()).unwrap();
    count(&lock, message, now, &scene.settings)
}

/// The IDs that count as copies of each text.
fn copies(scene: &Scene) -> Vec<Vec<String>> {
    let record = fixture::stored(&scene.mailbox.folder, REPEAT_FILE);
    let entries = record["entries"].as_array().unwrap();
    entries
        .iter()
        .map(|entry| {
            let copies = entry["copies"].as_array().unwrap();
            assert_eq!(entry["count"], copies.len());
            copies
                .iter()
                .map(|copy| copy["id"].as_str().unwrap().to_owned())
                .collect()
        })
        .collect()
}

#[test]
fn a_text_whose_messages_are_all_lost_has_no_copy() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    for message in add_copies(&scene) {
        fs::remove_file(scene.body_file(message.id)).unwrap();
    }
    let transport = ScriptedTransport::new();
    let now = delivery_tests::due();
    let delivered = scene.deliver_in_attempt(&transport, &Mail::Oldest(Priority::Routine), now);
    assert!(matches!(delivered, Ok(Delivered::Lost)), "{delivered:?}");
    assert_eq!(copies(&scene).first(), None);
    for decision in [
        RepeatDecision::Pass,
        RepeatDecision::Pass,
        RepeatDecision::Hold { copy: 3 },
    ] {
        assert_eq!(send(&scene, &fixture::message("text"), now), decision);
    }
}

#[test]
fn a_lost_message_takes_only_itself_out_of_the_copies() {
    // A process can stop after the change of the record and before the end of the message.
    for writer in [WriterState::Running, WriterState::Stopped] {
        let fixture = Fixture::new();
        let scene = Scene::open(fixture.root());
        let [lost, other] = add_copies(&scene);
        fs::remove_file(scene.body_file(lost.id)).unwrap();
        let now = delivery_tests::due();
        if writer == WriterState::Stopped {
            scene.claim(&lost, now);
            {
                let budget = &mut fixture::budget();
                let lock = scene.mailbox.lock(budget).unwrap();
                repeat::take_back_all(&lock, &[lost.id], budget);
            }
            recovery_tests::stop_writers(&scene);
            recovery_tests::recover(&scene, now, 1).unwrap();
        }
        let transport = ScriptedTransport::with(&[WRITTEN], &[ReceiptCheck::Confirmed]);
        let mail = Mail::Oldest(Priority::Routine);
        let delivered = scene.deliver_in_attempt(&transport, &mail, now);
        assert!(
            matches!(delivered, Ok(Delivered::Confirmed)),
            "{delivered:?}"
        );
        scene.assert_failed_alone(lost.id, delivery_tests::due(), &DeliveryNoticeState::Open);
        assert_eq!(copies(&scene), [[other.id.to_string()]]);
    }
}

/// Puts a folder in the place of the file.
fn replace_with_folder(file: &Path) {
    fs::remove_file(file).unwrap();
    fs::create_dir(file).unwrap();
}

#[test]
fn an_unreadable_record_does_not_stop_the_messages_beside_a_lost_one() {
    // A folder counts as an empty record. A file with no access gives an error.
    let changes: [fn(&Path); 2] = [replace_with_folder, fixture::make_unreadable];
    for change in changes {
        let fixture = Fixture::new();
        let scene = Scene::open(fixture.root());
        let [lost, other] = add_copies(&scene);
        fs::remove_file(scene.body_file(lost.id)).unwrap();
        change(&scene.mailbox.folder.join(REPEAT_FILE));
        let transport = ScriptedTransport::with(&[WRITTEN], &[ReceiptCheck::Confirmed]);
        let mail = Mail::Oldest(Priority::Routine);
        let delivered = scene.deliver_in_attempt(&transport, &mail, delivery_tests::due());
        assert!(
            matches!(delivered, Ok(Delivered::Confirmed)),
            "{delivered:?}"
        );
        assert_eq!(transport.count(), 1);
        assert_eq!(scene.receipt(other.id), Some(ReceiptResult::Confirmed));
        scene.assert_failed_alone(lost.id, delivery_tests::due(), &DeliveryNoticeState::Open);
    }
}

#[test]
fn a_smaller_setting_leaves_the_record_readable() {
    let mut fixture = Fixture::new();
    let mailbox = fixture.open().unwrap();
    let settings = &fixture.settings;
    let lock = mailbox.lock(&fixture.budget).unwrap();
    for _ in 0..2 {
        count(&lock, &fixture::message("text"), start(), settings);
    }
    // The setting was larger when the other texts came. The newest text is the last one.
    let mut record = fixture::stored(&mailbox.folder, REPEAT_FILE);
    let entries = record["entries"].as_array_mut().unwrap();
    let newest = entries.pop().unwrap();
    for number in 1..REPEAT_TEXTS {
        let mut other = newest.clone();
        other["fingerprint"] = Checksum::of(number.to_string()).to_string().into();
        entries.push(other);
    }
    entries.push(newest);
    fs::write(mailbox.folder.join(REPEAT_FILE), record.to_string()).unwrap();
    let third = count(&lock, &fixture::message("text"), start(), settings);
    assert_eq!(third, RepeatDecision::Hold { copy: 3 });
}

#[test]
fn a_damaged_copy_number_holds_the_text() {
    let mut fixture = Fixture::new();
    let mailbox = fixture.open().unwrap();
    let settings = &fixture.settings;
    let lock = mailbox.lock(&fixture.budget).unwrap();
    count(&lock, &fixture::message("text"), start(), settings);
    let mut record = fixture::stored(&mailbox.folder, REPEAT_FILE);
    record["entries"][0]["count"] = u64::MAX.into();
    fs::write(mailbox.folder.join(REPEAT_FILE), record.to_string()).unwrap();
    let decision = count(&lock, &fixture::message("text"), start(), settings);
    assert_eq!(decision, RepeatDecision::Hold { copy: u64::MAX });

    // With each copy that an entry can name, this is the largest one. It fits its share with the
    // comma after it.
    for _ in 0..REPEAT_COPIES {
        count(&lock, &fixture::message("text"), start(), settings);
    }
    let record = fixture::stored(&mailbox.folder, REPEAT_FILE);
    let largest = record["entries"][0].to_string();
    assert!(largest.len() < REPEAT_ENTRY_BYTES);
}

#[test]
fn the_oldest_text_leaves_a_full_record() {
    let mut fixture = Fixture::new();
    fixture.settings.repeats.keys = 2;
    let mailbox = fixture.open().unwrap();
    let settings = &fixture.settings;
    let lock = mailbox.lock(&fixture.budget).unwrap();
    let mut now = start();
    // The second copy of `a` makes `b` the oldest text when `c` comes.
    for (body, decision) in [
        ("a", RepeatDecision::Pass),
        ("b", RepeatDecision::Pass),
        ("a", RepeatDecision::Pass),
        ("c", RepeatDecision::Pass),
        ("a", RepeatDecision::Hold { copy: 3 }),
        ("b", RepeatDecision::Pass),
        ("b", RepeatDecision::Pass),
        ("b", RepeatDecision::Hold { copy: 3 }),
    ] {
        now = now.plus(Duration::from_secs(1));
        assert_eq!(
            count(&lock, &fixture::message(body), now, settings),
            decision
        );
        let record = fixture::stored(&mailbox.folder, REPEAT_FILE);
        assert!(record["entries"].as_array().unwrap().len() as u64 <= settings.repeats.keys);
    }
}
