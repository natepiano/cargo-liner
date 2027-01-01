//! Exercise real rename watches, process lifetimes and locks in private mailboxes.

#![cfg(target_os = "linux")]

#[path = "support/until.rs"]
mod condition;
#[path = "support/folder.rs"]
mod folder;
#[path = "support/machine.rs"]
mod machine;

use std::fs;
use std::io;
use std::io::Read;
use std::io::Write;
use std::os::unix;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::process as system_process;
use std::process::Child;
use std::process::Command;
use std::process::Stdio;
use std::time::Duration;
use std::time::Instant;

use machine::Machine;
use machine::SENDER;
use rustix::fs::CWD;
use rustix::process;
use rustix::process::Flock;
use rustix::process::FlockType;
use rustix::process::Pid;
use serde_json::Value;
use serde_json::json;
use tempfile::TempDir;

#[cfg(target_arch = "x86_64")]
const PPOLL: &str = "271";
#[cfg(target_arch = "aarch64")]
const PPOLL: &str = "73";

const PROGRAM: &str = env!("CARGO_BIN_EXE_cargo-courier");
const BOX: &str = "s00000000001";
const ONE: &str = "s00000000002";
const TWO: &str = "s00000000003";
const ROUTINE: &str = "1-routine-01900000-0000-7000-8000-00000000000a";
const URGENT: &str = "2-urgent-01900000-0000-7000-8000-00000000000b";
const OTHER: &str = "1-urgent-01900000-0000-7000-8000-00000000000c";
const PENDING: &str = "3-urgent-01900000-0000-7000-8000-00000000000d";
const UNREACHABLE_COMMAND_LIMIT_MS: u64 = 3_600_000;
const UNREACHABLE_RETRY_MS: u64 = 7_200_000;
const RETRY_DELAY_MS: u64 = 75;

struct Mail(TempDir);

impl Mail {
    fn new() -> io::Result<Self> {
        let home = folder::temporary()?;
        let script = home.path().join("codex");
        fs::write(
            &script,
            r#"#!/bin/sh
set -eu
printf 'start %s|%s|%s|%s|%s|%s\n' "$CODEX_HOME" "$1" "$2" "$3" "$4" "$5" >> "$HOME/log"
if [ -p "$HOME/gate" ]; then
    read -r release < "$HOME/gate"
fi
printf 'end %s\n' "$3" >> "$HOME/log"
"#,
        )?;
        fs::set_permissions(script, fs::Permissions::from_mode(0o700))?;
        Ok(Self(home))
    }

    fn mailbox(&self, id: &str) -> PathBuf {
        self.0.path().join("cargo-courier/mailboxes").join(id)
    }

    fn publish(&self, path: &Path, text: &str) -> io::Result<()> {
        let temporary = self.0.path().join("pending");
        fs::write(&temporary, text)?;
        fs::rename(temporary, path)
    }

    fn deliver(&self, id: &str, name: &str) -> io::Result<()> {
        let new = self.mailbox(id).join("new");
        fs::create_dir_all(&new)?;
        self.publish(&new.join(name), "")
    }

