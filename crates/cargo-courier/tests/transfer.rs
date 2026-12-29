//! The list of a stopped mailbox and the messages it can take after a start.

#[path = "support/folder.rs"]
mod folder;
#[path = "support/machine.rs"]
mod machine;
#[path = "support/recorded_machine.rs"]
mod recorded_machine;
#[path = "support/recorders.rs"]
mod recorders;
#[path = "support/short_folder.rs"]
mod short_folder;
#[path = "support/temporary_machine.rs"]
mod temporary_machine;
#[path = "support/tree.rs"]
mod tree;

use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::Output;

use machine::BUILDER;
use machine::Machine;
use machine::SYSTEMD_RUN;
use serde_json::Value;
use serde_json::json;
use temporary_machine::TemporaryMachine;
use uuid::Uuid;

fn machine() -> io::Result<TemporaryMachine> {
    recorded_machine::new(env!("CARGO_BIN_EXE_cargo-courier"), "")
}

fn send(machine: &Machine, id: &str, body: &str) -> io::Result<Output> {
    machine.run(
        &[
            "send", "--from", "planner", "--to", "builder", "--text", body, "--id", id,
        ],
        b"",
    )
}

fn keep(machine: &Machine, body: &str) -> io::Result<String> {
    let id = Uuid::now_v7().to_string();
    let output = send(machine, &id, body)?;
    assert!(output.status.success(), "{output:?}");
    assert!(output.stdout.starts_with(b"KEPT:"), "{output:?}");
    Ok(id)
}

fn assert_refused(output: &Output) {
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(output.stdout.starts_with(b"REFUSED:"), "{output:?}");
}

fn stop(machine: &Machine) -> io::Result<Vec<u8>> {
    let output = machine.run(&["move", "stop", "--mailbox", BUILDER], b"")?;
    assert!(output.status.success(), "{output:?}");
    Ok(output.stdout)
}

fn start(machine: &Machine, moved: usize) -> io::Result<()> {
    let output = machine.run(&["move", "start", "--mailbox", BUILDER], b"")?;
    assert!(output.status.success(), "{output:?}");
    let expected = match moved {
        0 => "taking mail\n".to_owned(),
        1 => "taking mail\n1 waiting message is in moved/. This service does not deliver it.\n"
            .to_owned(),
        _ => format!(
            "taking mail\n{moved} waiting messages are in moved/. This service does not deliver them.\n"
        ),
    };
    assert_eq!(output.stdout, expected.as_bytes());
    Ok(())
}

fn header(waiting: usize, uncertain: usize, failed: usize) -> Value {
    json!({
        "form": 1, "mailbox": BUILDER, "generation": 2,
        "waiting": waiting, "uncertain": uncertain, "failed": failed,
    })
}

