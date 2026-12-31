//! Exercise the Linux waiter with private mailboxes and controlled signal times.

#![cfg(target_os = "linux")]

#[path = "support/until.rs"]
mod condition;
#[path = "support/folder.rs"]
mod folder;
mod support;

use std::env::consts::ARCH;
use std::fs;
use std::fs::File;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process;
use std::process::Child;
use std::process::Stdio;
use std::time::Duration;
use std::time::SystemTime;

use jiff::Timestamp;
use serde_json::Value;
use serde_json::json;
use support::machine::INBOX;
use support::machine::Machine;
use support::machine::READER;
use support::machine::SENDER;

const WRITER: &str = "s00000000001";
const WORKER: &str = "s00000000003";
const HELPER: &str = "00000000-0000-4000-8000-000000000003";
const PROGRAM: &str = env!("CARGO_BIN_EXE_cargo-courier");

struct Waiter(Child);

impl Drop for Waiter {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Waiter {
    fn start(machine: &Machine, family: &str, id: &str) -> io::Result<Self> {
        let mut command = machine.command(&["wait", family, id, &process::id().to_string()]);
        if family == "codex" {
            command.args(["60000", "120000"]);
        }
        command.stderr(Stdio::piped()).spawn().map(Self)
    }

    // A poll on both descriptors follows a complete scan. Its third argument is the timeout.
    fn idle(&mut self, timer: bool) {
        let pid = self.0.id();
        condition::until(|| {
            assert!(matches!(self.0.try_wait(), Ok(None)), "waiter exited");
            let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
            if !stat.rsplit_once(')')?.1.starts_with(" S ") {
                return None;
            }
            let call = fs::read_to_string(format!("/proc/{pid}/syscall")).ok()?;
            let mut args = call.split_ascii_whitespace();
            // Linux has poll and ppoll on x86_64. AArch64 has only ppoll.
            if !matches!(
                (ARCH, args.next()?),
                ("x86_64", "7" | "271") | ("aarch64", "73")
            ) || args.nth(1)? != "0x2"
            {
                return None;
            }
            let timeout = args.next()?;
            let has_timeout = !matches!(timeout, "0x0" | "0xffffffff" | "0xffffffffffffffff");
            (has_timeout == timer).then_some(())
        });
    }
}

fn old() -> SystemTime { SystemTime::now() - Duration::from_secs(36_000) }

fn signal(folder: &Path, time: SystemTime) -> io::Result<()> {
    let mut names = String::new();
    for path in support::entries(&folder.join("new"))? {
        names.push_str(
            &path
                .file_name()
                .ok_or_else(|| io::Error::other("no name"))?
                .to_string_lossy(),
        );
        names.push('\n');
    }
    let part = folder.join("pending");
    fs::write(&part, names)?;
    File::open(&part)?.set_modified(time)?;
    fs::rename(part, folder.join("signaled"))
}

fn staff(machine: &Machine, change: impl FnOnce(&mut Value)) -> io::Result<()> {
    let path = machine.0.path().join("staff.json");
    let mut rows: Value = serde_json::from_slice(&fs::read(&path)?)?;
    change(&mut rows["rows"]);
    let part = path.with_extension("pending");
    fs::write(&part, rows.to_string())?;
    fs::rename(part, path)
}

fn send(machine: &Machine) -> io::Result<String> {
    support::saved(&machine.send("reader", "report").arg("--urgent").output()?)
}

fn hook(machine: &Machine, family: &str, session: &str, event: &str) -> io::Result<()> {
    let home = folder::temporary()?;
    let shell = home.path().join(family);
    symlink("/bin/sh", &shell)?;
    let input = json!({"hook_event_name": event, "session_id": session, "prompt": "continue"});
    let output = machine
        .program(&shell)
        .args(["-c", r#""$0" hook; exit $?"#, PROGRAM])
        .stdin(support::body_pipe(input.to_string().as_bytes())?)
        .output()?;
    if event == "UserPromptSubmit" {
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(output.stderr.starts_with(b"1 message waits"), "{output:?}");
    } else {
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stderr, [] as [u8; 0], "{output:?}");
    }
    assert_eq!(output.stdout, [] as [u8; 0], "{output:?}");
    Ok(())
}

#[test]
fn the_sender_gets_one_immediate_notice_even_after_another_signal() -> io::Result<()> {
    for (priority, minutes, unit) in [("urgent", "1", "minute"), ("routine", "5", "minutes")] {
        let machine = Machine::new(&[(
            "stall_alert.minutes=5",
            &format!("stall_alert.minutes={minutes}"),
        )])?;
        let id = if priority == "urgent" {
            send(&machine)?
        } else {
            support::saved(&machine.send("reader", "report").output()?)?
        };
        let inbox = machine.mailbox(INBOX);
        let writer = machine.mailbox(WRITER);
        signal(&inbox, SystemTime::now())?;
        let mut waiter = Waiter::start(&machine, "claude", INBOX)?;
        waiter.idle(true);
        assert!(!writer.exists());
        signal(&inbox, old())?;
        waiter.idle(false);
        let notices = support::entries(&writer.join("new"))?;
        assert_eq!(notices.len(), 1);
        let mail: Value = serde_json::from_slice(&fs::read(&notices[0])?)?;
        assert_eq!(mail["from"]["name"], "cargo-courier, started by reader");
        assert_eq!(
            mail["from"]["identity"]["native_id"],
            format!("session:{READER}")
        );
        assert_eq!(mail["priority"], priority);
        let sent = mail["sent_at"]
            .as_str()
            .ok_or_else(|| io::Error::other("no time"))?
            .parse::<Timestamp>()
            .map_err(io::Error::other)?;
        assert!(notices[0].file_name().is_some_and(|name| {
            name.to_string_lossy()
                .starts_with(&format!("{}-", sent.as_millisecond()))
        }));
        assert_eq!(
            mail["body"],
            format!(
                "reader did not read your message {id} within {minutes} {unit} after the last signal. reader is still running. The message still waits. You get this line only once."
            )
        );
        assert_eq!(
            fs::read_to_string(inbox.join("unread-notices"))?,
            format!("{id}\n")
        );
        drop(waiter);
        if priority == "urgent" {
            hook(&machine, "claude", READER, "UserPromptSubmit")?;
            hook(&machine, "claude", READER, "Interrupt")?;
        }
        signal(&inbox, old())?;
        Waiter::start(&machine, "claude", INBOX)?.idle(false);
        assert_eq!(support::entries(&writer.join("new"))?, notices);
        signal(&writer, old())?;
        Waiter::start(&machine, "codex", WRITER)?.idle(false);
        assert_eq!(
            fs::read_to_string(writer.join("unread-notices"))?,
            format!(
                "{}\n",
                mail["id"]
                    .as_str()
                    .ok_or_else(|| io::Error::other("no ID"))?
            )
        );
        assert_eq!(support::entries(&inbox.join("new"))?.len(), 1);
    }
    Ok(())
}

#[test]
fn a_long_codex_model_wait_keeps_the_turn_open_until_the_hook_ends_it() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    support::saved(
        &machine
            .send("writer", "report")
            .env_remove("CODEX_THREAD_ID")
            .output()?,
    )?;
    let inbox = machine.mailbox(WRITER);
    fs::write(inbox.join("turn"), process::id().to_string())?;
    signal(&inbox, old())?;
    let mut waiter = Waiter::start(&machine, "codex", WRITER)?;
    waiter.idle(false);
    assert!(!machine.mailbox(INBOX).exists());
    let before = File::open(inbox.join("signaled"))?;
    hook(&machine, "codex", SENDER, "Interrupt")?;
    waiter.idle(true);
    assert_ne!(
        before.metadata()?.ino(),
        inbox.join("signaled").metadata()?.ino()
    );
    assert!(!machine.mailbox(INBOX).exists());
    Ok(())
}

#[test]
fn interrupt_and_stop_failure_silently_end_worker_and_agent_turns() -> io::Result<()> {
    for (id, session) in [(INBOX, READER), (WORKER, HELPER)] {
        let machine = Machine::new(&[])?;
        fs::rename(
            machine.0.path().join("conf"),
            machine.0.path().join("unused"),
        )?;
        let inbox = machine.mailbox(id);
        let turn = inbox.join("turn");
        fs::create_dir_all(&inbox)?;
        let check_end = |end: &str| {
            fs::write(&turn, process::id().to_string())?;
            hook(&machine, "claude", session, end)?;
            assert_eq!(turn.metadata()?.len(), 0);
            assert!(!inbox.join("waiter.lock").exists());
            assert!(!machine.state().join("settings-notice").exists());
            machine.snapshot()
        };
        assert_eq!(check_end("Interrupt")?, check_end("StopFailure")?);
    }
    Ok(())
}

#[test]
fn a_paused_sender_gets_a_routine_notice_for_urgent_mail_without_a_signal() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    staff(&machine, |rows| rows[0]["paused"] = json!({}))?;
    send(&machine)?;
    signal(&machine.mailbox(INBOX), old())?;
    Waiter::start(&machine, "claude", INBOX)?.idle(false);

