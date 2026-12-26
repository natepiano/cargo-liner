//! The `review` command.

#[path = "support/folder.rs"]
mod folder;
#[path = "support/machine.rs"]
mod machine;
#[path = "support/recorders.rs"]
mod recorders;
#[path = "support/request.rs"]
mod request;
#[path = "support/request_replies.rs"]
mod request_replies;
#[path = "support/temporary_machine.rs"]
mod temporary_machine;
#[path = "support/tree.rs"]
mod tree;

use std::array;
use std::fs;
use std::fs::File;
use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Output;
use std::time::SystemTime;

use machine::BUILDER;
use machine::Machine;
use machine::SYSTEMD_RUN;
use machine::THERE;
use request::Request;
use request::time;
use serde_json::Value;
use serde_json::json;
use temporary_machine::TemporaryMachine;

const INDEX: &str = "index.json";
/// A time that is over.
const PAST: &str = "2026-01-01T00:00:00Z";
const PROGRAM: &str = env!("CARGO_BIN_EXE_cargo-courier");
const REVIEW: [&str; 3] = ["review", "--mailbox", BUILDER];
const SCHEDULE: &str = "schedule.json";

/// A machine whose mailbox of builder has each of `requests`.
fn machine_with(requests: &[Request]) -> io::Result<TemporaryMachine> {
    let machine = TemporaryMachine::new(THERE, PROGRAM)?;
    machine.add_recorder(SYSTEMD_RUN, "")?;
    for request in requests {
        request.assert_reply(&machine, "kept")?;
    }
    Ok(machine)
}

/// Requests with different texts, because the repeat guard holds the third copy of one text.
fn waiting<const COUNT: usize>() -> [Request; COUNT] {
    array::from_fn(|number| Request::new(&format!("text {number}")))
}

/// Changes a file in the mailbox of builder.
fn change(machine: &Machine, file: &str, change: impl FnOnce(&mut Value)) -> io::Result<()> {
    let path = machine.mailbox(BUILDER).join(file);
    let mut value = serde_json::from_slice(&fs::read(&path)?)?;
    change(&mut value);
    fs::write(path, value.to_string())
}