#[test]
fn a_second_stop_gives_the_same_list_and_changes_no_file() -> io::Result<()> {
    let machine = machine()?;
    let folder = machine.mailbox(BUILDER);
    let pending = folder.join("pending");
    let message = |id: &str| pending.join(format!("{id}.json"));
    let lost = keep(&machine, "lost")?;
    let claimed = keep(&machine, "in doubt")?;
    let first = keep(&machine, "first")?;
    let second = keep(&machine, "second")?;
    let read =
        |id: &str| -> io::Result<Value> { Ok(serde_json::from_slice(&fs::read(message(id))?)?) };
    let sender = read(&claimed)?["from"].take();
    assert!(sender.is_object());
    fs::write(message(&lost), b"{")?;
    let path = folder.join("index.json");
    let mut index: Value = serde_json::from_slice(&fs::read(&path)?)?;
    assert_eq!(index["entries"][0]["id"], lost);
    assert_eq!(index["entries"][1]["id"], claimed);
    let delivery = Uuid::now_v7();
    index["entries"][1]["state"] = json!("claimed");
    index["entries"][1]["delivery"] = json!(delivery);
    fs::write(&path, index.to_string())?;
    fs::write(folder.join(format!("delivery/{delivery}.json")), b"{")?;

    let summary = |kind: &str, entry: &Value, from: Value| {
        json!({
            "kind": kind, "id": entry["id"], "from": from, "sender_key": entry["sender"],
            "priority": "routine", "sent_at": entry["sent_at"],
        })
    };
    let expected = [
        header(2, 1, 1),
        json!({ "kind": "waiting", "message": read(&first)? }),
        json!({ "kind": "waiting", "message": read(&second)? }),
        summary("uncertain", &index["entries"][1], sender),
        summary("failed", &index["entries"][0], Value::Null),
    ];
    // An existing mailbox must still stop after its recipient leaves.
    fs::write(machine.staff_file(), r#"{"schema":2,"rows":[]}"#)?;
    let bytes = stop(&machine)?;
    let lines = std::str::from_utf8(&bytes).map_err(io::Error::other)?;
    let actual = lines
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(actual, expected);
    let before = tree::below(&folder)?;
    assert_eq!(stop(&machine)?, bytes);
    assert_eq!(tree::below(&folder)?, before);
    let review = ["review", "--mailbox", BUILDER];
    let review_output = machine.run(&review, b"")?;
    assert!(review_output.status.success(), "{review_output:?}");
    let timers = machine.calls(SYSTEMD_RUN)?;
    for missing in [false, true] {
        let mut command = machine.command(&[
            "review",
            "--mailbox",
            BUILDER,
            "--delivery",
            &delivery.to_string(),
            "--action",
            "retry",
        ]);
        if missing {
            command.env("PATH", machine.runtime());
        }
        let retry = command.output()?;
        assert_refused(&retry);
        assert_eq!(retry.stdout, b"REFUSED: the mailbox is stopped\n");
        assert_eq!(machine.calls(SYSTEMD_RUN)?, timers);
        assert_eq!(tree::below(&folder)?, before);
    }
    Ok(())
}

#[test]
fn a_stop_before_the_first_message_refuses_new_mail() -> io::Result<()> {
    let machine = machine()?;
    let list: Value = serde_json::from_slice(&stop(&machine)?)?;
    assert_eq!(list, header(0, 0, 0));
    let timers = machine.calls(SYSTEMD_RUN)?;
    assert_refused(&send(&machine, &Uuid::now_v7().to_string(), "new")?);
    assert_eq!(machine.pending(BUILDER)?, Vec::<PathBuf>::new());
    assert_eq!(machine.calls(SYSTEMD_RUN)?, timers);
    Ok(())
}

#[test]
fn a_stop_makes_no_mailbox_for_an_invalid_or_unknown_name() -> io::Result<()> {
    let machine = machine()?;
    for name in ["builder", "staff-s00000000099"] {
        assert_refused(&machine.run(&["move", "stop", "--mailbox", name], b"")?);
        assert!(!machine.mailbox(name).try_exists()?);
    }
    Ok(())
}

#[test]
fn a_second_start_reports_the_text_it_finishes_moving() -> io::Result<()> {
    let machine = machine()?;
    let name = format!("{}.json", keep(&machine, "waiting")?);
    stop(&machine)?;
    start(&machine, 1)?;
    let folder = machine.mailbox(BUILDER);
    let pending = folder.join("pending").join(&name);
    fs::hard_link(folder.join("moved").join(name), &pending)?;
    start(&machine, 1)?;
    assert!(!pending.try_exists()?);
    start(&machine, 0)
}

#[test]
fn a_start_changes_nothing_before_a_stop() -> io::Result<()> {
    let machine = machine()?;
    let folder = machine.mailbox(BUILDER);
    start(&machine, 0)?;
    assert!(!folder.try_exists()?);
    keep(&machine, "waiting")?;
    let before = tree::below(&folder)?;
    start(&machine, 0)?;
    assert_eq!(tree::below(&folder)?, before);
    Ok(())
}

#[test]
fn a_repeat_gets_the_stored_result_until_the_message_moves() -> io::Result<()> {
    let machine = machine()?;
    // The sender and builder must use the same family for direct mail.
    let file = machine.staff_file();
    let mut staff: Value = serde_json::from_slice(&fs::read(&file)?)?;
    assert_eq!(staff["rows"][0]["name"], "builder");
    staff["rows"][0]["family"] = json!("codex");
    fs::write(file, staff.to_string())?;
    let id = keep(&machine, "first")?;
    let name = format!("{id}.json");
    let folder = machine.mailbox(BUILDER);
    let original = fs::read(folder.join("pending").join(&name))?;
    stop(&machine)?;
    let repeat = send(&machine, &id, "first")?;
    assert!(repeat.status.success(), "{repeat:?}");
    assert!(repeat.stdout.starts_with(b"KEPT:"), "{repeat:?}");
    start(&machine, 1)?;
    let stored = send(&machine, &id, "first")?;
    assert_refused(&stored);
    let direct = machine
        .command(&[
            "send", "--to", "builder", "--urgent", "--text", "first", "--id", &id,
        ])
        .env("CODEX_THREAD_ID", "00000000-0000-4000-8000-000000000009")
        .output()?;
    assert_refused(&direct);
    assert_eq!(direct.stdout, stored.stdout);
    assert_eq!(fs::read(folder.join("moved").join(name))?, original);
    assert_eq!(machine.pending(BUILDER)?, Vec::<PathBuf>::new());
    keep(&machine, "new")?;
    keep(&machine, "another")?;
    stop(&machine)?;
    start(&machine, 2)?;
    start(&machine, 0)?;
    Ok(())
}