    let writer = machine.mailbox(WRITER);
    let notices = support::entries(&writer.join("new"))?;
    assert_eq!(notices.len(), 1);
    let notice: Value = serde_json::from_slice(&fs::read(&notices[0])?)?;
    assert_eq!(notice["priority"], "routine");

    let mut waiter = Waiter::start(&machine, "codex", WRITER)?;
    waiter.idle(false);
    assert!(!machine.state().join("codex-signal.lock").exists());
    assert!(!writer.join("signaled").exists());
    Ok(())
}

#[test]
fn the_end_of_a_pause_starts_a_new_period() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    send(&machine)?;
    staff(&machine, |rows| rows[1]["paused"] = json!({}))?;
    signal(&machine.mailbox(INBOX), old())?;
    let mut waiter = Waiter::start(&machine, "claude", INBOX)?;
    waiter.idle(false);
    assert!(!machine.mailbox(WRITER).exists());
    staff(&machine, |rows| rows[1]["paused"] = Value::Null)?;
    waiter.idle(true);
    assert!(!machine.mailbox(WRITER).exists());
    Ok(())
}

#[test]
fn excluded_senders_get_marks_without_mail() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    let inbox = machine.mailbox(INBOX);
    let mut ids = vec![send(&machine)?];
    for flags in [&["--program=check"][..], &[]] {
        ids.push(support::saved(
            &machine
                .send("reader", "other")
                .args(flags)
                .env_remove("CODEX_THREAD_ID")
                .output()?,
        )?);
    }
    ids.push(support::saved(
        &machine
            .send("reader", "unknown")
            .env("CODEX_THREAD_ID", "00000000-0000-4000-8000-000000000099")
            .output()?,
    )?);
    staff(&machine, |rows| {
        rows[0]["worktree"]["state"] = json!("removed");
    })?;
    signal(&inbox, old())?;
    Waiter::start(&machine, "claude", INBOX)?.idle(false);
    ids.sort_unstable();
    assert_eq!(
        fs::read_to_string(inbox.join("unread-notices"))?,
        format!("{}\n", ids.join("\n"))
    );
    assert!(!machine.mailbox(WRITER).exists());
    assert_eq!(support::entries(&inbox.join("new"))?.len(), 4);
    Ok(())
}