/// Gives the message at `place` in the index to a new delivery with the file `claim`. The result
/// is the ID of the delivery.
fn claim(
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
fn claim_record(delivery: &str, message: &str, end: &Value) -> String {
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
fn uncertain(last_check: &Value) -> Value {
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

/// The fields of the record of a direct message.
fn direct() -> Value {
    let mut fields = uncertain(&Value::Null);
    fields["state"] = json!("direct");
    fields["direct"] = json!({
        "mail": {
            "sender": {
                "name": "tester",
                "identity": {
                    "kind": "session",
                    "native_id": "session:00000000-0000-4000-8000-000000000009",
                },
            },
            "to": "builder",
            "reply_route": null,
        },
        "expected_text": { "checksum": request::checksum(b"text"), "json_bytes": 6 },
        "queue_row": "not_seen",
        "stage": { "kind": "checking" },
    });
    fields
}

/// The fields of a claim whose attempt was refused.
fn rejected(retry_at: Option<&str>) -> Value {
    json!({ "state": "rejected", "cause": "the route is closed", "retry_at": retry_at })
}

/// Writes `content` in the evidence file of the owner.
fn write_evidence(machine: &Machine, content: &str) -> io::Result<PathBuf> {
    let path = machine.root().join("evidence.json");
    fs::write(&path, content)?;
    Ok(path)
}

/// Gives the message `message` a fixed time, and gives the text that `delivery` made of its `body`.
fn submitted_text(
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
fn input_record(text: &str) -> String {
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

/// Runs `review` with `options` for the mailbox of builder.
fn review_with(machine: &Machine, options: &[&str]) -> io::Result<Output> {
    machine.run(&[&REVIEW[..], options].concat(), b"")
}

/// Requires that `review` with `options` prints a refusal that starts with `reason`, changes no
/// file and starts no timer.
fn assert_refused(machine: &Machine, options: &[&str], reason: &str) -> io::Result<()> {
    let before = tree::below(&machine.state())?;
    let timers = machine.calls(SYSTEMD_RUN)?;
    let output = review_with(machine, options)?;
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.starts_with(&format!("REFUSED: {reason}")),
        "{stdout}"
    );
    assert_eq!(tree::below(&machine.state())?, before, "{stdout}");
    assert_eq!(machine.calls(SYSTEMD_RUN)?, timers);
    Ok(())
}

/// Gives each file in the folder `folder` the permissions `mode`.
fn set_mode(folder: &Path, mode: u32) -> io::Result<()> {
    for file in fs::read_dir(folder)? {
        fs::set_permissions(file?.path(), Permissions::from_mode(mode))?;
    }
    Ok(())
}

/// Requires that `review` prints `text`, reads no body, changes no file and starts no timer.
fn assert_review(machine: &Machine, text: &str) -> io::Result<()> {
    let bodies = ["pending", "damaged"].map(|folder| machine.mailbox(BUILDER).join(folder));
    let folders = || bodies.iter().filter(|folder| folder.exists());
    let before = tree::below(&machine.state())?;
    let timers = machine.calls(SYSTEMD_RUN)?;

    folders().try_for_each(|folder| set_mode(folder, 0o000))?;
    let output = machine.run(&REVIEW, b"");
    folders().try_for_each(|folder| set_mode(folder, 0o600))?;

    let output = output?;
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stdout), text);
    assert_eq!(tree::below(&machine.state())?, before);
    assert_eq!(machine.calls(SYSTEMD_RUN)?, timers);
    Ok(())
}

#[test]
fn the_list_has_each_kind_of_mail_that_needs_the_owner() -> io::Result<()> {
    let requests: [_; 8] = waiting();
    let ids = requests.each_ref().map(Request::id);
    let machine = machine_with(&requests)?;
    let mailbox = machine.mailbox(BUILDER);

    let end = uncertain(&json!({ "kind": "no_stop" }));
    let unproved = claim(&machine, 0, |id| claim_record(id, &ids[0], &end))?;
    let end = uncertain(&json!({ "kind": "stopped", "cause": "no file" }));
    let stopped = claim(&machine, 1, |id| claim_record(id, &ids[1], &end))?;
    let damaged = claim(&machine, 2, |_| "{".to_owned())?;
    let failed = claim(&machine, 3, |id| claim_record(id, &ids[3], &rejected(None)))?;
    // A pass continues this claim, so it is not in the list.
    let later = time(SystemTime::now());
    claim(&machine, 4, |id| {
        claim_record(id, &ids[4], &rejected(Some(&later)))
    })?;

    // An item in each of the two folders gave no message.
    let [moved, kept] = [Request::new("").id(), Request::new("").id()];
    let moved_item = mailbox.join(format!("damaged/{moved}.json"));
    fs::create_dir(mailbox.join("damaged"))?;
    fs::write(&moved_item, "12345")?;
    let kept_item = mailbox.join(format!("pending/{kept}.json"));
    fs::write(&kept_item, "123")?;
    change(&machine, SCHEDULE, |schedule| {
        schedule["notices"] = json!([{
            "condition": { "kind": "damaged", "message": kept, "place": "pending" },
            "since": PAST,
            "state": "sent",
        }]);
    })?;

    let repairs = machine.state().join("cargo-courier/repairs");
    let request = json!({
        "owner": THERE,
        "mailbox": BUILDER,
        "version": 1,
        "opened": PAST,
        "error": "the staff record\ncannot be read",
        "alert": "sent",
    });
    fs::create_dir_all(&repairs)?;
    fs::write(
        repairs.join(format!("{THERE}-{BUILDER}.json")),
        request.to_string(),
    )?;

    let mut claims = [
        format!(
            "uncertain {unproved}: messages {}; no receipt check found proof\n",
            ids[0]
        ),
        format!(
            "uncertain {stopped}: messages {}; the last check stopped: no file\n",
            ids[1]
        ),
        format!("damaged {damaged}: messages {}\n", ids[2]),
        format!(
            "failed {failed}: messages {}; the route is closed\n",
            ids[3]
        ),
    ];
    // The order is the one of the delivery IDs.
    claims.sort_by_key(|line| line.split(' ').nth(1).map(str::to_owned));
    let text = format!(
        "{}damaged {moved}: 5 bytes in {}\n\
         damaged {kept}: 3 bytes in {}\n\
         repair: the staff record cannot be read\n\
         waiting: 3\n",
        claims.concat(),
        moved_item.display(),
        kept_item.display()
    );
    assert_review(&machine, &text)
}

#[test]
fn a_mailbox_that_needs_no_owner_has_only_the_number_of_waiting_messages() -> io::Result<()> {
    let urgent = Request::new("text").with("/message/priority", json!("urgent"));
    let machine = machine_with(&[Request::new("text"), urgent])?;
    assert_review(&machine, "waiting: 2\n")
}

#[test]
fn a_review_of_no_mailbox_is_refused() -> io::Result<()> {
    let machine = machine_with(&[])?;
    let output = machine.run(&REVIEW, b"")?;
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("REFUSED: mailbox {BUILDER} does not exist\n")
    );
    assert!(!machine.state().exists());

    for (words, reason) in [
        (&["review"][..], "`--mailbox` is required"),
        (&["review", "--mailbox", "builder"], "`--mailbox`: "),
        (&["review", BUILDER], "unexpected word"),
        (
            &["review", "--delivery", BUILDER],
            "`--mailbox` is required",
        ),
        (
            &["review", "--mailbox", BUILDER, "--other"],
            "unknown option",
        ),
    ] {
        let output = machine.run(words, b"")?;
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert_eq!(output.stdout, b"", "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        let error = format!("cargo-courier review: {reason}");
        assert!(stderr.contains(&error), "{stderr}");
    }
    Ok(())
}

/// Requires that the record of the input ends a delivery with the file `file`. The function gets
/// the ID of the delivery and the ID of its message.
fn assert_closed(file: impl FnOnce(&str, &str) -> String) -> io::Result<()> {
    let request = Request::new("text");
    let message = request.id();
    let machine = machine_with(&[request])?;
    let delivery = claim(&machine, 0, |id| file(id, &message))?;
    let text = submitted_text(&machine, &message, "text", &delivery)?;
    let evidence = write_evidence(&machine, &input_record(&text))?;
    let evidence = evidence.to_string_lossy();
    let options = ["--delivery", &delivery, "--evidence", &evidence];

    let output = review_with(&machine, &options)?;
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("closed {delivery}: messages {message}\n")
    );
    assert_eq!(machine.pending(BUILDER)?.len(), 0);
    assert_review(&machine, "waiting: 0\n")?;
    let reason = format!("the mailbox has no delivery {delivery}\n");
    assert_refused(&machine, &options, &reason)
}

#[test]
fn the_record_of_the_input_ends_an_uncertain_delivery() -> io::Result<()> {
    let end = uncertain(&json!({ "kind": "no_stop" }));
    assert_closed(|delivery, message| claim_record(delivery, message, &end))
}

#[test]
fn the_record_of_the_input_ends_a_damaged_delivery() -> io::Result<()> {
    assert_closed(|_, _| "{".to_owned())
}

#[test]
fn evidence_that_proves_nothing_is_refused() -> io::Result<()> {
    let requests: [_; 3] = waiting();
    let ids = requests.each_ref().map(Request::id);
    let machine = machine_with(&requests)?;
    let end = uncertain(&json!({ "kind": "no_stop" }));
    let unproved = claim(&machine, 0, |id| claim_record(id, &ids[0], &end))?;
    let failed = claim(&machine, 1, |id| claim_record(id, &ids[1], &rejected(None)))?;
    let prepared = json!({ "state": "prepared", "attempt": 1 });
    let prepared = claim(&machine, 2, |id| claim_record(id, &ids[2], &prepared))?;

    let text = submitted_text(&machine, &ids[0], "text 0", &unproved)?;
    let right = write_evidence(&machine, &input_record(&text))?;
    let right = right.to_string_lossy();
    for (delivery, reason) in [
        (&failed, "failed before it reached the recipient"),
        (&prepared, "is not over"),
    ] {
        let options = ["--delivery", delivery, "--evidence", &right];
        let reason = format!("delivery {delivery} {reason}");
        assert_refused(&machine, &options, &reason)?;
    }

    let options = ["--delivery", &unproved, "--evidence", &right];
    write_evidence(&machine, &input_record(&format!("{text}.")))?;
    assert_refused(&machine, &options, "the evidence does not prove receipt\n")?;
    // The file has no blocks on the disk.
    File::create(&*right)?.set_len(1 << 32)?;
    assert_refused(&machine, &options, "the evidence cannot be read: ")?;
    fs::remove_file(&*right)?;
    assert_refused(&machine, &options, "the evidence cannot be read: ")?;

    write_evidence(&machine, &input_record(&text))?;
    fs::remove_file(
        machine
            .mailbox(BUILDER)
            .join(format!("pending/{}.json", ids[0])),
    )?;
    let reason = "the text of the delivery cannot be made again: ";
    assert_refused(&machine, &options, reason)
}

#[test]
fn a_retry_starts_the_messages_of_a_failed_delivery_one_time() -> io::Result<()> {
    let requests: [_; 4] = waiting();
    let ids = requests.each_ref().map(Request::id);
    let machine = machine_with(&requests)?;
    let failed = claim(&machine, 0, |id| claim_record(id, &ids[0], &rejected(None)))?;
    let end = uncertain(&json!({ "kind": "no_stop" }));
    let unproved = claim(&machine, 1, |id| claim_record(id, &ids[1], &end))?;
    let damaged = claim(&machine, 2, |_| "{".to_owned())?;
    let later = time(SystemTime::now());
    let due = claim(&machine, 3, |id| {
        claim_record(id, &ids[3], &rejected(Some(&later)))
    })?;
    change(&machine, SCHEDULE, |schedule| {
        schedule["notices"] = json!([{
            "condition": { "kind": "failed", "delivery": failed },
            "since": PAST,
            "state": "sent",
        }]);
    })?;

    let retry = |delivery| ["--delivery", delivery, "--action", "retry"];
    let can_arrive = "the recipient can have the messages of delivery";
    let unknown = Request::new("").id();
    for (delivery, reason) in [
        (&unproved, format!("{can_arrive} {unproved}")),
        (&damaged, format!("{can_arrive} {damaged}")),
        (&due, format!("delivery {due} is not over")),
        (&unknown, format!("the mailbox has no delivery {unknown}\n")),
    ] {
        assert_refused(&machine, &retry(delivery), &reason)?;
    }

    let timers = || io::Result::Ok(machine.calls(SYSTEMD_RUN)?.lines().count());
    let before = timers()?;
    let output = review_with(&machine, &retry(&failed))?;
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("restarted {failed}: messages {}\n", ids[0])
    );
    assert_eq!(timers()?, before + 1);
    assert_eq!(machine.pending(BUILDER)?.len(), 4);
    let reason = format!("the mailbox has no delivery {failed}\n");
    assert_refused(&machine, &retry(&failed), &reason)
}

