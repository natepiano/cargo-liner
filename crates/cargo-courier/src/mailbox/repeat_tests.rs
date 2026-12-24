//! Scenarios of the count of repeated texts.

use std::fs;
use std::time::Duration;

use super::constants::REPEAT_ENTRY_BYTES;
use super::constants::REPEAT_FILE;
use super::fixture;
use super::fixture::Fixture;
use super::lock::MailboxLock;
use super::repeat;
use super::repeat::RepeatDecision;
use crate::config::Settings;
use crate::message::Protection;
use crate::message::StoredMessage;
use crate::message::Timestamp;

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

    // This entry has the largest count, and it fits its share with the comma after it.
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
        assert!(record["entries"].as_array().unwrap().len() <= 2);
    }
}
