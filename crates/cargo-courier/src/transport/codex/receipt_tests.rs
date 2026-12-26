//! Receipt checks against the history of one thread.

use std::fs;
use std::fs::OpenOptions;
use std::io::Write;

use serde_json::Value;
use serde_json::json;
use tempfile::TempDir;

use super::receipt;
use crate::bounded::file_tail;
use crate::bounded::fixture;
use crate::budget::tests;
use crate::config::Settings;
use crate::identity::DeliveryId;
use crate::mailbox::fixture::message;
use crate::message::notice;
use crate::transport::ExpectedText;
use crate::transport::ProvenRoute;
use crate::transport::ReceiptCheck;
use crate::transport::StopReason;
use crate::transport::claude;
use crate::zone::Zone;

const COMPLETED: &str = include_str!("../../../tests/fixtures/codex_history/completed.jsonl");
const ROUTE: &str = include_str!("../../../tests/fixtures/codex_history/route.json");
const STARTED: &str = include_str!("../../../tests/fixtures/codex_history/started.jsonl");
const TEXT: &str = "Read \"one\".\n\nDelivery ID: 00000000-0000-7000-8000-000000000001";
const THREAD: &str = "01900000-0000-7000-8000-000000000001";

struct History {
    folder: TempDir,
    route:  ProvenRoute,
}

impl History {
    fn new() -> Self {
        let folder = TempDir::new().unwrap();
        let path = folder.path().join("history.jsonl");
        // An old copy of the input must never confirm a new submission.
        fs::write(&path, COMPLETED).unwrap();
        let mut route: Value = serde_json::from_str(ROUTE).unwrap();
        route["cursor"] = json!(file_tail::cursor_at_end(&path, &mut tests::ample()).unwrap());
        Self {
            folder,
            route: serde_json::from_value(route).unwrap(),
        }
    }

    fn append(&self, records: &str) {
        let mut file = OpenOptions::new()
            .append(true)
            .open(self.folder.path().join("history.jsonl"))
            .unwrap();
        file.write_all(records.as_bytes()).unwrap();
    }

    fn check(&mut self) -> ReceiptCheck {
        receipt::check(
            &mut self.route,
            &ExpectedText::of(TEXT),
            &mut tests::ample(),
        )
    }
}

#[test]
fn only_the_completed_input_after_the_cursor_confirms_the_delivery() {
    let mut history = History::new();
    history.append(STARTED);
    assert_eq!(history.check(), ReceiptCheck::NotFound);
    history.append("invalid json\n");
    let oversized =
        "x".repeat(usize::try_from(claude::smallest_check(TEXT.len() as u64)).unwrap() * 2);
    history.append(&format!("{oversized}\n"));
    history.append(COMPLETED);
    assert_eq!(history.check(), ReceiptCheck::Confirmed);
}

#[test]
fn another_client_id_cannot_confirm_the_same_text() {
    let mut history = History::new();
    let mut record: Value = serde_json::from_str(COMPLETED).unwrap();
    record["payload"]["item"]["client_id"] = json!("00000000-0000-7000-8000-000000000002");
    history.append(&format!("{record}\n"));
    assert_eq!(history.check(), ReceiptCheck::NotFound);
}

#[test]
fn only_one_text_of_the_right_user_message_proves_receipt() {
    for (field, value) in [
        ("/type", json!("response_item")),
        ("/payload/type", json!("item_started")),
        (
            "/payload/thread_id",
            json!("01900000-0000-7000-8000-000000000002"),
        ),
        ("/payload/item/type", json!("AgentMessage")),
        ("/payload/item/content/0/type", json!("image")),
        (
            "/payload/item/content/0/text",
            json!(TEXT.replace("one", "owe")),
        ),
        (
            "/payload/item/content",
            json!([{"type":"text","text":TEXT},{"type":"text","text":""}]),
        ),
    ] {
        let mut record: Value = serde_json::from_str(COMPLETED).unwrap();
        *record.pointer_mut(field).unwrap() = value;
        let line = format!("{record}\n");
        let mut history = History::new();
        history.append(&line);
        assert_eq!(history.check(), ReceiptCheck::NotFound, "{field}");
        assert!(
            !receipt::proves_read(line.as_bytes(), THREAD, TEXT),
            "{field}"
        );
    }
}

#[test]
fn a_short_check_keeps_the_input_for_the_next_check() {
    let mut history = History::new();
    history.append(COMPLETED);
    let mut budget = fixture::budget(COMPLETED.len() as u64 / 2);
    let answer = receipt::check(&mut history.route, &ExpectedText::of(TEXT), &mut budget);
    assert_eq!(answer, ReceiptCheck::Stopped(StopReason::OversizedRecord));
    assert_eq!(history.check(), ReceiptCheck::Confirmed);
}

#[test]
fn a_replacement_with_the_right_input_stops_the_check() {
    let mut history = History::new();
    let replacement = history.folder.path().join("replacement");
    fs::write(&replacement, COMPLETED.repeat(2)).unwrap();
    fs::rename(replacement, history.folder.path().join("history.jsonl")).unwrap();
    assert_eq!(history.check(), ReceiptCheck::Stopped(StopReason::Replaced));
}

#[test]
fn the_smallest_check_reads_the_largest_codex_group() {
    let mut history = History::new();
    let bytes = Settings::load(history.folder.path()).batch.bytes;
    let text = "a".repeat(usize::try_from(bytes).unwrap() - TEXT.len()) + TEXT;
    let mut record: Value = serde_json::from_str(COMPLETED).unwrap();
    record["payload"]["item"]["content"][0]["text"] = json!(text);
    history.append(&format!("{record}\n"));
    let mut budget = fixture::budget(claude::smallest_check(bytes));
    let answer = receipt::check(&mut history.route, &ExpectedText::of(&text), &mut budget);
    assert_eq!(answer, ReceiptCheck::Confirmed);
}

#[test]
fn both_notice_forms_confirm_with_their_own_delivery_id() {
    let messages = [message("first"), message("second")];
    let delivery = DeliveryId::new();
    let id = delivery.to_string();
    for text in [
        notice::single(&messages[0], delivery, &Zone::UTC),
        notice::grouped(&messages, delivery, &Zone::UTC),
    ] {
        assert_eq!(notice::delivery_id(&text), Some(id.as_str()));
        let mut history = History::new();
        let mut record: Value = serde_json::from_str(COMPLETED).unwrap();
        let item = &mut record["payload"]["item"];
        item["client_id"] = json!(id);
        item["content"][0]["text"] = json!(text);
        history.append(&format!("{record}\n"));
        let answer = receipt::check(
            &mut history.route,
            &ExpectedText::of(&text),
            &mut tests::ample(),
        );
        assert_eq!(answer, ReceiptCheck::Confirmed);
    }
}
