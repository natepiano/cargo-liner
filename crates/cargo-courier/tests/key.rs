//! A program can identify a delivery across conversations and archive dates.

mod support;

use std::fs;
use std::io;
use std::path::Path;
use std::process::Command;
use std::process::Output;
use std::sync::Barrier;
use std::thread;

use serde_json::Value;
use serde_json::json;
use support::machine::INBOX;
use support::machine::Machine;

const QUERY: [&str; 6] = ["--key", "batch", "--program", "check", "--to", "reader"];
const UNKNOWN: &str = "UNKNOWN: no message with this key";
const OLD: &str = "01900000-0000-7000-8000-000000000001";
const MARK: &str = "90cde3e33360139b";

fn send(machine: &Machine, key: &str) -> Command {
    let mut command = machine.send("reader", "report");
    command.args(["--program", "check", "--key", key]);
    command
}

fn status(machine: &Machine, options: &[&str], code: i32) -> io::Result<String> {
    let before = machine.snapshot()?;
    let output = machine.command(&["status"]).args(options).output()?;
    assert_eq!(machine.snapshot()?, before);
    assert_eq!(output.status.code(), Some(code), "{options:?}: {output:?}");
    assert_eq!(output.stderr, [] as [u8; 0]);
    Ok(String::from_utf8_lossy(&output.stdout)
        .trim_end()
        .to_owned())
}

fn held(output: &Output, id: &str) {
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(output.stderr, [] as [u8; 0]);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("HELD: {id} for reader has the same key\n")
    );
}

#[test]
fn a_program_key_survives_read_and_changes_of_conversation() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    let id = support::saved(
        &machine
            .send("reader", "report")
            .args(["--program=bin/Check.sh", "--key=batch", "--urgent"])
            .output()?,
    )?;
    let paths = support::entries(&machine.mailbox(INBOX).join("new"))?;
    assert_eq!(paths.len(), 1);
    assert!(
        paths[0]
            .to_string_lossy()
            .ends_with(&format!("-urgent-{id}-{MARK}"))
    );
    let message: Value = serde_json::from_slice(&fs::read(&paths[0])?)?;
    assert_eq!(message["key"], "batch");
    for state in ["WAITS", "READ"] {
        if state == "READ" {
            let read = machine.command(&["read"]).output()?;
            assert!(read.status.success(), "{read:?}");
            assert!(String::from_utf8_lossy(&read.stdout).contains(&id));
        }
        let before = machine.snapshot()?;
        let by_id = machine.command(&["status", &id]).output()?;
        assert!(by_id.status.success(), "{by_id:?}");
        let line = String::from_utf8_lossy(&by_id.stdout);
        assert!(line.starts_with(&format!("{state}: {id},")));
        assert_eq!(status(&machine, &QUERY, 0)?, line.trim_end());
        let repeat = machine
            .program(Path::new(env!("CARGO_BIN_EXE_cargo-courier")))
            .args([
                "send",
                "--to",
                "reader",
                "--program=tools/check.py",
                "--key=batch",
            ])
            .stdin(support::body_pipe(b"changed")?)
            .output()?;
        held(&repeat, &id);
        held(
            &send(&machine, "batch")
                .args(["--repeat-minutes", "1440.5"])
                .output()?,
            &id,
        );
        assert_eq!(machine.snapshot()?, before);
    }
    let program = |value: &str| {
        machine
            .send("reader", "report")
            .args(["--program", value, "--key", "batch"])
            .output()
    };
    let writer = support::saved(&program("bin/Writer.py")?)?;
    held(&program("tools/writer.sh")?, &writer);
    let mut query = QUERY;
    query[3] = "lib/WRITER/__main__.py";
    assert!(status(&machine, &query, 0)?.starts_with(&format!("WAITS: {writer}, due ")));
    query[3] = "writer-program";
    assert!(status(&machine, &query, 0)?.starts_with(&format!("WAITS: {writer}, due ")));
    support::saved(&send(&machine, "another").output()?)?;
    for (recipient, program) in [("reader", "other"), ("monitor", "check")] {
        support::saved(
            &machine
                .send(recipient, "report")
                .args(["--program", program, "--key", "batch"])
                .output()?,
        )?;
    }
    Ok(())
}