#[test]
fn a_worker_sender_gets_mail_without_a_turn_or_a_director_notice() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    let id = support::saved(
        &machine
            .send("writer", "report")
            .env_remove("CODEX_THREAD_ID")
            .env("CLAUDE_CODE_SESSION_ID", HELPER)
            .output()?,
    )?;
    let inbox = machine.mailbox(WRITER);
    signal(&inbox, old())?;
    Waiter::start(&machine, "codex", WRITER)?.idle(false);
    let worker = machine.mailbox(WORKER);
    assert_eq!(support::entries(&worker.join("new"))?.len(), 1);
    assert!(!worker.join("turn").exists());
    assert!(!machine.mailbox(INBOX).exists());
    assert_eq!(
        fs::read_to_string(inbox.join("unread-notices"))?,
        format!("{id}\n")
    );
    Ok(())
}

#[test]
fn a_dead_or_removed_agent_gives_no_notice() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    send(&machine)?;
    let inbox = machine.mailbox(INBOX);
    signal(&inbox, old())?;
    let mut owner = machine
        .program(Path::new("/bin/sh"))
        .args(["-c", ":"])
        .spawn()?;
    // Keep the process ID until the waiter observes the exit.
    condition::until(|| {
        let state = fs::read_to_string(format!("/proc/{}/stat", owner.id())).ok()?;
        state.rsplit_once(')')?.1.starts_with(" Z ").then_some(())
    });
    let result = machine
        .command(&["wait", "claude", INBOX, &owner.id().to_string()])
        .output()?;
    owner.wait()?;
    assert!(result.status.success(), "{result:?}");
    staff(&machine, |rows| {
        rows[1]["worktree"]["state"] = json!("removed");
    })?;
    Waiter::start(&machine, "claude", INBOX)?.idle(false);
    assert!(!machine.mailbox(WRITER).exists());
    assert!(!inbox.join("unread-notices").exists());
    staff(&machine, |rows| {
        rows[1]["id"] = json!("s00000000012");
        rows[1]["worktree"]["state"] = json!("active");
    })?;
    let mut waiter = Waiter::start(&machine, "claude", INBOX)?;
    waiter.idle(false);
    assert!(!inbox.join("unread-notices").exists());
    staff(&machine, |rows| rows[1]["id"] = json!(INBOX))?;
    waiter.idle(true);
    assert!(!machine.mailbox(WRITER).exists());
    drop(waiter);
    staff(&machine, |rows| rows[2]["id"] = json!(INBOX))?;
    Waiter::start(&machine, "claude", INBOX)?.idle(false);
    assert!(!inbox.join("unread-notices").exists());
    Ok(())
}

