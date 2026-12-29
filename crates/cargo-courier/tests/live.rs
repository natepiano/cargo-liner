//! Check how send reports a live recipient and signals due mail.

#![cfg(target_os = "linux")]

mod support;

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::process::Output;

use rustix::fs::FlockOperation;
use rustix::fs::fcntl_lock;
use support::entries;
use support::machine::INBOX;
use support::machine::Machine;
use support::saved;

const CODEX_INBOX: &str = "s00000000009";
const THREAD: &str = "00000000-0000-4000-8000-000000000009";

fn recording_machine(exit_code: u8) -> io::Result<Machine> {
    let machine = Machine::new(&[
        ("session_batch_minutes=15", "session_batch_minutes=1440"),
        ("size.short.seconds=30", "size.short.seconds=3600"),
    ])?;
    let script = machine.0.path().join("codex");
    fs::write(
        &script,
        format!(
            r#"#!/bin/sh
printf '%s|%s|%s|%s|%s|%s|%s\n' "$CODEX_HOME" "$#" "$1" "$2" "$3" "$4" "$5" >> "$HOME/calls"
exit {exit_code}
"#
        ),
    )?;
    fs::set_permissions(script, fs::Permissions::from_mode(0o700))?;
    Ok(machine)
}

#[derive(Clone, Copy)]
enum Delivery {
    Live,
    NotLive,
    SignalFailed,
}

fn check_saved(output: &Output, expected: Delivery) -> io::Result<String> {
    let id = saved(output)?;
    match expected {
        Delivery::Live => assert!(
            !String::from_utf8_lossy(&output.stdout).contains("not live"),
            "{output:?}"
        ),
        Delivery::NotLive | Delivery::SignalFailed => {
            assert!(output.stdout.ends_with(b", not live\n"), "{output:?}");
        },
    }
    let errors = String::from_utf8_lossy(&output.stderr);
    if matches!(expected, Delivery::SignalFailed) {
        assert_eq!(errors.lines().count(), 1, "{output:?}");
        assert!(errors.starts_with("cannot signal receiver: "), "{errors}");
        assert!(errors.trim_end().ends_with("exit status: 1"), "{errors}");
    } else {
        assert!(errors.is_empty(), "{output:?}");
    }
    Ok(id)
}

fn urgent_name(machine: &Machine, id: &str) -> io::Result<String> {
    let suffix = format!("-urgent-{id}");
    entries(&machine.mailbox(CODEX_INBOX).join("new"))?
        .into_iter()
        .filter_map(|path| path.file_name()?.to_str().map(str::to_owned))
        .find(|name| name.ends_with(&suffix))
        .ok_or_else(|| io::Error::other(format!("missing urgent mail {id}")))
}

#[test]
fn claude_without_a_waiter_is_not_live_for_either_priority() -> io::Result<()> {
    let machine = recording_machine(0)?;
    for urgent in [false, true] {
        let mut command = machine.send("reader", "draft");
        if urgent {
            command.arg("--urgent");
        }
        check_saved(&command.output()?, Delivery::NotLive)?;
    }
    assert!(!machine.0.path().join("calls").try_exists()?);
    Ok(())
}

#[test]
fn a_waiter_lock_marks_the_recipient_live_and_prevents_a_direct_signal() -> io::Result<()> {
    let machine = recording_machine(0)?;
    for (name, id) in [("reader", INBOX), ("receiver", CODEX_INBOX)] {
        let mailbox = machine.mailbox(id);
        fs::create_dir_all(&mailbox)?;
        let lock = fs::File::create(mailbox.join("waiter.lock"))?;
        fcntl_lock(&lock, FlockOperation::NonBlockingLockExclusive)?;
        let send = || machine.send(name, "urgent").arg("--urgent").output();
        check_saved(&send()?, Delivery::Live)?;
        drop(lock);
        if id == INBOX {
            check_saved(&send()?, Delivery::NotLive)?;
        }
    }
    assert!(!machine.0.path().join("calls").try_exists()?);
    Ok(())
}

#[test]
fn each_direct_signal_counts_only_new_urgent_mail() -> io::Result<()> {
    let machine = recording_machine(0)?;
    let root = machine.0.path();
    let home = root.join("account/.codex");
    let prefix = format!(
        "{}|5|queue|--thread|{THREAD}|--message|1 message ",
        home.display()
    );
    let folder = machine.mailbox(CODEX_INBOX);
    fs::create_dir_all(&folder)?;
    let mark = folder.join("signal-notice");
    let mut names = Vec::new();
    for body in ["first", "second"] {
        fs::write(&mark, "previous fault")?;
        let output = machine.send("receiver", body).arg("--urgent").output()?;
        let id = check_saved(&output, Delivery::Live)?;
        assert_eq!(fs::read_to_string(&mark)?, "");
        names.push(urgent_name(&machine, &id)?);
        let calls = fs::read_to_string(root.join("calls"))?;
        assert_eq!(calls.lines().count(), names.len(), "{calls}");
        assert!(
            calls.lines().all(|line| line.starts_with(&prefix)),
            "{calls}"
        );
        let signaled = fs::read_to_string(folder.join("signaled"))?;
        for name in &names {
            assert!(signaled.lines().any(|line| line == name), "{signaled}");
        }
    }
    Ok(())
}

#[test]
fn routine_mail_without_a_waiter_reports_codex_as_not_live() -> io::Result<()> {
    let machine = recording_machine(0)?;
    let output = machine
        .command(&["send", "--to", "receiver"])
        .stdin(support::body_pipe(b"routine")?)
        .output()?;
    check_saved(&output, Delivery::NotLive)?;
    assert!(!machine.0.path().join("calls").try_exists()?);
    Ok(())
}

#[test]
fn a_failed_signal_leaves_the_message_saved_and_unsignaled() -> io::Result<()> {
    let machine = recording_machine(1)?;
    let output = machine.send("receiver", "first").arg("--urgent").output()?;
    let id = check_saved(&output, Delivery::SignalFailed)?;
    let name = urgent_name(&machine, &id)?;
    let calls = fs::read_to_string(machine.0.path().join("calls"))?;
    assert_eq!(calls.lines().count(), 1, "{calls}");
    let path = machine.mailbox(CODEX_INBOX).join("signaled");
    if path.try_exists()? {
        let signaled = fs::read_to_string(path)?;
        assert!(
            !signaled.lines().any(|line| line == name),
            "{:?}",
            machine.snapshot()?
        );
    }
    Ok(())
}
