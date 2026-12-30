//! Program mail keeps long text in a private file.

mod support;

use std::fs;
use std::fs::File;
use std::io;
#[cfg(target_os = "linux")]
use std::os::unix::fs as unix_fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Output;

use serde_json::Value;
use support::machine::INBOX;
use support::machine::Machine;

const HOLDER: &str = "s00000000005";
const PROGRAM: &str = "--program=check";

fn only_mail(folder: &Path) -> io::Result<Value> {
    let files = support::entries(&folder.join("new"))?;
    assert_eq!(files.len(), 1);
    Ok(serde_json::from_slice(&fs::read(&files[0])?)?)
}

fn refused(output: &Output) {
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(output.stdout.starts_with(b"REFUSED:"), "{output:?}");
}

#[test]
fn only_a_program_can_exceed_the_body_limit() -> io::Result<()> {
    let machine = Machine::new(&[("body_bytes=4096", "body_bytes=4")])?;
    let inbox = machine.mailbox(INBOX);
    let before = machine.snapshot()?;
    refused(&machine.send("reader", "abcde").output()?);
    assert_eq!(machine.snapshot()?, before);
    support::saved(
        &machine
            .command(&["send", "--to", "reader", PROGRAM])
            .stdin(support::body_pipe("éab".as_bytes())?)
            .output()?,
    )?;
    assert_eq!(only_mail(&inbox)?["body"], "éab");
    assert!(!inbox.join("text").try_exists()?, "unexpected text file");

    let machine = Machine::new(&[("body_bytes=4096", "body_bytes=4")])?;
    let inbox = machine.mailbox(INBOX);
    let text = "é\nZ\n";
    let output = machine
        .send("reader", text)
        .args([PROGRAM, "--urgent"])
        .output()?;
    let id = support::saved(&output)?;
    let folder = inbox.join("text");
    let file = folder.join(format!("{id}.txt"));
    assert_eq!(fs::metadata(&folder)?.permissions().mode() & 0o777, 0o700);
    assert_eq!(fs::metadata(&file)?.permissions().mode() & 0o777, 0o600);
    let line = format!("The full text has 5 bytes: {}", file.display());
    assert_eq!(only_mail(&inbox)?["body"], format!("é\n\n{line}"));
    let read = machine.command(&["read"]).output()?;
    assert!(read.status.success(), "{read:?}");
    let printed = String::from_utf8_lossy(&read.stdout);
    assert!(printed.contains("URGENT: é"), "{printed}");
    assert!(printed.contains(&line), "{printed}");
    assert!(!printed.contains("\nZ\n"), "{printed}");
    assert_eq!(fs::read(file)?, text.as_bytes());
    Ok(())
}

#[test]
fn standard_input_uses_the_limit_for_the_original_priority() -> io::Result<()> {
    for (start, priority, limit, delivery) in [
        ("report", "routine", 4096, "routine"),
        ("BLOCKED:", "urgent", 2048, "urgent"),
        ("report", "routine", 4096, "urgent"),
    ] {
        let machine = Machine::new(&[
            ("body_bytes=4096", "body_bytes=4"),
            ("routine_bytes=131072", "routine_bytes=4096"),
            ("urgent_bytes=65536", "urgent_bytes=2048"),
        ])?;
        let mut command = machine.command(&["send", "--to", "reader", PROGRAM]);
        if delivery != priority {
            let path = machine.0.path().join("staff.json");
            let mut staff: Value = serde_json::from_slice(&fs::read(&path)?)?;
            staff["rows"][1]["paused"] = Value::Bool(true);
            fs::write(path, staff.to_string())?;
            command.arg("--during-pause");
        }
        let file = machine.0.path().join("input");
        let mut send = |text: &str| {
            fs::write(&file, text)?;
            command.stdin(File::open(&file)?).output()
        };
        let text = format!("{start}{}", "x".repeat(limit - start.len()));
        let id = support::saved(&send(&text)?)?;
        let inbox = machine.mailbox(INBOX);
        let saved = inbox.join("text").join(format!("{id}.txt"));
        assert_eq!(fs::read(&saved)?, text.as_bytes());
        let mail = only_mail(&inbox)?;
        assert_eq!(mail["priority"], delivery);
        assert_eq!(
            mail["body"],
            format!(
                "{}\n\nThe full text has {limit} bytes: {}",
                &text[..200],
                saved.display()
            )
        );
        let output = send(&format!("{text}x"))?;
        refused(&output);
        assert_eq!(support::entries(&inbox.join("text"))?, [saved]);
        let notice = only_mail(&machine.mailbox(HOLDER))?;
        assert_eq!(notice["priority"], priority);
        let reason = format!(
            "Not delivered to reader: the message has more than {limit} bytes\n\n{}\n",
            &start[..4]
        );
        assert!(
            notice["body"]
                .as_str()
                .is_some_and(|body| body.starts_with(&reason)),
            "{notice}"
        );
        if delivery != priority {
            // The original priority limits input. The urgent limit must fit the stored preview.
            let path = machine.0.path().join("conf/send.conf");
            let settings = fs::read_to_string(&path)?;
            fs::write(
                path,
                settings.replace("urgent_bytes=2048", "urgent_bytes=1"),
            )?;
            let full = send(&text)?;
            refused(&full);
            assert!(String::from_utf8_lossy(&full.stdout).contains("urgent mailbox"));
            assert_eq!(only_mail(&inbox)?, mail);
        }
    }
    Ok(())
}

