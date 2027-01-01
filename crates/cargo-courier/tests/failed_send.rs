//! Program failures preserve the original text for the alert holder.

mod support;

use std::fs;
use std::fs::File;
use std::io;
use std::process::Output;

use serde_json::Value;
use support::machine::INBOX;
use support::machine::Machine;

const HOLDER: &str = "s00000000005";

fn notices(machine: &Machine) -> io::Result<Vec<Value>> {
    support::entries(&machine.mailbox(HOLDER).join("new"))?
        .into_iter()
        .map(|path| Ok(serde_json::from_slice(&fs::read(path)?)?))
        .collect()
}

fn failure(output: &Output, code: i32) -> io::Result<(String, String)> {
    assert_eq!(output.status.code(), Some(code), "{output:?}");
    assert_eq!(output.stderr, [] as [u8; 0]);
    let word = if code == 1 { "FAILED: " } else { "REFUSED: " };
    let line = String::from_utf8_lossy(&output.stdout);
    let (reason, id) = line
        .trim_end()
        .strip_prefix(word)
        .and_then(|detail| detail.rsplit_once(". The text is in the mail of monitor: "))
        .ok_or_else(|| io::Error::other(line.to_string()))?;
    Ok((reason.to_owned(), id.to_owned()))
}

fn failure_machine(case: &str, to: &str) -> io::Result<Machine> {
    let limit = if case == "urgent full" {
        ("urgent_messages=8", "urgent_messages=1")
    } else {
        ("routine_messages=16", "routine_messages=1")
    };
    let machine = Machine::new(&[limit])?;
    let mailbox = machine.mailbox(INBOX);
    match case {
        "unknown" => {
            let path = machine.0.path().join("staff.json");
            let mut staff: Value = serde_json::from_slice(&fs::read(&path)?)?;
            staff["rows"][5]["paused"] = Value::Bool(true);
            fs::write(path, staff.to_string())?;
        },
        "full" | "paused full" | "urgent full" => {
            if case != "full" {
                let path = machine.0.path().join("staff.json");
                let mut staff: Value = serde_json::from_slice(&fs::read(&path)?)?;
                staff["rows"][1]["paused"] = Value::Bool(true);
                fs::write(path, staff.to_string())?;
            }
            if case == "urgent full" {
                support::saved(&machine.send(to, "first").arg("--during-pause").output()?)?;
            } else {
                support::saved(&machine.send(to, "first").output()?)?;
                fs::write(mailbox.join("full-notice-routine"), "pending")?;
            }
        },
        "save" => {
            fs::create_dir_all(&mailbox)?;
            fs::write(mailbox.join("tmp"), "blocked")?;
        },
        "settings" => fs::write(
            machine.0.path().join("conf/user_zone.conf"),
            "zone=Invalid/Zone\n",
        )?,
        _ => {},
    }
    Ok(machine)
}

fn check_delay(machine: &Machine, id: &str, notice: &Value, priority: &str) -> io::Result<()> {
    let paths = support::entries(&machine.mailbox(HOLDER).join("new"))?;
    let path = paths
        .iter()
        .find(|path| path.to_string_lossy().contains(id))
        .ok_or_else(|| io::Error::other("missing notice file"))?;
    let due = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.split_once('-'))
        .ok_or_else(|| io::Error::other("missing due time"))?
        .0;
    let sent: jiff::Timestamp = notice["sent_at"]
        .as_str()
        .ok_or_else(|| io::Error::other("missing send time"))?
        .parse()
        .map_err(io::Error::other)?;
    let delay = if priority == "routine" { 900_000 } else { 0 };
    assert_eq!(due, (sent.as_millisecond() + delay).to_string());
    Ok(())
}

const FAILURES: [(&str, &str, &str, &str, i32, &str); 10] = [
    (
        "unknown",
        "missing",
        "Fault: stop",
        "urgent",
        2,
        "unknown address missing",
    ),
    (
        "ambiguous",
        "shared",
        "one\ntwo",
        "routine",
        2,
        "ambiguous address shared: writer (staff:s00000000001), reader (staff:s00000000002)",
    ),
    (
        "remote",
        "away",
        "report",
        "routine",
        2,
        "away is on remote, not on this machine. Use send.py",
    ),
    (
        "empty",
        "reader",
        "   ",
        "routine",
        2,
        "the message is empty",
    ),
    (
        "holder",
        "monitor",
        "   ",
        "routine",
        2,
        "the message is empty",
    ),
    (
        "full",
        "reader",
        "report",
        "routine",
        2,
        "the routine mailbox for reader (s00000000002) is full (1 messages)",
    ),
    (
        "paused full",
        "reader",
        "URGENT: report",
        "urgent",
        2,
        "the routine mailbox for reader (s00000000002) is full (1 messages)",
    ),
    (
        "urgent full",
        "reader",
        "report",
        "routine",
        2,
        "the urgent mailbox for reader (s00000000002) is full (1 messages)",
    ),
    (
        "save",
        "reader",
        "URGENT: report",
        "urgent",
        1,
        "cannot create {tmp}: {error}",
    ),
    (
        "settings",
        "reader",
        "report",
        "routine",
        2,
        "user_zone.conf: zone: no folder has the file of the zone `Invalid/Zone`",
    ),
];

