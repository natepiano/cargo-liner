//! Claims and evidence for the review of stored mail.

use std::fs;
use std::io;
use std::path::PathBuf;

use serde_json::Value;
use serde_json::json;

use super::INDEX;
use super::PAST;
use super::SCHEDULE;
use super::machine::BUILDER;
use super::machine::Machine;
use super::machine::THERE;
use super::request;
use super::request::Request;

/// Changes a file in the mailbox of builder.
pub(super) fn change(
    machine: &Machine,
    file: &str,
    change: impl FnOnce(&mut Value),
) -> io::Result<()> {
    let path = machine.mailbox(BUILDER).join(file);
    let mut value = serde_json::from_slice(&fs::read(&path)?)?;
    change(&mut value);
    fs::write(path, value.to_string())
}

/// Gives the message at `place` in the index to a new delivery with the file that `claim` makes.
/// Returns the ID of the delivery.
pub(super) fn claim(
    machine: &Machine,
    place: usize,
    claim: impl FnOnce(&str) -> String,
) -> io::Result<String> {
    let delivery = Request::new("").id();
    change(machine, INDEX, |index| {
        let entry = &mut index["entries"][place];
        entry["state"] = json!("claimed");
        entry["delivery"] = json!(delivery);
    })?;
    let file = format!("delivery/{delivery}.json");
    fs::write(machine.mailbox(BUILDER).join(file), claim(&delivery))?;
    Ok(delivery)
}

/// A claim of `delivery` with the message `message`. The fields of `end` replace its other fields.
pub(super) fn claim_record(delivery: &str, message: &str, end: &Value) -> String {
    let mut record = json!({
        "delivery": delivery,
        "messages": [message],
        "priority": "routine",
        "destination": {
            "native_id": "session:00000000-0000-4000-8000-000000000001",
            "owner": { "kind": "staff", "staff_id": "s00000000001" },
        },
        "attempt": 3,
        "owner": { "pid": 1, "start": "1" },
        "text_checksum": null,
        "route": null,
        "submitted_at": null,
        "checks_done": 0,
        "read_bytes_left": null,
        "retry_at": null,
        "cause": null,
        "last_check": null,
    });
    for (field, value) in end.as_object().into_iter().flatten() {
        record[field] = value.clone();
    }
    record.to_string()
}

/// The fields of a claim that ended with no proof.
pub(super) fn uncertain(last_check: &Value) -> Value {
    json!({
        "state": "uncertain",
        "text_checksum": request::checksum(b"text"),
        "route": {
            "kind": "claude",
            "session": "session:00000000-0000-4000-8000-000000000001",
            "process": { "pid": 1, "start": "1" },
            "courier": {
                "staff_id": "s00000000005",
                "session": "session:00000000-0000-4000-8000-000000000005",
                "machine": THERE,
                "generation": 1,
            },
            "cursor": {
                "path": "/transcript.jsonl",
                "identity": { "device": 1, "inode": 1 },
                "position": "start_of_file",
            },
        },
        "submitted_at": PAST,
        "checks_done": 4,
        "read_bytes_left": 0,
        "last_check": last_check,
    })
}

/// The fields of a claim whose attempt was refused.
pub(super) fn rejected(retry_at: Option<&str>) -> Value {
    json!({ "state": "rejected", "cause": "the route is closed", "retry_at": retry_at })
}

/// Writes `content` in the evidence file of the owner.
pub(super) fn write_evidence(machine: &Machine, content: &str) -> io::Result<PathBuf> {
    let path = machine.root().join("evidence.json");
    fs::write(&path, content)?;
    Ok(path)
}

/// Sets a fixed time for the message and returns the text of the delivery.
pub(super) fn submitted_text(
    machine: &Machine,
    message: &str,
    body: &str,
    delivery: &str,
) -> io::Result<String> {
    change(machine, &format!("pending/{message}.json"), |message| {
        message["sent_at"] = json!(PAST);
    })?;
    Ok(format!(
        "{body}\n\
         Sender native id: session:00000000-0000-4000-8000-000000000009\n\
         Sender: tester\n\
         Reply to: staff:s00000000009\n\
         Sent: 2026-01-01 00:00 UTC\n\n\
         Delivery ID: {delivery}"
    ))
}

/// The record of the conversation of builder that shows `text` as an input.
pub(super) fn input_record(text: &str) -> String {
    json!({
        "type": "user",
        "sessionId": "00000000-0000-4000-8000-000000000001",
        "isSidechain": false,
        "message": {
            "content": format!("<cross-session-message>\n{text}\n</cross-session-message>"),
        },
        "origin": { "kind": "peer" },
    })
    .to_string()
}

/// Records the notice that permits the owner to retry a failed delivery.
pub(super) fn failed_notice(machine: &Machine, delivery: &str) -> io::Result<()> {
    change(machine, SCHEDULE, |schedule| {
        schedule["notices"] = json!([{
            "condition": { "kind": "failed", "delivery": delivery },
            "since": PAST,
            "state": "sent",
        }]);
    })
}