    fn command(&self, program: &str) -> Command {
        let home = self.0.path();
        let mut command = Command::new(program);
        command
            .env_clear()
            .env("HOME", home)
            .env("XDG_STATE_HOME", home)
            .env("STAFF_FILE", home.join("staff"))
            .env("PATH", home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    fn claude(&self) -> io::Result<Running> { self.claude_for(std::process::id()) }

    fn claude_for(&self, pid: u32) -> io::Result<Running> {
        self.command(PROGRAM)
            .args(["wait", "claude", "box", &pid.to_string()])
            .spawn()
            .map(Running)
    }

    fn owner(&self) -> io::Result<Running> {
        self.command("/bin/sh")
            .args(["-c", "read -r done"])
            .spawn()
            .map(Running)
    }

    fn accounts(&self, accounts: &[(&str, &str, &str)]) -> io::Result<()> {
        let rows: Vec<_> = accounts
            .iter()
            .map(|&(id, thread, account)| {
                json!({
                    "id": id, "name": id, "kind": "unit", "family": "codex",
                    "current_session": thread, "home": self.0.path().join(account)
                })
            })
            .collect();
        let staff = json!({"schema": 2, "rows": rows});
        self.publish(&self.0.path().join("staff"), &staff.to_string())
    }

    fn codex(&self, id: &str, owner: &Running) -> io::Result<Running> {
        self.command(PROGRAM)
            .args([
                "wait",
                "codex",
                id,
                &owner.0.id().to_string(),
                &UNREACHABLE_COMMAND_LIMIT_MS.to_string(),
                &UNREACHABLE_RETRY_MS.to_string(),
            ])
            .spawn()
            .map(Running)
    }

    fn log(&self, lines: usize) -> String {
        condition::until(|| {
            // The recorder creates the log on its first write.
            let log = fs::read_to_string(self.0.path().join("log")).unwrap_or_default();
            (log.lines().count() >= lines && log.ends_with('\n')).then_some(log)
        })
    }
}

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        // The process can already have ended. Always try to collect it.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn watches(pid: u32, count: usize) {
    condition::until(|| {
        // Descriptors can disappear during startup. Check the next snapshot.
        let files = fs::read_dir(format!("/proc/{pid}/fdinfo")).ok()?;
        files.flatten().find_map(|file| {
            let info = fs::read_to_string(file.path()).ok()?;
            (info.matches("inotify wd:").count() >= count).then_some(())
        })
    });
}

fn blocked_on_lock(pid: u32) {
    let pid = pid.to_string();
    condition::until(|| {
        // The kernel adds the blocked row only when the lock request reaches it.
        let locks = fs::read_to_string("/proc/locks").ok()?;
        locks
            .lines()
            .any(|line| {
                line.split_ascii_whitespace().skip(1).take(5).eq([
                    "->",
                    "FLOCK",
                    "ADVISORY",
                    "WRITE",
                    pid.as_str(),
                ])
            })
            .then_some(())
    });
}

#[derive(Clone, Copy)]
enum WaitState {
    Idle,
    LockRetry,
}

impl Running {
    fn wait_for(&self, state: WaitState) {
        let pid = self.0.id();
        condition::until(|| {
            let children = fs::read_to_string(format!("/proc/{pid}/task/{pid}/children")).ok()?;
            let call = fs::read_to_string(format!("/proc/{pid}/syscall")).ok()?;
            let mut fields = call.split_ascii_whitespace();
            if !children.trim().is_empty() || fields.next()? != PPOLL {
                return None;
            }
            // Skip the array address. Linux prints the descriptor count and timeout in hex.
            let count = fields.nth(1)?;
            let timeout = fields.next()?;
            match state {
                WaitState::Idle => count == "0x2" && timeout == "0x0",
                WaitState::LockRetry => count == "0x1" && timeout != "0x0",
            }
            .then_some(())
        });
    }

    fn exit(mut self) -> io::Result<i32> {
        let status = self.0.wait()?;
        let code = status
            .code()
            .ok_or_else(|| io::Error::other(status.to_string()))?;
        let mut output = String::new();
        self.0
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("missing stdout"))?
            .read_to_string(&mut output)?;
        assert_eq!(output, "");
        Ok(code)
    }

    fn exit_and_stderr(mut self) -> io::Result<(i32, String)> {
        let mut error = String::new();
        self.0
            .stderr
            .take()
            .ok_or_else(|| io::Error::other("missing stderr"))?
            .read_to_string(&mut error)?;
        Ok((self.exit()?, error))
    }

    fn finish(self, code: i32) -> io::Result<String> {
        let (actual, error) = self.exit_and_stderr()?;
        assert_eq!(actual, code, "{error}");
        Ok(error)
    }