#[test]
fn a_full_mailbox_leaves_the_id_for_a_later_attempt() -> io::Result<()> {
    let machine = Machine::new(&[("routine_messages=16", "routine_messages=1")])?;
    support::saved(&machine.send("writer", "full").output()?)?;
    let id = support::saved(&machine.send("reader", "report").output()?)?;
    let inbox = machine.mailbox(INBOX);
    signal(&inbox, old())?;
    let mut waiter = Waiter::start(&machine, "claude", INBOX)?;
    waiter.idle(true);
    assert_eq!(inbox.join("unread-notices").metadata()?.len(), 0);
    let new = machine.mailbox(WRITER).join("new");
    fs::rename(&new, machine.0.path().join("saved"))?;
    // Clearing the settings mark proves that the same waiter saw the rename.
    let mark = machine.state().join("settings-notice");
    fs::write(&mark, "previous fault")?;
    signal(&inbox, old())?;
    condition::until(|| (mark.metadata().ok()?.len() == 0).then_some(()));
    waiter.idle(true);
    assert_eq!(inbox.join("unread-notices").metadata()?.len(), 0);
    assert!(!new.exists());
    drop(waiter);
    Waiter::start(&machine, "claude", INBOX)?.idle(false);
    assert_eq!(
        fs::read_to_string(inbox.join("unread-notices"))?,
        format!("{id}\n")
    );
    assert_eq!(support::entries(&new)?.len(), 1);
    Ok(())
}

#[test]
fn damaged_staff_sets_a_retry_without_an_error_line() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    send(&machine)?;
    signal(&machine.mailbox(INBOX), old())?;
    fs::write(machine.0.path().join("staff.json"), "{")?;
    let mut waiter = Waiter::start(&machine, "claude", INBOX)?;
    waiter.idle(true);
    assert!(!machine.mailbox(WRITER).exists());
    waiter.0.kill()?;
    waiter.0.wait()?;
    let pipe = waiter
        .0
        .stderr
        .take()
        .ok_or_else(|| io::Error::other("no stderr"))?;
    assert_eq!(io::read_to_string(pipe)?, "");
    Ok(())
}

#[test]
fn a_partial_delivery_marks_only_the_success_and_sets_a_retry() -> io::Result<()> {
    let machine = Machine::new(&[("routine_messages=16", "routine_messages=2")])?;
    for body in ["first", "second"] {
        support::saved(&machine.send("writer", body).output()?)?;
    }
    let new = machine.mailbox(WRITER).join("new");
    let before = support::entries(&new)?;
    support::saved(&machine.send("reader", "report").output()?)?;
    let id = support::saved(
        &machine
            .send("reader", "update")
            .env_remove("CODEX_THREAD_ID")
            .env("CLAUDE_CODE_SESSION_ID", HELPER)
            .output()?,
    )?;
    let inbox = machine.mailbox(INBOX);
    signal(&inbox, old())?;
    let mut waiter = Waiter::start(&machine, "claude", INBOX)?;
    waiter.idle(true);
    assert_eq!(support::entries(&new)?, before);
    let notices = support::entries(&machine.mailbox(WORKER).join("new"))?;
    assert_eq!(notices.len(), 1);
    assert!(fs::read_to_string(&notices[0])?.contains(&id));
    assert_eq!(
        fs::read_to_string(inbox.join("unread-notices"))?,
        format!("{id}\n")
    );
    Ok(())
}

#[test]
fn settings_faults_wait_for_a_rename_and_do_not_stop_signals() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    send(&machine)?;
    let inbox = machine.mailbox(INBOX);
    signal(&inbox, old())?;
    fs::write(
        machine.0.path().join("conf/waits.conf"),
        "size.short.seconds=60\n",
    )?;
    let mut waiter = Waiter::start(&machine, "claude", INBOX)?;
    waiter.idle(false);
    let alerts = machine.mailbox("s00000000005").join("new");
    assert_eq!(support::entries(&alerts)?.len(), 1);
    assert!(!machine.mailbox(WRITER).exists());
    fs::rename(inbox.join("signaled"), inbox.join("previous"))?;
    assert_eq!(waiter.0.wait()?.code(), Some(2));
    let pipe = waiter
        .0
        .stderr
        .take()
        .ok_or_else(|| io::Error::other("no stderr"))?;
    let text = io::read_to_string(pipe)?;
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(text.starts_with("1 message waits"), "{text}");
    Ok(())
}

#[test]
fn an_empty_mailbox_has_no_timer() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    let inbox = machine.mailbox(INBOX);
    send(&machine)?;
    signal(&inbox, old())?;
    fs::rename(inbox.join("new"), inbox.join("saved"))?;
    fs::rename(
        machine.0.path().join("conf"),
        machine.0.path().join("unused"),
    )?;
    Waiter::start(&machine, "claude", INBOX)?.idle(false);
    assert!(!inbox.join("unread-notices").exists());
    assert!(!machine.state().join("settings-notice").exists());
    Ok(())
}
