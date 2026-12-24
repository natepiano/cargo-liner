//! The requests between two machines: `receive` and `status`.

mod support;
#[path = "support/two_machines.rs"]
mod two_machines;

use std::array;
use std::fs;
use std::io;
use std::io::BufRead;
use std::io::BufReader;
use std::io::Write;
use std::path::PathBuf;
use std::process::Output;
use std::thread;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use jiff::Timestamp;
use serde_json::Value;
use serde_json::json;
use sha2::Digest;
use sha2::Sha256;
use support::courier;
use two_machines::Connection;
use two_machines::HERE;
use two_machines::Machine;
use two_machines::THERE;
use two_machines::TwoMachines;
use uuid::Uuid;

const BUILDER: &str = "staff-s00000000001";
const MAILBOX_INDEX: &str = "index.json";
const SSH_CALL: &str = "-o BatchMode=yes -o ConnectTimeout=5 server -- cargo-courier receive\n";

/// One request to `receive`: the header and the body after it.
struct Request {
    header: Value,
    body:   Vec<u8>,
}

impl Request {
    /// A message from the member s00000000009 on the other machine to builder.
    fn new(body: &str) -> Self {
        let now = time(SystemTime::now());
        Self {
            header: json!({
                "v": 1,
                "kind": "new",
                "settings_version": 1,
                "sender_clock": now,
                "remaining": { "read_bytes": 900_000, "milliseconds": 25_000 },
                "message": {
                    "id": Uuid::now_v7(),
                    "from": {
                        "name": "tester",
                        "identity": {
                            "kind": "staff",
                            "staff_id": "s00000000009",
                            "native_id": "session:00000000-0000-4000-8000-000000000009",
                        },
                    },
                    "sender_family": "claude",
                    "to": "builder",
                    "address_type": "name",
                    "recipient": { "kind": "staff", "staff_id": "s00000000001" },
                    "reply_route": { "address": "staff:s00000000009", "machine": HERE },
                    "sent_at": now,
                    "priority": "routine",
                    "body": "",
                },
                "quiet": { "kind": "minutes", "minutes": 15.0 },
                "hold": "active",
                "protection": "normal",
                "body_bytes": body.len(),
                "body_checksum": checksum(body.as_bytes()),
            }),
            body:   body.as_bytes().to_vec(),
        }
    }

    /// The sender that `status --from tester` has where no conversation started the command.
    fn without_session(mut self) -> Self {
        self.set(
            "/message/from/identity",
            json!({ "kind": "unavailable", "reason": "no_session" }),
        );
        self.set("/message/sender_family", Value::Null);
        self.set("/message/reply_route", Value::Null);
        self
    }

    /// The question for the result of this message, which has no text.
    fn question(&self, sender: &str) -> Self {
        Self {
            header: json!({
                "v": self.header["v"],
                "kind": "status",
                "settings_version": self.header["settings_version"],
                "sender_clock": self.header["sender_clock"],
                "remaining": self.header["remaining"],
                "id": self.id(),
                "sender": sender,
                "recipient": BUILDER,
            }),
            body:   Vec::new(),
        }
    }

    fn with(mut self, pointer: &str, value: Value) -> Self {
        self.set(pointer, value);
        self
    }

    fn set(&mut self, pointer: &str, value: Value) {
        if let Some(place) = self.header.pointer_mut(pointer) {
            *place = value;
        }
    }