    fn signal(self, count: usize) -> io::Result<()> {
        let line = self.finish(2)?;
        assert_eq!(line.lines().count(), 1);
        assert!(line.starts_with(&format!("{count} message")));
        assert!(line.contains("cargo-courier read"));
        Ok(())
    }
}

#[test]
fn existing_mail_counts_only_new_names_and_prunes_old_names() -> io::Result<()> {
    let mail = Mail::new()?;
    mail.deliver("box", URGENT)?;
    mail.deliver("box", OTHER)?;
    fs::create_dir(mail.mailbox("box").join("new").join(PENDING))?;
    mail.claude()?.signal(2)?;
    let folder = mail.mailbox("box");
    fs::File::options()
        .append(true)
        .open(folder.join("signaled"))?
        .write_all(b"1-urgent-\xff\n")?;
    fs::remove_file(folder.join("new").join(URGENT))?;
    mail.deliver("box", ROUTINE)?;
    mail.claude()?.signal(1)?;
    let names = fs::read_to_string(folder.join("signaled"))?;
    assert_eq!(names.lines().count(), 2);
    assert!(!names.contains(URGENT));
    Ok(())
}

#[test]
fn only_the_first_waiter_receives_the_rename() -> io::Result<()> {
    let mail = Mail::new()?;
    let folder = mail.mailbox("box");
    fs::create_dir_all(&folder)?;
    unix::fs::symlink("waiter.lock", folder.join("quiet-until"))?;
    unix::fs::symlink("waiter.lock", folder.join("signaled"))?;
    let first = mail.claude()?;
    watches(first.0.id(), 2);
    first.wait_for(WaitState::Idle);
    let lock = fs::File::open(mail.mailbox("box").join("waiter.lock"))?;
    let query = Flock::from(FlockType::WriteLock);
    let holder = process::fcntl_getlk(&lock, &query)?;
    assert_eq!(
        holder.and_then(|held| held.pid),
        Some(Pid::from_child(&first.0))
    );
    assert_eq!(mail.claude()?.finish(0)?, "");
    mail.deliver("box", URGENT)?;
    first.signal(1)?;
    assert!(process::fcntl_getlk(&lock, &query)?.is_none());
    Ok(())
}

#[test]
fn quiet_time_delays_only_routine_mail() -> io::Result<()> {
    let mail = Mail::new()?;
    mail.deliver("box", ROUTINE)?;
    let quiet = mail.mailbox("box").join("quiet-until");
    mail.publish(&quiet, "9000000000000")?;
    let first = mail.claude()?;
    watches(first.0.id(), 2);
    mail.deliver("box", URGENT)?;
    first.signal(1)?;
    assert_eq!(
        fs::read_to_string(mail.mailbox("box").join("signaled"))?.trim(),
        URGENT
    );
    let second = mail.claude()?;
    watches(second.0.id(), 2);
    mail.publish(&quiet, "1")?;
    second.signal(1)
}