#[test]
fn during_pause_keeps_key_checks_and_skips_the_urgent_repeat_guard() -> io::Result<()> {
    let machine = Machine::new(&[("urgent_messages=8", "urgent_messages=10")])?;
    let path = machine.0.path().join("staff.json");
    let mut staff: Value = serde_json::from_slice(&fs::read(&path)?)?;
    staff["rows"][1]["paused"] = json!({});
    fs::write(&path, staff.to_string())?;

    let keyed = || send(&machine, "batch").arg("--during-pause").output();
    let id = support::saved(&keyed()?)?;
    let before = machine.snapshot()?;
    held(&keyed()?, &id);
    assert_eq!(machine.snapshot()?, before);

    for flags in [&["--program=check"][..], &[]] {
        for _ in 0..3 {
            support::saved(
                &machine
                    .send("reader", "another report")
                    .args(flags)
                    .arg("--during-pause")
                    .output()?,
            )?;
        }
    }
    let urgent = || machine.send("reader", "pause update");
    for _ in 0..2 {
        support::saved(&urgent().arg("--during-pause").output()?)?;
    }
    staff["rows"][1]["paused"] = Value::Null;
    fs::write(path, staff.to_string())?;
    let before = machine.snapshot()?;
    let third = urgent().arg("--urgent").output()?;
    assert_eq!(third.status.code(), Some(3), "{third:?}");
    assert!(third.stdout.starts_with(b"HELD: "), "{third:?}");
    assert_eq!(machine.snapshot()?, before);
    Ok(())
}

#[test]
fn a_key_precedes_capacity_and_human_override() -> io::Result<()> {
    let machine = Machine::new(&[("urgent_messages=8", "urgent_messages=1")])?;
    let id = support::saved(&send(&machine, "batch").arg("--urgent").output()?)?;
    fs::write(machine.mailbox(INBOX).join("full-notice-urgent"), "prior")?;
    let before = machine.snapshot()?;
    held(
        &send(&machine, "batch")
            .args(["--urgent", "--human"])
            .output()?,
        &id,
    );
    assert_eq!(machine.snapshot()?, before);
    Ok(())
}

#[test]
fn only_one_simultaneous_sender_saves_the_key() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    let start = Barrier::new(2);
    let deliver = || {
        let mut command = send(&machine, "batch");
        start.wait();
        command.output()
    };
    let (left, right) = thread::scope(|scope| {
        let job = scope.spawn(deliver);
        (deliver(), job.join())
    });
    let left = left?;
    let right = right.map_err(|_| io::Error::other("sender stopped"))??;
    let (saved, repeat) = if left.stdout.starts_with(b"SAVED: ") {
        (left, right)
    } else {
        (right, left)
    };
    held(&repeat, &support::saved(&saved)?);
    assert_eq!(
        support::entries(&machine.mailbox(INBOX).join("new"))?.len(),
        1
    );
    Ok(())
}

fn old_message() -> Value {
    json!({
        "id": OLD, "from": {"name": "check", "identity": {
            "kind": "unavailable", "reason": "service_notice"
        }},
        "to": "reader", "recipient": INBOX, "sent_at": "2024-06-10T00:00:00.000000Z",
        "priority": "urgent", "body": "report"
    })
}