#[test]
fn the_holder_gets_the_reason_and_text_of_each_failure() -> io::Result<()> {
    for (case, to, text, priority, code, expected) in FAILURES {
        let machine = failure_machine(case, to)?;
        let mut command = machine.send(to, text);
        if case == "urgent full" {
            command.arg("--during-pause");
        }
        let output = command.args(["--program=check", "--key=batch"]).output()?;
        let (reason, id) = failure(&output, code)?;
        let expected = expected
            .replace(
                "{tmp}",
                &machine.mailbox(INBOX).join("tmp").to_string_lossy(),
            )
            .replace(
                "{error}",
                &io::Error::from(rustix::io::Errno::EXIST).to_string(),
            );
        assert_eq!(reason, expected, "{case}");
        let mail = notices(&machine)?;
        assert_eq!(mail.len(), if case == "settings" { 2 } else { 1 }, "{case}");
        let notice = mail
            .iter()
            .find(|item| item["id"] == id)
            .ok_or_else(|| io::Error::other("missing failure notice"))?;
        assert_eq!(
            notice["body"],
            format!("Not delivered to {to}: {reason}\n\n{text}")
        );
        assert_eq!(
            notice["from"]["name"],
            format!("cargo-courier, started by check for {to}, started by writer")
        );
        assert_eq!(notice["recipient"], HOLDER);
        assert_eq!(notice["priority"], priority);
        assert_eq!(notice["key"], "batch");
        check_delay(&machine, &id, notice, priority)?;
    }
    Ok(())
}

#[test]
fn the_notice_key_includes_the_program_and_excludes_the_conversation() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    let send = |program: &str| {
        let mut command = machine.send("missing", "report");
        command.args(["--program", program, "--key=batch", "--repeat-minutes=1440"]);
        command
    };
    let (_, first) = failure(&send("check").output()?, 2)?;
    let before = machine.snapshot()?;
    let (_, repeat) = failure(&send("check").env_remove("CODEX_THREAD_ID").output()?, 2)?;
    assert_eq!(first, repeat);
    assert_eq!(machine.snapshot()?, before);
    let (_, other) = failure(&send("other").output()?, 2)?;
    assert_ne!(first, other);
    let paths = support::entries(&machine.mailbox(HOLDER).join("new"))?;
    assert_eq!(paths.len(), 2);
    let mark = |index: usize| {
        paths[index]
            .to_string_lossy()
            .rsplit('-')
            .next()
            .unwrap_or_default()
            .to_owned()
    };
    assert_ne!(mark(0), mark(1));
    for _ in 0..2 {
        failure(
            &machine
                .send("missing", "report")
                .arg("--program=check")
                .output()?,
            2,
        )?;
    }
    assert_eq!(notices(&machine)?.len(), 4);
    let old = "01900000-0000-7000-8000-000000000001";
    let path = paths
        .iter()
        .find(|path| path.to_string_lossy().contains(&first))
        .ok_or_else(|| io::Error::other("missing first notice"))?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| io::Error::other("missing notice name"))?;
    fs::write(path, fs::read_to_string(path)?.replace(&first, old))?;
    fs::rename(path, path.with_file_name(name.replace(&first, old)))?;
    let (_, next) = failure(&send("check").output()?, 2)?;
    assert_ne!(next, old);
    assert_eq!(notices(&machine)?.len(), 5);
    Ok(())
}

#[test]
fn one_key_gives_one_failure_notice_per_address() -> io::Result<()> {
    let long = "a".repeat(201);
    let left_long = format!("{long}a");
    let right_long = format!("{long}b");
    for (left, right, fill) in [
        ("reader", "receiver", true),
        (left_long.as_str(), right_long.as_str(), false),
        ("missing, started by one", "missing, started by two", false),
        ("missing\none", "missing\ntwo", false),
    ] {
        let machine = Machine::new(&[("routine_messages=16", "routine_messages=2")])?;
        if fill {
            for to in [left, right] {
                for text in ["first", "second"] {
                    support::saved(&machine.send(to, text).output()?)?;
                }
            }
        }
        let send = |to: &str| {
            let output = machine
                .send(to, "report")
                .args(["--program=check", "--key=batch", "--repeat-minutes=1440"])
                .output()?;
            failure(&output, 2).map(|(_, id)| id)
        };
        let first = send(left)?;
        let second = send(right)?;
        assert_ne!(first, second);
        let mail = notices(&machine)?;
        assert_eq!(mail.len(), 2);
        if !fill {
            for notice in &mail {
                let name = notice["from"]["name"]
                    .as_str()
                    .ok_or_else(|| io::Error::other("missing sender name"))?;
                assert!(name.contains(" for: "), "{name}");
                assert!(!name.contains(left) && !name.contains(right), "{name}");
            }
        }
        let before = machine.snapshot()?;
        assert_eq!(send(left)?, first);
        assert_eq!(send(right)?, second);
        assert_eq!(machine.snapshot()?, before);
    }
    Ok(())
}