#[test]
fn pause_or_damage_holds_routine_mail_until_a_staff_rename() -> io::Result<()> {
    let paused = r#"{"rows":[{"id":"box","paused":{}}]}"#;
    for (record, again) in [(paused, false), ("{", false), (paused, true)] {
        let mail = Mail::new()?;
        let staff = mail.0.path().join("staff");
        mail.publish(&staff, record)?;
        mail.deliver("box", ROUTINE)?;
        let signaled = mail.mailbox("box").join("signaled");
        let pending = format!("{ROUTINE} again");
        if again {
            mail.publish(&signaled, &pending)?;
        }
        let first = mail.claude()?;
        watches(first.0.id(), 3);
        mail.deliver("box", URGENT)?;
        first.signal(1)?;
        if again {
            let names = fs::read_to_string(&signaled)?;
            assert!(names.lines().any(|line| line == pending));
        }
        let second = mail.claude()?;
        watches(second.0.id(), 3);
        mail.publish(&staff, r#"{"rows":[{"id":"box","paused":null}]}"#)?;
        second.signal(1)?;
        if again {
            let twice = format!("{ROUTINE} twice");
            let names = fs::read_to_string(&signaled)?;
            assert!(names.lines().any(|line| line == twice));
        }
    }
    Ok(())
}

#[test]
fn urgent_mail_needs_during_pause_for_an_immediate_signal() -> io::Result<()> {
    let program = "--program=check";
    let immediate = "--during-pause";
    for (text, flags) in [
        ("report", &[program, "--urgent"][..]),
        ("URGENT: report", &[program]),
        ("report", &[program, "--urgent", "--human"]),
        ("report", &["--urgent"]),
        ("report", &["--urgent", immediate]),
        ("report", &[program, "--urgent", immediate]),
        ("report", &[immediate]),
        ("report", &[program, immediate]),
    ] {
        let waits = !flags.contains(&immediate);
        let machine = Machine::new(&[("session_batch_minutes=15", "session_batch_minutes=0.001")])?;
        let root = machine.0.path();
        let path = root.join("staff.json");
        let original = fs::read(&path)?;
        let mut staff: Value = serde_json::from_slice(&original)?;
        staff["rows"][1]["paused"] = json!(false);
        fs::write(&path, staff.to_string())?;
        let waiter = Running(
            machine
                .command(&["wait", "claude", ONE, &system_process::id().to_string()])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?,
        );
        watches(waiter.0.id(), 2);
        let output = machine
            .command(&["send", "--to", "reader", "--text", text])
            .args(flags)
            .output()?;
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            output
                .stdout
                .ends_with(b", waits for the end of the pause\n"),
            waits,
            "{output:?}"
        );
        let folder = root.join("state/cargo-courier/mailboxes").join(ONE);
        let entry = fs::read_dir(folder.join("new"))?
            .next()
            .ok_or_else(|| io::Error::other("missing mail"))??;
        let mail: Value = serde_json::from_slice(&fs::read(entry.path())?)?;
        let (priority, delay) = if waits {
            ("routine", 60)
        } else {
            ("urgent", 0)
        };
        assert_eq!(mail["priority"], priority);
        let sent: jiff::Timestamp = mail["sent_at"]
            .as_str()
            .ok_or_else(|| io::Error::other("missing send time"))?
            .parse()
            .map_err(io::Error::other)?;
        let name = entry.file_name();
        let due = sent.as_millisecond() + delay;
        assert!(
            name.to_string_lossy()
                .starts_with(&format!("{due}-{priority}-"))
        );
        let signaled = folder.join("signaled");
        if waits {
            watches(waiter.0.id(), 3);
            waiter.wait_for(WaitState::Idle);
            if signaled.try_exists()? {
                assert_eq!(fs::read_to_string(&signaled)?, "");
            }
            let pending = root.join("pending");
            fs::write(&pending, original)?;
            fs::rename(pending, path)?;
        }
        waiter.signal(1)?;
        assert_eq!(
            fs::read_to_string(signaled)?.trim_end(),
            name.to_string_lossy()
        );
    }
    Ok(())
}