#[test]
fn a_change_that_stopped_before_its_schedule_gets_a_pass() -> io::Result<()> {
    let requests: [_; 2] = waiting();
    let ids = requests.each_ref().map(Request::id);
    let machine = machine_with(&requests)?;
    let failed = claim(&machine, 0, |id| claim_record(id, &ids[0], &rejected(None)))?;
    let end = uncertain(&json!({ "kind": "no_stop" }));
    let unproved = claim(&machine, 1, |id| claim_record(id, &ids[1], &end))?;
    change(&machine, INDEX, |index| index["version"] = json!(100))?;

    let evidence = write_evidence(&machine, &input_record("text"))?;
    let evidence = evidence.to_string_lossy();
    let timers = || io::Result::Ok(machine.calls(SYSTEMD_RUN)?.lines().count());
    for options in [
        ["--delivery", &failed, "--action", "retry"],
        ["--delivery", &unproved, "--evidence", &evidence],
    ] {
        let before = timers()?;
        let output = review_with(&machine, &options)?;
        assert_eq!(output.status.code(), Some(3), "{output:?}");
        assert_eq!(output.stdout, b"", "{output:?}");
        assert_eq!(timers()?, before + 1);
    }
    Ok(())
}

#[test]
fn a_delivery_that_a_pass_continues_and_a_direct_message_are_refused() -> io::Result<()> {
    let requests: [_; 3] = waiting();
    let ids = requests.each_ref().map(Request::id);
    let machine = machine_with(&requests)?;
    let mut submitting = uncertain(&Value::Null);
    submitting["state"] = json!("submitting");
    let confirmed = json!({ "state": "confirmed" });
    let submitting = claim(&machine, 0, |id| claim_record(id, &ids[0], &submitting))?;
    let confirmed = claim(&machine, 1, |id| claim_record(id, &ids[1], &confirmed))?;
    let direct = claim(&machine, 2, |id| claim_record(id, &ids[2], &direct()))?;

    let evidence = write_evidence(&machine, &input_record("text"))?;
    let evidence = evidence.to_string_lossy();
    for (delivery, reason) in [
        (&submitting, "is not over"),
        (&confirmed, "is not over"),
        (&direct, "is a direct message"),
    ] {
        let reason = format!("delivery {delivery} {reason}");
        for change in [["--evidence", &evidence], ["--action", "retry"]] {
            let options = [["--delivery", delivery], change].concat();
            assert_refused(&machine, &options, &reason)?;
        }
    }
    Ok(())
}

#[test]
fn the_options_of_a_change_are_checked_together() -> io::Result<()> {
    let machine = machine_with(&[])?;
    let delivery = Request::new("").id();
    for (options, reason) in [
        (
            &["--delivery", &delivery][..],
            "`--delivery` needs `--evidence` or `--action`",
        ),
        (
            &["--delivery", &delivery, "--action", "stop"],
            "`--action` has no action `stop`",
        ),
        (&["--action", "retry"], "`--delivery` is required"),
        (&["--evidence", "a"], "`--delivery` is required"),
        (&["--delivery", "a", "--action", "retry"], "`--delivery`: "),
        (
            &[
                "--delivery",
                &delivery,
                "--evidence",
                "a",
                "--action",
                "retry",
            ],
            "`--evidence`",
        ),
    ] {
        let output = review_with(&machine, options)?;
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert_eq!(output.stdout, b"", "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        let error = format!("cargo-courier review: {reason}");
        assert!(stderr.contains(&error), "{stderr}");
    }
    assert!(!machine.state().exists());
    Ok(())
}
