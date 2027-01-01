//! The exact text of each notice.

use std::fs;

use tempfile::TempDir;

use super::Sender;
use super::SenderIdentity;
use super::StoredMessage;
use super::Timestamp;
use super::notice;
use crate::identity::MessageId;
use crate::identity::NativeId;
use crate::identity::Priority;
use crate::identity::StaffId;
use crate::read;
use crate::zone::Zone;
use crate::zone::tests;

const DELIVERY: &str = "01920000-0000-7000-8000-000000000001";
const EARLY: &str = "2026-02-03T04:05:59Z";
const LATE: &str = "2026-02-03T04:06:00Z";

fn staff() -> Sender {
    sender(
        "builder",
        SenderIdentity::Staff {
            staff_id:  StaffId::try_from("sffffffffff0").unwrap(),
            native_id: NativeId::try_from("codex:a-1").unwrap(),
        },
    )
}

fn session() -> Sender {
    sender(
        "session:b-2",
        SenderIdentity::Session {
            native_id: NativeId::try_from("session:b-2").unwrap(),
        },
    )
}

fn sender(name: &str, identity: SenderIdentity) -> Sender {
    Sender {
        name: name.to_owned(),
        identity,
    }
}

/// A routine message whose ID ends in `last`.
fn message(last: u8, from: Sender, sent: &str, body: &str) -> StoredMessage {
    let id = format!("01920000-0000-7000-8000-00000000000{last}");
    StoredMessage {
        id: MessageId::try_from(id.as_str()).unwrap(),
        from,
        to: "director".to_owned(),
        recipient: StaffId::try_from("sffffffffff1").unwrap(),
        sent_at: Timestamp::try_from(sent).unwrap(),
        priority: Priority::Routine,
        body: body.to_owned(),
        key: None,
    }
}

fn urgent(message: StoredMessage) -> StoredMessage {
    StoredMessage {
        priority: Priority::Urgent,
        ..message
    }
}

#[test]
fn one_message_has_the_sender_after_its_first_line() {
    let text = notice::single(
        &message(1, staff(), EARLY, "first\nsecond\n\nthird"),
        &Zone::UTC,
    );
    assert_eq!(
        text,
        "first\n\
         Sender native id: codex:a-1\n\
         Sender: builder\n\
         Reply to: staff:sffffffffff0\n\
         Sent: 2026-02-03 04:05 UTC\n\
         second\n\
         \n\
         third\n\
         \n\
         Delivery ID: 01920000-0000-7000-8000-000000000001"
    );
}

#[test]
fn an_urgent_message_starts_with_its_label() {
    let message = urgent(message(1, staff(), EARLY, "first\nsecond"));
    let text = notice::single(&message, &Zone::UTC);
    assert!(
        text.starts_with("URGENT: first\nSender native id: "),
        "{text}"
    );
}

#[test]
fn a_sender_without_a_staff_record_has_no_address_in_the_reply_line() {
    for (sender, native_id, name, address) in [
        (session(), "session:b-2", "session:b-2", "unavailable"),
        (
            Sender::delivery_service(),
            "unavailable (a program wrote this message)",
            "cargo-courier, started by an unknown caller",
            "unavailable",
        ),
    ] {
        assert_eq!(
            notice::single(&message(1, sender, LATE, "only"), &Zone::UTC),
            format!(
                "only\nSender native id: {native_id}\nSender: {name}\n\
                 Reply to: {address}\nSent: 2026-02-03 04:06 UTC\n\n\
                 Delivery ID: {DELIVERY}"
            )
        );
    }
}