#[test]
fn codex_uses_the_live_account_until_the_owner_exits() -> io::Result<()> {
    let mail = Mail::new()?;
    let owner = mail.owner()?;
    mail.accounts(&[(BOX, "thread-box", "account")])?;
    let waiter = mail.codex(BOX, &owner)?;
    mail.deliver(BOX, URGENT)?;
    mail.log(2);
    mail.deliver(BOX, ROUTINE)?;
    let log = mail.log(4);
    let check_log = |text: &str, count: usize, account: &str| {
        let prefix = format!(
            "start {}|queue|--thread|thread-box|--message|",
            mail.0.path().join(account).display()
        );
        assert_eq!(text.lines().count(), 2 * count);
        for (index, line) in text.lines().enumerate() {
            if index.is_multiple_of(2) {
                assert!(line.starts_with(&format!("{prefix}1 message")));
                assert!(line.ends_with("cargo-courier read"));
            } else {
                assert_eq!(line, "end thread-box");
            }
        }
    };
    check_log(&log, 2, "account");
    waiter.wait_for(WaitState::Idle);
    drop(owner);
    assert_eq!(waiter.finish(0)?, "");

    let lock = fs::File::open(mail.0.path().join("cargo-courier/codex-signal.lock"))?;
    lock.lock()?;
    mail.deliver(BOX, PENDING)?;
    let owner = mail.owner()?;
    let blocked = mail.codex(BOX, &owner)?;
    blocked_on_lock(blocked.0.id());
    let replacement = mail.owner()?;
    mail.accounts(&[(BOX, "thread-box", "replacement")])?;
    let next = mail.codex(BOX, &replacement)?;
    // The next waiter monitors its agent while the first waiter owns the mailbox lock.
    let owner_line = format!("Pid:\t{}", replacement.0.id());
    condition::until(|| {
        let files = fs::read_dir(format!("/proc/{}/fdinfo", next.0.id())).ok()?;
        files.flatten().find_map(|file| {
            let info = fs::read_to_string(file.path()).ok()?;
            info.lines().any(|line| line == owner_line).then_some(())
        })
    });
    next.wait_for(WaitState::LockRetry);
    let names = fs::read_to_string(mail.mailbox(BOX).join("signaled"))?;
    assert!(!names.lines().any(|name| name == PENDING));
    assert_eq!(mail.log(4), log);

    drop(owner);
    drop(lock);
    assert_eq!(blocked.finish(0)?, "");
    mail.log(6);
    next.wait_for(WaitState::Idle);
    drop(replacement);
    assert_eq!(next.finish(0)?, "");
    let complete = mail.log(6);
    let added = complete
        .strip_prefix(&log)
        .ok_or_else(|| io::Error::other("earlier signals changed"))?;
    check_log(added, 1, "replacement");
    let names = fs::read_to_string(mail.mailbox(BOX).join("signaled"))?;
    assert!(names.lines().any(|name| name == PENDING));

    let owner = mail.owner()?;
    mail.accounts(&[(BOX, "thread-box", ".codex")])?;
    let fallback = mail.codex(BOX, &owner)?;
    mail.deliver(BOX, OTHER)?;
    let all = mail.log(8);
    let added = all
        .strip_prefix(&complete)
        .ok_or_else(|| io::Error::other("earlier signals changed"))?;
    check_log(added, 1, ".codex");
    drop(owner);
    assert_eq!(fallback.finish(0)?, "");
    Ok(())
}

#[test]
fn codex_follows_conversation_changes_and_waits_for_a_missing_row() -> io::Result<()> {
    let mail = Mail::new()?;
    let owner = mail.owner()?;
    mail.accounts(&[(BOX, "old", "original")])?;
    let waiter = mail.codex(BOX, &owner)?;
    watches(waiter.0.id(), 2);
    mail.accounts(&[(BOX, "new", "current")])?;
    mail.deliver(BOX, URGENT)?;
    let first = mail.log(2);
    let home = mail.0.path().join("current");
    let expected = |thread: &str| {
        format!(
            "start {}|queue|--thread|{thread}|--message|1 message waits for you from other agents of your user. Run this shell command now: cargo-courier read\nend {thread}\n",
            home.display()
        )
    };
    assert_eq!(first, expected("new"));

    mail.accounts(&[])?;
    mail.deliver(BOX, OTHER)?;
    watches(waiter.0.id(), 3);
    // The signal lock covers the second account check after the watch starts.
    let lock = fs::File::open(mail.0.path().join("cargo-courier/codex-signal.lock"))?;
    lock.lock()?;
    let folder = mail.mailbox(BOX);
    let names = fs::read_to_string(folder.join("signaled"))?;
    assert_eq!(names, format!("{URGENT}\n"));
    assert_eq!(mail.log(2), first);
    drop(lock);

    mail.accounts(&[(BOX, "restored", "current")])?;
    let log = mail.log(4);
    let query = Flock::from(FlockType::WriteLock);
    let file = fs::File::open(folder.join("waiter.lock"))?;
    let holder = process::fcntl_getlk(&file, &query)?;
    assert_eq!(
        holder.and_then(|held| held.pid),
        Some(Pid::from_child(&waiter.0))
    );
    drop(owner);
    assert_eq!(waiter.finish(0)?, "");
    assert_eq!(log, format!("{first}{}", expected("restored")));
    assert_eq!(mail.log(4), log);
    Ok(())
}