#[test]
fn a_held_key_and_a_full_mailbox_leave_no_extra_text() -> io::Result<()> {
    let small = Machine::new(&[("routine_bytes=131072", "routine_bytes=2048")])?;
    let keyed = |body: &str| {
        small
            .send("reader", body)
            .args([PROGRAM, "--key=batch"])
            .output()
    };
    let first = support::saved(&keyed("first")?)?;
    let repeat = keyed(&"x".repeat(2049))?;
    assert!(repeat.status.success(), "{repeat:?}");
    assert_eq!(
        String::from_utf8_lossy(&repeat.stdout),
        format!("HELD: {first} for reader has the same key\n")
    );

    let paused = Machine::new(&[("routine_bytes=131072", "routine_bytes=4096")])?;
    let path = paused.0.path().join("staff.json");
    let mut staff: Value = serde_json::from_slice(&fs::read(&path)?)?;
    staff["rows"][1]["paused"] = Value::Bool(true);
    fs::write(path, staff.to_string())?;
    let text = format!("first\n{}\r\n", "é".repeat(2048));
    let urgent = || {
        paused
            .send("reader", &text)
            .args([PROGRAM, "--key=batch", "--urgent"])
            .output()
    };
    let original = support::saved(&urgent()?)?;
    let inbox = paused.mailbox(INBOX);
    assert_eq!(only_mail(&inbox)?["priority"], "routine");
    let file = inbox.join("text").join(format!("{original}.txt"));
    assert_eq!(fs::read(file)?, text.as_bytes());
    let held = urgent()?;
    assert!(held.status.success(), "{held:?}");
    assert_eq!(
        String::from_utf8_lossy(&held.stdout),
        format!("HELD: {original} for reader has the same key\n")
    );

    let machine = Machine::new(&[
        ("body_bytes=4096", "body_bytes=4"),
        ("routine_messages=16", "routine_messages=1"),
    ])?;
    let send = |key: &str| {
        machine
            .send("reader", "long text")
            .args([PROGRAM, "--key", key])
            .output()
    };
    let id = support::saved(&send("first")?)?;
    let before = machine.snapshot()?;
    let held = send("first")?;
    assert!(held.status.success(), "{held:?}");
    assert_eq!(
        String::from_utf8_lossy(&held.stdout),
        format!("HELD: {id} for reader has the same key\n")
    );
    assert_eq!(machine.snapshot()?, before);
    refused(&send("second")?);
    let folder = machine.mailbox(INBOX).join("text");
    assert_eq!(
        support::entries(&folder)?,
        [folder.join(format!("{id}.txt"))]
    );
    Ok(())
}

#[test]
fn the_holder_gets_the_full_text_of_an_unknown_address() -> io::Result<()> {
    let machine = Machine::new(&[("body_bytes=4096", "body_bytes=4")])?;
    let first = "é".repeat(201);
    let text = format!("{first}\nsecond\r\n");
    let output = machine.send("missing", &text).arg(PROGRAM).output()?;
    refused(&output);
    let holder = machine.mailbox(HOLDER);
    let notice = only_mail(&holder)?;
    let id = notice["id"]
        .as_str()
        .ok_or_else(|| io::Error::other("missing ID"))?;
    let file = holder.join("text").join(format!("{id}.txt"));
    assert_eq!(fs::read(&file)?, text.as_bytes());
    assert_eq!(
        notice["body"],
        format!(
            "Not delivered to missing: unknown address missing\n\n{}\n\nThe full text has {} bytes: {}",
            "é".repeat(200),
            text.len(),
            file.display()
        )
    );
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn the_worker_hook_gives_the_short_body() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    let shell = machine.0.path().join("claude");
    unix_fs::symlink("/bin/sh", &shell)?;
    let text = format!("summary\n{}", "x".repeat(12_000));
    let id = support::saved(
        &machine
            .send("worker:reader/helper", &text)
            .arg(PROGRAM)
            .output()?,
    )?;
    let file = machine
        .mailbox("s00000000003")
        .join("text")
        .join(format!("{id}.txt"));
    let event =
        br#"{"hook_event_name":"PostToolUse","session_id":"00000000-0000-4000-8000-000000000003"}"#;
    let output = machine
        .program(&shell)
        .args(["-c", r#""$0" hook; exit $?"#])
        .arg(env!("CARGO_BIN_EXE_cargo-courier"))
        .stdin(support::body_pipe(event)?)
        .output()?;
    assert!(output.status.success(), "{output:?}");
    let result: Value = serde_json::from_slice(&output.stdout)?;
    let body = result["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .ok_or_else(|| io::Error::other("missing hook context"))?;
    assert!(body.contains("summary"), "{body}");
    assert!(
        body.contains(&format!(
            "The full text has {} bytes: {}",
            text.len(),
            file.display()
        )),
        "{body}"
    );
    assert!(!body.contains("xxxxxxxxxxxxxxxx"), "{body}");
    assert_eq!(fs::read(file)?, text.as_bytes());
    Ok(())
}