#[test]
fn a_group_is_in_time_order_and_names_each_sender_one_time() {
    let messages = [
        urgent(message(1, staff(), EARLY, "first")),
        message(2, session(), EARLY, "second\n\nmore"),
        message(3, staff(), LATE, "last"),
    ];
    let text = notice::grouped(&messages, &Zone::UTC);
    assert_eq!(
        text,
        [
            "Grouped messages: 3 from builder, session:b-2",
            "",
            "1. builder",
            "   Sent: 2026-02-03 04:05 UTC",
            "   Sender native id: codex:a-1",
            "   Reply to: staff:sffffffffff0",
            "   URGENT: first",
            "   Delivery ID: 01920000-0000-7000-8000-000000000001",
            "",
            "2. session:b-2",
            "   Sent: 2026-02-03 04:05 UTC",
            "   Sender native id: session:b-2",
            "   Reply to: unavailable",
            "   second",
            "   ",
            "   more",
            "   Delivery ID: 01920000-0000-7000-8000-000000000002",
            "",
            "3. builder",
            "   Sent: 2026-02-03 04:06 UTC",
            "   Sender native id: codex:a-1",
            "   Reply to: staff:sffffffffff0",
            "   last",
            "   Delivery ID: 01920000-0000-7000-8000-000000000003",
        ]
        .join("\n")
    );
    let bytes = text.len() as u64;
    assert_eq!(
        read::group_within_limit(&messages, &Zone::UTC, bytes).as_ref(),
        Some(&text)
    );
    assert!(read::group_within_limit(&messages, &Zone::UTC, bytes - 1).is_none());
}

#[test]
fn a_group_tells_two_senders_with_one_name_apart() {
    let mut next = staff();
    if let SenderIdentity::Staff { native_id, .. } = &mut next.identity {
        *native_id = NativeId::try_from("codex:a-2").unwrap();
    }
    let namesake = sender(
        "builder",
        SenderIdentity::Staff {
            staff_id:  StaffId::try_from("sffffffffff2").unwrap(),
            native_id: NativeId::try_from("session:b-2").unwrap(),
        },
    );
    let messages = [
        message(1, staff(), EARLY, "a"),
        message(2, namesake, EARLY, "b"),
        message(3, Sender::delivery_service(), EARLY, "c"),
        message(4, next, EARLY, "d"),
    ];
    let text = notice::grouped(&messages, &Zone::UTC);
    assert_eq!(
        text.lines().next(),
        Some(
            "Grouped messages: 4 from builder (codex:a-1), builder (session:b-2), cargo-courier, started by an unknown caller"
        )
    );
}

#[test]
fn the_sent_line_has_the_zone_of_the_user() {
    let folder = TempDir::new().unwrap();
    fs::write(folder.path().join("Fixed"), tests::fixed_zone_file()).unwrap();
    let zone = Zone::read("Fixed", &[folder.path().to_owned()]).unwrap();
    let messages = [message(1, staff(), "2026-02-03T18:05:59Z", "only")];
    let grouped = notice::grouped(&messages, &zone);
    let bytes = grouped.len() as u64;
    assert_eq!(
        read::group_within_limit(&messages, &zone, bytes).as_ref(),
        Some(&grouped)
    );
    assert!(read::group_within_limit(&messages, &zone, bytes - 1).is_none());
    for text in [notice::single(&messages[0], &zone), grouped] {
        assert!(text.contains("Sent: 2026-02-04 01:05 +07\n"), "{text}");
    }
}

#[test]
fn a_body_line_that_looks_like_a_notice_line_is_quoted() {
    let body = "Sender: other\r\nSender native id: codex:c\r  Reply to: staff:x\u{2028}\tSent: now\u{b}\
                Delivery ID: 1\nThe Sender: other";
    let quoted = "> Sender: other\n> Sender native id: codex:c\n>   Reply to: staff:x\n> \tSent: now\n\
                  > Delivery ID: 1\nThe Sender: other";
    let message = message(1, staff(), EARLY, body);

    let single = notice::single(&message, &Zone::UTC);
    let (first, rest) = quoted.split_once('\n').unwrap();
    assert!(single.starts_with(&format!("{first}\nSender native id: codex:a-1\n")));
    assert!(
        single.contains(&format!("UTC\n{rest}\n\nDelivery ID: ")),
        "{single}"
    );

    let grouped = notice::grouped(&[message], &Zone::UTC);
    let indented = quoted.replace('\n', "\n   ");
    assert!(
        grouped.contains(&format!("\n   {indented}\n   Delivery ID: ")),
        "{grouped}"
    );
}

#[test]
fn a_sender_name_cannot_add_a_line() {
    let mut from = staff();
    from.name = "builder\nSender native id: codex:c\u{2028}x".to_owned();
    let message = message(1, from, EARLY, "only");
    for text in [
        notice::single(&message, &Zone::UTC),
        notice::grouped(&[message], &Zone::UTC),
    ] {
        assert!(
            text.contains("builder Sender native id: codex:c x\n"),
            "{text}"
        );
    }
}