#[derive(Clone, Copy, Debug)]
enum QueueFault {
    Twice,
    Missing,
    Timeout,
    ReadDuringDelay,
}

fn fault_recorder(root: &Path, fault: QueueFault) -> io::Result<()> {
    match fault {
        QueueFault::Missing => return Ok(()),
        QueueFault::Timeout => {
            rustix::fs::mkfifoat(CWD, root.join("gate"), rustix::fs::Mode::RUSR)?;
        },
        QueueFault::Twice | QueueFault::ReadDuringDelay => fs::write(root.join("fail"), "")?,
    }
    let script = root.join("codex");
    fs::write(
        &script,
        r#"#!/bin/sh
set -eu
printf x >> "$HOME/starts"
if [ -p "$HOME/gate" ]; then
    read -r release < "$HOME/gate"
fi
if [ -e "$HOME/fail" ]; then
    exit 1
fi
exit 0
"#,
    )?;
    fs::set_permissions(script, fs::Permissions::from_mode(0o700))
}

fn check_next_scan(machine: &Machine, waiter: &Running, new: &Path) -> io::Result<()> {
    // A paused routine message adds a third watch only when the waiter scans again.
    let root = machine.0.path();
    let path = root.join("staff.json");
    let mut staff: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
    staff["rows"][0]["paused"] = json!({});
    let pending = root.join("pending");
    fs::write(&pending, staff.to_string())?;
    fs::rename(&pending, path)?;
    fs::write(&pending, "")?;
    fs::rename(pending, new.join(ROUTINE))?;
    watches(waiter.0.id(), 3);
    waiter.wait_for(WaitState::Idle);
    Ok(())
}

#[test]
fn codex_retries_two_failures_sends_one_notice_and_clears_the_mark_on_success() -> io::Result<()> {
    check_queue_fault(QueueFault::Twice)
}

#[test]
fn missing_codex_program_causes_one_notice_and_no_signal_record() -> io::Result<()> {
    check_queue_fault(QueueFault::Missing)
}

#[test]
fn codex_timeout_records_the_signal_and_sends_one_notice_without_retrying() -> io::Result<()> {
    check_queue_fault(QueueFault::Timeout)
}

#[test]
fn codex_skips_the_retry_for_mail_read_during_the_delay() -> io::Result<()> {
    check_queue_fault(QueueFault::ReadDuringDelay)
}

fn fault_waiter(
    machine: &Machine,
    owner: &Running,
    fault: QueueFault,
    errors: &Path,
) -> io::Result<Running> {
    let (limit_ms, retry_ms) = match fault {
        QueueFault::Timeout => (60, UNREACHABLE_RETRY_MS),
        QueueFault::Missing => (UNREACHABLE_COMMAND_LIMIT_MS, UNREACHABLE_RETRY_MS),
        QueueFault::Twice | QueueFault::ReadDuringDelay => {
            (UNREACHABLE_COMMAND_LIMIT_MS, RETRY_DELAY_MS)
        },
    };
    // Retries can fill a pipe while the test cannot run.
    machine
        .command(&[
            "wait",
            "codex",
            BOX,
            &owner.0.id().to_string(),
            &limit_ms.to_string(),
            &retry_ms.to_string(),
        ])
        .stdout(Stdio::piped())
        .stderr(fs::File::create(errors)?)
        .spawn()
        .map(Running)
}