#[test]
fn the_notice_cuts_standard_input_at_a_character_boundary() -> io::Result<()> {
    for (input, expected, priority) in [
        ("abcédef".as_bytes(), "abc", "routine"),
        (b"a\xffbcde", "a\u{fffd}bc", "routine"),
        (b"BLOCKED: check", "BLOC", "urgent"),
        (b"URGENT: check", "URGE", "urgent"),
    ] {
        let machine = Machine::new(&[
            ("body_bytes=4096", "body_bytes=4"),
            ("routine_bytes=131072", "routine_bytes=2048"),
            ("urgent_bytes=65536", "urgent_bytes=2048"),
        ])?;
        let mut bytes = input.to_vec();
        bytes.resize(2049, b'x');
        let output = machine
            .command(&["send", "--to", "reader", "--program=check"])
            .stdin(support::body_pipe(&bytes)?)
            .output()?;
        let (reason, _) = failure(&output, 2)?;
        assert_eq!(reason, "the message has more than 2048 bytes");
        let mail = notices(&machine)?;
        assert_eq!(mail.len(), 1);
        assert_eq!(mail[0]["priority"], priority);
        let body = mail[0]["body"]
            .as_str()
            .ok_or_else(|| io::Error::other("missing body"))?;
        let note = body
            .strip_prefix(&format!(
                "Not delivered to reader: {reason}\n\n{expected}\n"
            ))
            .ok_or_else(|| io::Error::other(body.to_owned()))?;
        assert!(note.contains("4 bytes"), "{note}");
    }

    let machine = Machine::new(&[])?;
    let output = machine
        .command(&["send", "--to", "reader", "--program=check"])
        .stdin(support::body_pipe(b"a\xffb\r\n")?)
        .output()?;
    let (reason, _) = failure(&output, 2)?;
    assert_eq!(reason, "the message is not UTF-8 text");
    assert_eq!(
        notices(&machine)?[0]["body"],
        format!("Not delivered to reader: {reason}\n\na\u{fffd}b\r\n")
    );

    let machine = Machine::new(&[("body_bytes=4096", "body_bytes=16384")])?;
    let text = "é".repeat(8192);
    let (_, id) = failure(
        &machine
            .send("missing", &text)
            .args(["--program=check", "--key=batch", "--urgent"])
            .output()?,
        2,
    )?;
    let read = machine
        .command(&["read"])
        .env(
            "CLAUDE_CODE_SESSION_ID",
            "00000000-0000-4000-8000-000000000005",
        )
        .output()?;
    assert!(read.status.success(), "{read:?}");
    let printed = String::from_utf8_lossy(&read.stdout);
    assert!(printed.contains(&text), "missing full text");
    assert!(printed.contains(&id), "missing notice ID");

    let broken = Machine::new(&[("zone=UTC", "zone=Invalid/Zone")])?;
    let prefix = "x".repeat(16_383);
    let long = broken.0.path().join("input");
    fs::write(&long, format!("{prefix}é{}", "x".repeat(245_760)))?;
    let send = || {
        broken
            .command(&["send", "--to", "reader", "--program=check", "--key=batch"])
            .stdin(File::open(&long)?)
            .output()
    };
    let (_, first) = failure(&send()?, 2)?;
    let (_, second) = failure(&send()?, 2)?;
    assert_eq!(first, second);
    let mail = notices(&broken)?;
    assert_eq!(mail.len(), 2);
    let notice = mail
        .iter()
        .find(|entry| entry["id"] == first)
        .ok_or_else(|| io::Error::other("missing failure notice"))?;
    let report = notice["body"]
        .as_str()
        .ok_or_else(|| io::Error::other("missing body"))?;
    assert!(report.contains(&format!("\n\n{prefix}\n")));
    assert!(report.contains("16384 bytes"));
    Ok(())
}

#[test]
fn agents_and_invalid_options_do_not_send_failure_notices() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    let before = machine.snapshot()?;
    for output in [
        machine.send("missing", "report").output()?,
        machine
            .send("reader", "report")
            .args(["--program=check", "--key="])
            .output()?,
        machine.command(&["send", "--program=check"]).output()?,
    ] {
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert_eq!(machine.snapshot()?, before);
    }
    Ok(())
}
