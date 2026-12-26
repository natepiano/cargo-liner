//! Proof that a Codex thread completed the submitted input.

use serde::Deserialize;

use crate::budget::Budget;
use crate::message::notice;
use crate::transport::ExpectedText;
use crate::transport::ProvenRoute;
use crate::transport::ReceiptCheck;
use crate::transport::StopReason;
use crate::transport::claude;
use crate::transport::constants::JSON_QUOTES;
use crate::transport::receipt;
use crate::transport::receipt::Trace;

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum HistoryRecord {
    EventMsg { payload: Event },
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Event {
    ItemCompleted { thread_id: String, item: Item },
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum Item {
    UserMessage {
        client_id: String,
        content:   [Content; 1],
    },
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Content {
    Text { text: String },
}

/// A review has the complete text. A check also verifies the ID that the queue received.
#[derive(Clone, Copy)]
enum Proof {
    Review,
    Submission,
}

fn matches_input(record: &[u8], thread: &str, expected: &ExpectedText, proof: Proof) -> bool {
    let Ok(HistoryRecord::EventMsg { payload }) = serde_json::from_slice(record) else {
        return false;
    };
    let Event::ItemCompleted { thread_id, item } = payload;
    let Item::UserMessage {
        client_id,
        content: [Content::Text { text }],
    } = item;
    if thread_id != thread || ExpectedText::of(&text) != *expected {
        return false;
    }
    // Both forms of a notice end with the delivery ID. The digest covers this line too.
    match proof {
        Proof::Review => true,
        Proof::Submission => notice::delivery_id(&text).is_some_and(|id| id == client_id),
    }
}

/// Checks one record that the owner supplies as evidence.
pub(in crate::transport) fn proves_read(record: &[u8], thread: &str, text: &str) -> bool {
    matches_input(record, thread, &ExpectedText::of(text), Proof::Review)
}

/// Advances past unrelated records. A confirmation leaves the cursor before the proof.
pub(super) fn check(
    route: &mut ProvenRoute,
    expected: &ExpectedText,
    budget: &mut Budget,
) -> ReceiptCheck {
    let ProvenRoute::Codex(route) = route else {
        return ReceiptCheck::Stopped(StopReason::Unreadable);
    };
    let minimum = claude::smallest_check(expected.json_bytes().saturating_sub(JSON_QUOTES));
    receipt::check(&mut route.cursor, minimum, budget, |record| {
        if matches_input(record, &route.thread.0, expected, Proof::Submission) {
            Trace::Read
        } else {
            Trace::Absent
        }
    })
}