#[test]
fn the_window_uses_the_id_in_both_mailbox_folders() -> io::Result<()> {
    for folder in ["new", "read/2024-06-10"] {
        let machine = Machine::new(&[])?;
        let path = machine.mailbox(INBOX).join(folder);
        fs::create_dir_all(&path)?;
        let mut old = old_message();
        old["key"] = json!("batch");
        old["sent_at"] = json!(format!("{:.6}", jiff::Timestamp::now()));
        let later_due = jiff::Timestamp::now().as_millisecond() + 86_400_000;
        fs::write(
            path.join(format!("{later_due}-urgent-{OLD}-{MARK}")),
            serde_json::to_vec(&old)?,
        )?;
        held(&send(&machine, "batch").output()?, OLD);
        let urgent = |key: &str| send(&machine, key).arg("--urgent").output();
        for key in ["one", "two", "three"] {
            support::saved(&urgent(key)?)?;
        }
        let recent = support::saved(
            &send(&machine, "batch")
                .args(["--urgent", "--repeat-minutes=0.001"])
                .output()?,
        )?;
        held(&urgent("batch")?, OLD);
        assert!(status(&machine, &QUERY, 0)?.starts_with(&format!("WAITS: {recent}, due ")));
        let bounded = || {
            send(&machine, "batch")
                .arg("--repeat-minutes=1440")
                .output()
        };
        held(&bounded()?, &recent);
        if folder.starts_with("read/") {
            let new = machine.mailbox(INBOX).join("new");
            for file in support::entries(&new)? {
                let name = file
                    .file_name()
                    .ok_or_else(|| io::Error::other("missing name"))?;
                fs::rename(&file, path.join(name))?;
            }
            assert_eq!(
                status(&machine, &QUERY, 0)?,
                format!("READ: {recent}, 2024-06-10")
            );
            support::saved(&bounded()?)?;
        }
    }
    Ok(())
}

#[test]
fn a_future_id_holds_only_within_the_window() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    let new = machine.mailbox(INBOX).join("new");
    fs::create_dir_all(&new)?;
    let seconds = jiff::Timestamp::now().as_second().unsigned_abs() + 6 * 3600;
    let time = uuid::Timestamp::from_unix_time(seconds, 0, 0, 0);
    let id = uuid::Uuid::new_v7(time).to_string();
    let mut record = old_message();
    record["id"] = json!(id);
    record["key"] = json!("batch");
    fs::write(
        new.join(format!("1-urgent-{id}-{MARK}")),
        serde_json::to_vec(&record)?,
    )?;
    let repeat = |minutes: &str| {
        send(&machine, "batch")
            .args(["--repeat-minutes", minutes])
            .output()
    };
    held(&repeat("720")?, &id);
    support::saved(&repeat("60")?)?;
    Ok(())
}

#[test]
fn the_archive_search_includes_the_day_before_the_window() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    let id = support::saved(&send(&machine, "batch").arg("--urgent").output()?)?;
    let mailbox = machine.mailbox(INBOX);
    let files = support::entries(&mailbox.join("new"))?;
    let name = files[0]
        .file_name()
        .ok_or_else(|| io::Error::other("missing name"))?;
    // Start the window between noon and 13:00 UTC yesterday.
    let now = jiff::Timestamp::now().to_zoned(jiff::tz::TimeZone::UTC);
    let minutes = (12 + i32::from(now.hour())) * 60;
    let start = now.date().yesterday().map_err(io::Error::other)?;
    let margin = start.yesterday().map_err(io::Error::other)?;
    let folder = mailbox.join("read").join(margin.to_string());
    fs::create_dir_all(&folder)?;
    fs::rename(&files[0], folder.join(name))?;
    let repeat = send(&machine, "batch")
        .args(["--repeat-minutes", &minutes.to_string()])
        .output()?;
    held(&repeat, &id);
    Ok(())
}

#[test]
fn legacy_mail_and_damaged_keys_do_not_hold_a_delivery() -> io::Result<()> {
    for key in ["", "other"] {
        let machine = Machine::new(&[])?;
        let mailbox = machine.mailbox(INBOX);
        let new = mailbox.join("new");
        fs::create_dir_all(&new)?;
        let mut record = old_message();
        let name = if key.is_empty() {
            format!("1-urgent-{OLD}")
        } else {
            record["key"] = json!(key);
            format!("1-urgent-{OLD}-{MARK}")
        };
        fs::write(new.join(&name), serde_json::to_vec(&record)?)?;
        assert_eq!(status(&machine, &QUERY, 2)?, UNKNOWN);
        let id = support::saved(&send(&machine, "batch").arg("--urgent").output()?)?;
        let read = machine.command(&["read"]).output()?;
        assert!(read.status.success(), "{read:?}");
        let text = String::from_utf8_lossy(&read.stdout);
        assert!(text.contains(&id));
        assert_eq!(text.contains(OLD), key.is_empty());
        assert_eq!(
            mailbox.join("damaged").join(name).try_exists()?,
            !key.is_empty()
        );
    }
    Ok(())
}