fn check_queue_fault(fault: QueueFault) -> io::Result<()> {
    let machine = Machine::new(&[])?;
    let root = machine.0.path();
    fault_recorder(root, fault)?;
    let state = root.join("state/cargo-courier");
    let boxes = state.join("mailboxes");
    let folder = boxes.join(BOX);
    let new = folder.join("new");
    let mark = folder.join("signal-notice");
    let signaled = folder.join("signaled");
    let starts = root.join("starts");
    let owner = Running(
        Command::new("/bin/sh")
            .args(["-c", "read -r done"])
            .stdin(Stdio::piped())
            .spawn()?,
    );
    let errors = root.join("errors");
    let waiter = fault_waiter(&machine, &owner, fault, &errors)?;
    watches(waiter.0.id(), 2);
    let start = Instant::now();
    let sent = machine
        .command(&["send", "--to", "writer", "--urgent", "--text", "check"])
        .env_remove("CODEX_THREAD_ID")
        .output()?;
    assert!(sent.status.success(), "{sent:?}");
    let name = fs::read_dir(&new)?
        .next()
        .ok_or_else(|| io::Error::other("missing mail"))??
        .file_name();
    condition::until(|| (mark.metadata().ok()?.len() > 0).then_some(()));
    let notices = boxes.join("s00000000005/new");
    assert_eq!(fs::read_dir(&notices)?.count(), 1, "{fault:?}");
    if !matches!(fault, QueueFault::Timeout) {
        assert!(!signaled.try_exists()?, "{fault:?}");
    }
    let signal_lock = || -> io::Result<fs::File> {
        let lock = fs::File::open(state.join("codex-signal.lock"))?;
        lock.lock()?;
        Ok(lock)
    };
    match fault {
        QueueFault::Twice => {
            condition::until(|| (starts.metadata().ok()?.len() >= 2).then_some(()));
            // Let the recorder finish its failure before we permit success.
            let lock = signal_lock()?;
            assert!(mark.metadata()?.len() > 0);
            assert!(!signaled.try_exists()?);
            fs::remove_file(root.join("fail"))?;
            drop(lock);
            condition::until(|| (mark.metadata().ok()?.len() == 0).then_some(()));
        },
        QueueFault::ReadDuringDelay => {
            let lock = signal_lock()?;
            let read = machine
                .command(&["read"])
                .env_remove("CLAUDE_CODE_SESSION_ID")
                .env("CODEX_THREAD_ID", SENDER)
                .output()?;
            assert!(read.status.success(), "{read:?}");
            assert!(!new.join(&name).try_exists()?);
            let before = fs::read(&starts)?;
            drop(lock);
            check_next_scan(&machine, &waiter, &new)?;
            assert_eq!(fs::read(&starts)?, before);
            assert!(start.elapsed() >= Duration::from_millis(RETRY_DELAY_MS));
        },
        QueueFault::Timeout => check_next_scan(&machine, &waiter, &new)?,
        QueueFault::Missing => {},
    }
    drop(owner);
    let code = waiter.exit()?;
    let error = fs::read_to_string(errors)?;
    assert_eq!(code, 0, "{error}");
    assert_eq!(fs::read_dir(notices)?.count(), 1, "{fault:?}");
    check_attempts(fault, &starts, &error)?;
    if matches!(fault, QueueFault::Missing | QueueFault::ReadDuringDelay) {
        assert!(!signaled.try_exists()?);
    } else {
        assert_eq!(
            fs::read_to_string(signaled)?,
            format!("{}\n", name.to_string_lossy())
        );
    }
    Ok(())
}

fn check_attempts(fault: QueueFault, starts: &Path, error: &str) -> io::Result<()> {
    let failures = error.lines().count();
    assert!(failures > 0, "{fault:?}");
    match fault {
        QueueFault::Twice => {
            assert!(failures >= 2, "{error}");
            assert_eq!(fs::read_to_string(starts)?, "x".repeat(failures + 1));
        },
        QueueFault::Missing => assert!(!starts.try_exists()?),
        QueueFault::Timeout => {
            assert_eq!(failures, 1, "{error}");
            // The timeout can stop the shell before its first write.
            if starts.try_exists()? {
                assert!(matches!(fs::read_to_string(starts)?.as_str(), "" | "x"));
            }
        },
        QueueFault::ReadDuringDelay => {
            assert_eq!(fs::read_to_string(starts)?, "x".repeat(failures));
        },
    }
    Ok(())
}