    fn id(&self) -> String {
        self.header
            .pointer("/message/id")
            .or_else(|| self.header.get("id"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    }

    fn header_line(&self) -> Vec<u8> { format!("{}\n", self.header).into_bytes() }

    fn send(&self, machine: &Machine) -> io::Result<Value> {
        reply(&machine.run(
            &["receive"],
            &[self.header_line(), self.body.clone()].concat(),
        )?)
    }

    fn assert_reply(&self, machine: &Machine, result: &str) -> io::Result<()> {
        let reply = self.send(machine)?;
        assert_eq!(reply["result"], result, "{reply}");
        assert_eq!(reply["id"], self.id(), "{reply}");
        Ok(())
    }
}

/// The text of `time` in the form of a message.
fn time(time: SystemTime) -> String {
    let since_1970 = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let time = i64::try_from(since_1970.as_micros())
        .ok()
        .and_then(|micros| Timestamp::from_microsecond(micros).ok())
        .unwrap_or_default();
    format!("{time:.6}")
}

fn checksum(bytes: &[u8]) -> String {
    let digits: Vec<_> = Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("sha256:{}", digits.concat())
}

/// The last line of `receive`, which is the reply.
fn reply(output: &Output) -> io::Result<Value> {
    let line = output.stdout.trim_ascii_end();
    let line = line
        .rsplit(|byte| *byte == b'\n')
        .next()
        .unwrap_or_default();
    serde_json::from_slice(line).map_err(|error| io::Error::other(format!("{error}: {output:?}")))
}

fn status(machine: &Machine, id: &str, options: &[&str]) -> io::Result<Output> {
    let words = ["status", "--id", id, "--to", "builder", "--from", "tester"];
    machine.run(&[&words, options].concat(), b"")
}

/// The answer that proves nothing about the message.
fn assert_unknown(output: &Output) { assert_status(output, 5, "PENDING", "unknown"); }

fn assert_status(output: &Output, code: i32, header: &str, state: &str) {
    assert_eq!(output.status.code(), Some(code), "{output:?}");
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(text.starts_with(&format!("{header}: ")), "{text}");
    assert!(text.contains(&format!("\nSEND_STATE: {state}\n")), "{text}");
}

#[test]
fn a_repeated_request_stores_one_message_with_its_sender() -> io::Result<()> {
    let machines = TwoMachines::new(Connection::Works)?;
    let request = Request::new("First line.\nSecond \"line\".");
    request.assert_reply(&machines.there, "kept")?;
    request.assert_reply(&machines.there, "saved")?;

    let files = machines.there.pending(BUILDER)?;
    assert_eq!(files.len(), 1, "{files:?}");
    let stored: Value = serde_json::from_slice(&fs::read(&files[0])?)?;
    let mut sent = request.header["message"].clone();
    sent["body"] = json!("First line.\nSecond \"line\".");
    assert_eq!(stored, sent);
    assert_eq!(machines.here.pending(BUILDER)?, Vec::<PathBuf>::new());

    let other = Request::new("other text").with("/message/id", json!(request.id()));
    other.assert_reply(&machines.there, "refused")?;
    assert_eq!(machines.there.pending(BUILDER)?, files);
    Ok(())
}

#[test]
fn many_processes_with_one_id_store_one_message() -> io::Result<()> {
    let machines = TwoMachines::new(Connection::Works)?;
    let request = Request::new("text");
    for _ in 0..4 {
        let replies = thread::scope(|scope| {
            let tasks: [_; 12] = array::from_fn(|_| scope.spawn(|| request.send(&machines.there)));
            tasks
                .into_iter()
                .map(|task| {
                    task.join()
                        .unwrap_or_else(|_| Err(io::Error::other("a thread stopped")))
                })
                .collect::<io::Result<Vec<_>>>()
        })?;
        for reply in replies {
            let result = reply["result"].as_str().unwrap_or_default();
            assert!(
                ["kept", "saved", "in_progress"].contains(&result),
                "{reply}"
            );
        }
        assert_eq!(machines.there.pending(BUILDER)?.len(), 1);
    }
    Ok(())
}

#[test]
fn a_request_that_does_not_fit_is_refused_and_nothing_is_kept() -> io::Result<()> {
    let machines = TwoMachines::new(Connection::Works)?;
    let now = SystemTime::now();
    let hour = Duration::from_hours(1);
    for request in [
        Request::new("text").with("/settings_version", json!(2)),
        Request::new("text").with("/sender_clock", json!(time(now - hour))),
        Request::new("text").with("/sender_clock", json!(time(now + hour))),
        Request::new("text").with("/body_checksum", json!(checksum(b"other"))),
        Request::new("text").with("/v", json!(2)),
        Request::new("text").with("/message/body", json!("text")),
        // The destination knows two members with this name.
        Request::new("text").with("/message/to", json!("twin")),
        // The name belongs to another member there.
        Request::new("text").with(
            "/message/recipient",
            json!({ "kind": "staff", "staff_id": "s00000000002" }),
        ),
    ] {
        request.assert_reply(&machines.there, "refused")?;
    }
    assert!(!machines.there.state().exists());
    Ok(())
}

#[test]
fn a_large_request_gets_its_answer_before_its_body() -> io::Result<()> {
    let machines = TwoMachines::new(Connection::Works)?;
    let large_body = Request::new("").with("/body_bytes", json!(16_385));
    // A header that cannot be read can be the header of a retry.
    let large_header = Request::new("").with("/message/to", json!("a".repeat(4_096)));
    for (request, result, detail) in [
        (
            large_body,
            "refused",
            "the text of the message cannot be read: the input is larger than its limit",
        ),
        (
            large_header,
            "unknown",
            "the header cannot be read: the input is larger than its limit",
        ),
    ] {
        let mut receive = machines.there.start(&["receive"])?;
        // The input stays open, so a command that waits for the body gives the error of its
        // deadline.
        let mut input = receive.input();
        if let Some(input) = &mut input {
            input.write_all(&request.header_line())?;
        }
        let mut last = String::new();
        if let Some(output) = receive.output() {
            for line in BufReader::new(output).lines() {
                last = line?;
            }
        }
        drop(input);
        let reply: Value = serde_json::from_str(&last)?;
        assert_eq!(reply["result"], result, "{reply}");
        assert_eq!(reply["detail"], detail, "{reply}");
    }
    assert!(!machines.there.state().exists());
    Ok(())
}

#[test]
fn the_bytes_of_a_refused_text_count() -> io::Result<()> {
    let machines = TwoMachines::new(Connection::Works)?;
    let text = "a".repeat(100);
    let mut request = Request::new(&text).with("/body_bytes", json!(16_385));
    let with_text = request.send(&machines.there)?;
    request.body.clear();
    let header_only = request.send(&machines.there)?;
    assert_eq!(with_text["result"], "refused", "{with_text}");
    let bytes_read = |reply: &Value| reply["bytes_read"].as_u64().unwrap_or_default();
    assert_eq!(
        bytes_read(&with_text),
        bytes_read(&header_only) + text.len() as u64
    );
    Ok(())
}

#[test]
fn a_receiver_builds_an_index_that_does_not_fit_the_record() -> io::Result<()> {
    let absent = TwoMachines::without_index(Connection::Works)?;
    Request::new("text").assert_reply(&absent.there, "kept")?;

    let stale = TwoMachines::new(Connection::Works)?;
    let staff = stale.there.staff_file();
    let record = fs::read_to_string(&staff)?;
    fs::remove_file(&staff)?;
    fs::write(&staff, record + "\n")?;
    Request::new("text").assert_reply(&stale.there, "kept")?;

    fs::remove_file(&staff)?;
    Request::new("text").assert_reply(&stale.there, "failed")?;
    assert_eq!(stale.there.pending(BUILDER)?.len(), 1);
    Ok(())
}

#[test]
fn an_expired_retry_with_no_record_stores_nothing() -> io::Result<()> {
    let machines = TwoMachines::new(Connection::Works)?;
    let expired = json!(time(SystemTime::now() - Duration::from_hours(25)));
    Request::new("text")
        .with("/kind", json!("retry"))
        .with("/message/sent_at", expired)
        .assert_reply(&machines.there, "no_record")?;
    assert_eq!(machines.there.pending(BUILDER)?, Vec::<PathBuf>::new());

    let retry = Request::new("text").with("/kind", json!("retry"));
    retry.assert_reply(&machines.there, "kept")?;
    retry.assert_reply(&machines.there, "saved")?;
    assert_eq!(machines.there.pending(BUILDER)?.len(), 1);
    Ok(())
}

#[test]
fn a_retry_never_says_that_a_stored_message_is_not_there() -> io::Result<()> {
    let machines = TwoMachines::new(Connection::Works)?;
    let request = Request::new("text");
    request.assert_reply(&machines.there, "kept")?;

    let retry = |id: &str| {
        Request::new("text")
            .with("/kind", json!("retry"))
            .with("/message/id", json!(id))
    };
    let an_hour_ago = SystemTime::now() - Duration::from_hours(1);
    for (pointer, value) in [
        ("/settings_version", json!(2)),
        ("/v", json!(2)),
        ("/sender_clock", json!(time(an_hour_ago))),
        ("/body_checksum", json!(checksum(b"other"))),
        ("/message/to", json!("twin")),
        ("/message/body", json!("text")),
    ] {
        retry(&request.id())
            .with(pointer, value.clone())
            .assert_reply(&machines.there, "saved")?;
        retry(&Uuid::now_v7().to_string())
            .with(pointer, value)
            .assert_reply(&machines.there, "no_record")?;
    }

    fs::remove_file(machines.there.staff_file())?;
    retry(&request.id()).assert_reply(&machines.there, "saved")?;
    assert_eq!(machines.there.pending(BUILDER)?.len(), 1);

    let index = machines.there.mailbox(BUILDER).join(MAILBOX_INDEX);
    fs::remove_file(&index)?;
    fs::write(&index, "{")?;
    retry(&request.id()).assert_reply(&machines.there, "unknown")
}

#[test]
fn status_gives_the_result_and_changes_no_file() -> io::Result<()> {
    let machines = TwoMachines::new(Connection::Works)?;
    let unknown = Uuid::now_v7().to_string();
    let before = (machines.here.tree()?, machines.there.tree()?);
    // The mailbox does not exist yet.
    assert_unknown(&status(&machines.here, &unknown, &[])?);
    assert_unknown(&status(&machines.there, &unknown, &[])?);
    assert_eq!((machines.here.tree()?, machines.there.tree()?), before);

    let request = Request::new("secret text").without_session();
    request.assert_reply(&machines.there, "kept")?;
    let before = (machines.here.tree()?, machines.there.tree()?);
    let id = request.id();
    for (machine, options) in [
        (&machines.here, &[][..]),
        (&machines.here, &["--machine", THERE]),
        (&machines.there, &[]),
        (&machines.there, &["--here"]),
    ] {
        let output = status(machine, &id, options)?;
        assert_status(&output, 0, "KEPT", "saved");
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(text.contains(&format!("\nSEND_ID: {id}\n")), "{text}");
    }
    assert_unknown(&status(&machines.here, &unknown, &[])?);
    assert_eq!((machines.here.tree()?, machines.there.tree()?), before);
    // Each call has only these words, so no text of a message.
    assert_eq!(machines.ssh_calls()?, SSH_CALL.repeat(4));
    Ok(())
}

#[test]
fn a_question_needs_no_equal_settings_and_no_equal_clocks() -> io::Result<()> {
    let machines = TwoMachines::new(Connection::Works)?;
    let request = Request::new("text");
    request.assert_reply(&machines.there, "kept")?;
    let now = SystemTime::now();
    let hour = Duration::from_hours(1);
    for (pointer, value) in [
        ("/settings_version", json!(2)),
        ("/sender_clock", json!(time(now - hour))),
        ("/sender_clock", json!(time(now + hour))),
    ] {
        request
            .question("staff:s00000000009")
            .with(pointer, value)
            .assert_reply(&machines.there, "saved")?;
    }
    Ok(())
}

#[test]
fn a_lost_reply_leaves_the_result_unknown() -> io::Result<()> {
    let machines = TwoMachines::new(Connection::LosesReply)?;
    let request = Request::new("text").without_session();
    request.assert_reply(&machines.there, "kept")?;
    let output = status(&machines.here, &request.id(), &[])?;
    assert_unknown(&output);
    assert_eq!(machines.ssh_calls()?, SSH_CALL);

    // The other machine has the message.
    let output = status(&machines.there, &request.id(), &[])?;
    assert_status(&output, 0, "KEPT", "saved");
    Ok(())
}

#[test]
fn a_damaged_mailbox_proves_nothing_about_a_message() -> io::Result<()> {
    let machines = TwoMachines::new(Connection::Works)?;
    let request = Request::new("text").without_session();
    request.assert_reply(&machines.there, "kept")?;
    let index = machines.there.mailbox(BUILDER).join(MAILBOX_INDEX);
    fs::remove_file(&index)?;
    fs::write(&index, "{")?;

    for machine in [&machines.here, &machines.there] {
        let output = status(machine, &request.id(), &[])?;
        assert_unknown(&output);
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(text.contains("the index cannot be read"), "{text}");
    }
    Request::new("text").assert_reply(&machines.there, "failed")
}

#[test]
fn status_refuses_an_address_that_has_no_mailbox() -> io::Result<()> {
    let id = Uuid::now_v7().to_string();
    for (address, form) in [("User", "user"), ("worker:a", "worker:")] {
        let output = courier(&["status", "--id", &id, "--to", address], b"")?;
        assert_eq!(output.status.code(), Some(2), "{address}: {output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            format!("REFUSED: cargo-courier does not deliver to `{form}`; use send.py\n")
        );
    }
    Ok(())
}

#[test]
fn a_wrong_use_is_an_error_before_any_work() -> io::Result<()> {
    let id = Uuid::now_v7().to_string();
    for words in [
        &["receive", "now"][..],
        &["receive", "--now"],
        &["status"],
        &["status", "--id", &id],
        &["status", "--id", "text", "--to", "builder"],
        &["status", "--id", &id, "--to", "builder", "now"],
        &[
            "status",
            "--id",
            &id,
            "--to",
            "builder",
            "--here",
            "--machine",
            THERE,
        ],
    ] {
        let output = courier(words, b"")?;
        assert_eq!(output.status.code(), Some(2), "{words:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{words:?}: {output:?}");
    }
    Ok(())
}