#[test]
fn invalid_key_options_leave_the_store_unchanged() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    let before = machine.snapshot()?;
    let long = "x".repeat(257);
    for options in [
        &["--key", "batch"][..],
        &["--program", "check", "--repeat-minutes", "1"],
        &["--program", "check", "--key", ""],
        &["--program", "check", "--key", &long],
        &["--program", "check", "--key", "a\u{0085}b"],
        &["--program=check", "--key=batch", "--repeat-minutes=invalid"],
        &["--program=check", "--key=batch", "--repeat-minutes=0.0009"],
    ] {
        let output = machine.send("reader", "draft").args(options).output()?;
        assert_eq!(output.status.code(), Some(2), "{options:?}: {output:?}");
        assert!(output.stdout.starts_with(b"REFUSED: "), "{output:?}");
        assert_eq!(machine.snapshot()?, before);
    }
    support::saved(&send(&machine, &"é".repeat(256)).output()?)?;
    Ok(())
}

#[test]
fn key_status_checks_one_mailbox_without_creating_files() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    assert_eq!(status(&machine, &QUERY, 2)?, UNKNOWN);
    let mailbox = machine.mailbox(INBOX);
    fs::create_dir_all(mailbox.join("new"))?;
    assert_eq!(status(&machine, &QUERY, 2)?, UNKNOWN);
    let id = support::saved(&send(&machine, "batch").output()?)?;
    fs::write(machine.state().join("settings-notice"), "prior")?;
    for (index, value) in [
        (1, "other"),
        (3, "other"),
        (5, "monitor"),
        (5, "staff:s00000000099"),
    ] {
        let mut query = QUERY;
        query[index] = value;
        assert_eq!(status(&machine, &query, 2)?, UNKNOWN);
    }
    let date = "2024-06-10";
    let archive = mailbox.join("read").join(date);
    fs::create_dir_all(&archive)?;
    let files = support::entries(&mailbox.join("new"))?;
    let name = files[0]
        .file_name()
        .ok_or_else(|| io::Error::other("missing name"))?;
    let damaged = mailbox.join("damaged");
    fs::create_dir_all(&damaged)?;
    fs::rename(&files[0], damaged.join(name))?;
    assert_eq!(status(&machine, &QUERY, 2)?, UNKNOWN);
    fs::rename(damaged.join(name), &files[0])?;
    fs::copy(&files[0], archive.join(name))?;
    assert_eq!(status(&machine, &QUERY, 0)?, format!("READ: {id}, {date}"));
    fs::write(
        machine.0.path().join("staff.json"),
        r#"{"schema":2,"rows":[]}"#,
    )?;
    let address = format!("staff:{INBOX}");
    let mut query = QUERY;
    query[5] = &address;
    assert_eq!(status(&machine, &query, 0)?, format!("READ: {id}, {date}"));
    assert!(status(&machine, &QUERY, 2)?.starts_with("REFUSED: "));
    let mark = machine.state().join("settings-notice");
    let by_id = machine.command(&["status", &id]).output()?;
    assert!(by_id.status.success(), "{by_id:?}");
    assert_eq!(fs::metadata(mark)?.len(), 0);
    Ok(())
}

#[test]
fn key_status_requires_all_three_options_and_no_id() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    for options in [
        &["--program", "check", "--to", "reader"][..],
        &["--key", "batch", "--to", "reader"],
        &["--program", "check", "--key", "batch"],
        &[OLD, "--key=batch", "--program=check", "--to=reader"],
        &["--key=batch", "--program=check", "--to=staff:s00000000004"],
        &["--key=a\nb", "--program=check", "--to=reader"],
        &["--key=batch", "--program=bin/User.py", "--to=reader"],
        &["--key=batch", "--program=bad!name", "--to=reader"],
        &[
            "--key=batch",
            "--program=check",
            "--to=reader",
            "--repeat-minutes=1",
        ],
    ] {
        assert!(status(&machine, options, 2)?.starts_with("REFUSED: "));
    }
    Ok(())
}