#[test]
fn queue_commands_share_one_lock() -> io::Result<()> {
    let mail = Mail::new()?;
    let gate = mail.0.path().join("gate");
    rustix::fs::mkfifoat(CWD, &gate, rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR)?;
    let owner = mail.owner()?;
    mail.accounts(&[
        (ONE, "thread-one", "account"),
        (TWO, "thread-two", "account"),
    ])?;
    let first = mail.codex(ONE, &owner)?;
    let second = mail.codex(TWO, &owner)?;
    // Opening both ends lets a failing test release a blocked reader on close.
    let mut release = fs::OpenOptions::new().read(true).write(true).open(&gate)?;
    watches(first.0.id(), 2);
    watches(second.0.id(), 2);
    mail.deliver(ONE, URGENT)?;
    mail.deliver(TWO, URGENT)?;
    let start = mail.log(1);
    let (active, blocked) = if start.contains("|thread-one|") {
        (ONE, &second)
    } else {
        (TWO, &first)
    };
    for id in [ONE, TWO] {
        assert!(!mail.mailbox(id).join("signaled").try_exists()?);
    }
    blocked_on_lock(blocked.0.id());
    let lock = fs::File::open(mail.0.path().join("cargo-courier/codex-signal.lock"))?;
    assert!(matches!(lock.try_lock(), Err(fs::TryLockError::WouldBlock)));
    release.write_all(b"release\n")?;
    mail.log(3);
    assert_eq!(
        fs::read_to_string(mail.mailbox(active).join("signaled"))?,
        format!("{URGENT}\n")
    );
    release.write_all(b"release\n")?;
    let log = mail.log(4);
    condition::until(|| {
        [ONE, TWO]
            .iter()
            .all(|id| mail.mailbox(id).join("signaled").exists())
            .then_some(())
    });
    let events: Vec<_> = log
        .lines()
        .filter_map(|line| line.split_once(' ').map(|pair| pair.0))
        .collect();
    assert_eq!(events, ["start", "end", "start", "end"]);
    drop(owner);
    assert_eq!(first.finish(0)?, "");
    assert_eq!(second.finish(0)?, "");
    Ok(())
}

#[test]
fn claude_exits_when_its_agent_ends_before_or_after_start() -> io::Result<()> {
    let mail = Mail::new()?;
    let owner = mail.owner()?;
    let pid = owner.0.id();
    let waiter = mail.claude_for(pid)?;
    watches(waiter.0.id(), 2);
    drop(owner);
    assert_eq!(waiter.finish(0)?, "");
    mail.deliver("box", URGENT)?;
    assert_eq!(mail.claude_for(pid)?.finish(0)?, "");
    assert!(!mail.mailbox("box").join("signaled").try_exists()?);
    Ok(())
}

#[test]
fn claude_requires_a_process_id() -> io::Result<()> {
    let mail = Mail::new()?;
    let waiter = Running(
        mail.command(PROGRAM)
            .args(["wait", "claude", "box"])
            .spawn()?,
    );
    assert_eq!(waiter.finish(1)?.lines().count(), 1);
    Ok(())
}

#[test]
fn invalid_mailbox_is_a_failure() -> io::Result<()> {
    let mail = Mail::new()?;
    let waiter = Running(
        mail.command(PROGRAM)
            .args(["wait", "claude", "..", &std::process::id().to_string()])
            .spawn()?,
    );
    let (code, error) = waiter.exit_and_stderr()?;
    assert!(!matches!(code, 0 | 2), "{code}: {error}");
    assert_eq!(error.lines().count(), 1);
    Ok(())
}
