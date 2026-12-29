//! Run the hook under a named agent in a private home.

#![cfg(target_os = "linux")]

#[path = "support/machine.rs"]
mod machine;

use std::fs;
use std::fs::File;
use std::io;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::path::PathBuf;
use std::process::Child;
use std::process::Command;
use std::process::Stdio;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use machine::INBOX;
use machine::Machine;
use machine::READER;
use machine::SENDER;
use rustix::event;
use rustix::event::PollFd;
use rustix::event::PollFlags;
use rustix::event::Timespec;
use rustix::process;
use rustix::process::Flock;
use rustix::process::FlockType;
use rustix::process::Pid;
use rustix::process::PidfdFlags;
use serde_json::Value;
use serde_json::json;

const SIGNAL: &str =
    "1 message waits for you from other agents of your user. Read them now: cargo-courier read\n";
const CODEX_INBOX: &str = "s00000000001";
const DUTY: &str = "s00000000005";
const URGENT: &str = "1-urgent-01900000-0000-7000-8000-00000000000b";
const LIMIT: Duration = Duration::from_secs(5);

struct Agent<'a> {
    child: Child,
    root:  &'a Path,
}

impl<'a> Agent<'a> {
    fn start(machine: &'a Machine, name: &str, input: &Value) -> io::Result<Self> {
        // The test collects the Codex waiter after its parent exits.
        process::set_child_subreaper(Some(process::getpid()))?;
        let root = machine.0.path();
        let shell = root.join(name);
        symlink("/bin/sh", &shell)?;
        symlink("/bin/sh", root.join("codex-code-mode"))?;
        fs::write(root.join("input"), input.to_string())?;
        let mut hook = machine.command(&[]);
        // Claude has no ID in the environment. Codex inherits the Claude ID.
        if name == "claude" {
            hook.env_remove("CLAUDE_CODE_SESSION_ID");
        }
        let child = Command::new(shell)
            .current_dir(root)
            .env_clear()
            .env("CODEX_HOME", root.join("account"))
            .envs(
                hook.get_envs()
                    .filter_map(|(key, value)| Some((key, value?))),
            )
            .env("PATH", root.join("bin"))
            .args([
                "-c",
                r#"
while :; do
./codex-code-mode -c '
"$0" hook <input >out 2>err &
echo $! >pid
wait "$!"
' "$0"
echo $? >status
read -r next || break
done
"#,
            ])
            .arg(hook.get_program())
            .stdin(Stdio::piped())
            .spawn()?;
        let agent = Self { child, root };
        let status = fs::read_to_string(format!("/proc/{}/status", agent.child.id()))?;
        assert_eq!(
            status.lines().next(),
            Some(format!("Name:\t{name}").as_str())
        );
        Ok(agent)
    }

    fn holder(&self, id: &str) -> Option<Pid> {
        let path = self
            .root
            .join("state/cargo-courier/mailboxes")
            .join(id)
            .join("waiter.lock");
        let query = Flock::from(FlockType::WriteLock);
        // The waiter can create or release its lock during this check.
        process::fcntl_getlk(File::open(path).ok()?, &query)
            .ok()??
            .pid
    }

    fn waiter(&self, id: &str) -> io::Result<Pid> { until(|| self.holder(id)) }

    fn verify_claude(&self) -> io::Result<()> {
        let pid = self.waiter(INBOX)?.as_raw_nonzero();
        // The shell and its child can publish the PID and the lock in either order.
        let hook = until(|| {
            fs::read_to_string(self.root.join("pid"))
                .ok()?
                .trim()
                .parse::<i32>()
                .ok()
        })?;
        assert_eq!(hook, pid.get());
        let status = fs::read_to_string(format!("/proc/{pid}/status"))?;
        let parent = status
            .lines()
            .find_map(|line| line.strip_prefix("PPid:\t"))
            .ok_or_else(|| io::Error::other("missing parent ID"))?;
        let wrapper = fs::read_to_string(format!("/proc/{parent}/comm"))?;
        assert_eq!(wrapper.trim_end(), "codex-code-mode");
        let args = fs::read_to_string(format!("/proc/{pid}/cmdline"))?;
        assert!(args.ends_with(&format!("\0wait\0claude\0{INBOX}\0{}\0", self.child.id())));
        Ok(())
    }

    fn repeat(&mut self) -> io::Result<()> {
        fs::remove_file(self.root.join("status"))?;
        self.child
            .stdin
            .as_mut()
            .ok_or_else(|| io::Error::other("missing agent input"))?
            .write_all(b"again\n")
    }

    fn result(&self, expected: u8) -> io::Result<String> {
        // The shell writes the status only after it collects the hook.
        let code = until(|| {
            fs::read_to_string(self.root.join("status"))
                .ok()?
                .trim()
                .parse::<u8>()
                .ok()
        })?;
        let error = fs::read_to_string(self.root.join("err"))?;
        assert_eq!(code, expected, "{error}");
        assert_eq!(fs::read(self.root.join("out"))?, [] as [u8; 0]);
        Ok(error)
    }
}

impl Drop for Agent<'_> {
    fn drop(&mut self) {
        let waiter = self.holder(INBOX).or_else(|| self.holder(CODEX_INBOX));
        if let Some(pid) = waiter {
            // The waiter can exit between the lock check and the signal.
            let _ = process::kill_process(pid, process::Signal::KILL);
        }
        // EOF lets the shell collect the wrapper. The wrapper collects the Claude waiter.
        drop(self.child.stdin.take());
        if !matches!(until(|| self.child.try_wait().transpose()), Ok(Ok(_))) {
            // A failed hook can keep the shell alive. It can also exit during cleanup.
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        if let Some(pid) = waiter {
            // Only a detached waiter remains a child of this test.
            let _ = process::waitpid(Some(pid), process::WaitOptions::empty());
        }
    }
}

fn prompt(session: &str) -> Value {
    json!({"hook_event_name":"UserPromptSubmit", "session_id":session, "prompt":"continue"})
}

fn until<T>(mut check: impl FnMut() -> Option<T>) -> io::Result<T> {
    let start = Instant::now();
    loop {
        if let Some(value) = check() {
            return Ok(value);
        }
        if start.elapsed() > LIMIT {
            return Err(io::ErrorKind::TimedOut.into());
        }
        thread::yield_now();
    }
}

fn mailbox(machine: &Machine, id: &str) -> PathBuf {
    machine
        .0
        .path()
        .join("state/cargo-courier/mailboxes")
        .join(id)
}

#[test]
fn real_prompts_reset_signals_and_delay_routine_mail_by_role() -> io::Result<()> {
    for (kind, minutes) in [("producer", 15), ("unit", 2)] {
        let machine = Machine::new(&[("session_batch_minutes=15", "session_batch_minutes=2")])?;
        let staff = machine.0.path().join("staff.json");
        let mut record: Value = serde_json::from_slice(&fs::read(&staff)?)?;
        record["rows"][1]["kind"] = json!(kind);
        fs::write(staff, record.to_string())?;
        let folder = mailbox(&machine, INBOX);
        fs::create_dir_all(&folder)?;
        fs::write(folder.join("signaled"), "old\n")?;
        let deadline = || jiff::Timestamp::now().as_millisecond() + minutes * 60_000;
        let before = deadline();
        let agent = Agent::start(&machine, "claude", &prompt(READER))?;
        agent.verify_claude()?;
        let quiet = folder.join("quiet-until");
        let until = fs::read_to_string(&quiet)?
            .parse::<i64>()
            .map_err(io::Error::other)?;
        assert!((before..=deadline()).contains(&until));
        assert_eq!(fs::metadata(quiet)?.permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::read(folder.join("signaled"))?, [] as [u8; 0]);
        let pending = folder.join("pending");
        fs::write(&pending, "")?;
        fs::rename(pending, folder.join("new").join(URGENT))?;
        assert_eq!(agent.result(2)?, SIGNAL);
    }
    Ok(())
}

#[test]
fn hook_events_control_quiet_time_and_signal_resets() -> io::Result<()> {
    let submit = |text: &str| {
        let mut input = prompt(READER);
        input["prompt"] = json!(text);
        input
    };
    let start = json!({"hook_event_name":"SessionStart","session_id":READER});
    let stop = json!({"hook_event_name":"Stop","session_id":READER});
    let past = "1";
    for (input, expected, starts_quiet_time) in [
        (start, "", false),
        (stop, "old\n", false),
        (submit(&format!("prefix {SIGNAL}suffix")), "old\n", false),
        (submit("<task-notification>"), "", false),
        (prompt(READER), "", true),
    ] {
        let machine = Machine::new(&[])?;
        let folder = mailbox(&machine, INBOX);
        fs::create_dir_all(&folder)?;
        fs::write(folder.join("signaled"), "old\n")?;
        let deadline = folder.join("quiet-until");
        fs::write(&deadline, past)?;
        let agent = Agent::start(&machine, "claude", &input)?;
        agent.verify_claude()?;
        let signals = fs::read_to_string(folder.join("signaled"))?;
        assert_eq!(signals, expected, "{input}");
        let current = fs::read_to_string(deadline)?;
        if starts_quiet_time {
            assert_ne!(current, past, "{input}");
        } else {
            assert_eq!(current, past, "{input}");
        }
    }
    Ok(())
}

#[test]
fn session_start_signals_unread_urgent_mail_again() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    let folder = mailbox(&machine, INBOX);
    fs::create_dir_all(folder.join("new"))?;
    fs::write(folder.join("new").join(URGENT), "")?;
    fs::write(folder.join("signaled"), format!("{URGENT}\n"))?;
    let input = json!({"hook_event_name":"SessionStart","session_id":READER});
    let agent = Agent::start(&machine, "claude", &input)?;
    assert_eq!(agent.result(2)?, SIGNAL);
    assert!(!folder.join("quiet-until").try_exists()?);
    Ok(())
}

#[test]
fn session_start_wakes_the_live_codex_waiter() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    let root = machine.0.path();
    let folder = mailbox(&machine, CODEX_INBOX);
    fs::create_dir_all(folder.join("new"))?;
    fs::write(folder.join("new").join(URGENT), "")?;
    fs::create_dir(root.join("bin"))?;
    let recorder = root.join("bin/codex");
    fs::write(
        &recorder,
        r#"#!/bin/sh
printf '%s|%s|%s|%s|%s|%s\n' "$PPID" "$1" "$2" "$3" "$4" "$5" >> "$HOME/log"
"#,
    )?;
    fs::set_permissions(recorder, fs::Permissions::from_mode(0o700))?;
    let input = json!({"hook_event_name":"SessionStart","session_id":SENDER});
    let mut agent = Agent::start(&machine, "codex", &input)?;
    assert_eq!(agent.result(0)?, "");
    let waiter = agent.waiter(CODEX_INBOX)?;
    let pid = waiter.as_raw_nonzero();
    let line = format!("{pid}|queue|--thread|{SENDER}|--message|{SIGNAL}");
    for count in 1..=2 {
        if count == 2 {
            agent.repeat()?;
            assert_eq!(agent.result(0)?, "");
        }
        // The recorder creates the log during the first signal. Wait for a complete line.
        until(|| {
            let text = fs::read_to_string(root.join("log")).ok()?;
            (text.ends_with('\n') && text.lines().count() >= count).then_some(())
        })?;
        assert_eq!(
            fs::read_to_string(folder.join("signaled"))?,
            format!("{URGENT}\n")
        );
        // The waiter releases this lock after it collects the recorder.
        let lock = File::open(root.join("state/cargo-courier/codex-signal.lock"))?;
        until(|| match lock.try_lock() {
            Ok(()) => Some(Ok(())),
            Err(fs::TryLockError::WouldBlock) => None,
            Err(fs::TryLockError::Error(error)) => Some(Err(error)),
        })??;
        drop(lock);
        // The waiter must consume its own rename before the next SessionStart.
        let stat = format!("/proc/{pid}/stat");
        until(|| {
            // Retry if the process changes state during the read.
            let state = fs::read_to_string(&stat).ok()?;
            state.rsplit_once(')')?.1.starts_with(" S ").then_some(())
        })?;
        assert_eq!(fs::read_to_string(root.join("log"))?, line.repeat(count));
        assert_eq!(agent.holder(CODEX_INBOX), Some(waiter));
    }
    assert!(!folder.join("quiet-until").try_exists()?);
    Ok(())
}

#[test]
fn codex_waiter_follows_the_agent_after_the_hook_exits() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    let mut agent = Agent::start(&machine, "codex", &prompt(SENDER))?;
    assert_eq!(agent.result(0)?, "");
    let waiter = agent.waiter(CODEX_INBOX)?;
    let end = process::pidfd_open(waiter, PidfdFlags::empty())?;
    let args = fs::read_to_string(format!("/proc/{}/cmdline", waiter.as_raw_nonzero()))?;
    assert!(args.ends_with(&format!(
        "\0wait\0codex\0s00000000001\0{SENDER}\0{}\0{}\0",
        agent.child.id(),
        30
    )));
    assert_eq!(process::getpgid(Some(waiter))?, waiter);
    let folder = PathBuf::from(format!("/proc/{}", waiter.as_raw_nonzero()));
    for stream in ["0", "1", "2"] {
        assert_eq!(
            fs::read_link(folder.join("fd").join(stream))?,
            Path::new("/dev/null")
        );
    }
    let environment = fs::read(folder.join("environ"))?;
    let account = machine.0.path().join("account");
    assert!(environment.split(|&byte| byte == 0).any(|entry| {
        entry.strip_prefix(b"CODEX_HOME=") == Some(account.as_os_str().as_bytes())
    }));
    agent.child.kill()?;
    agent.child.wait()?;
    let timeout = Timespec::try_from(LIMIT).map_err(io::Error::other)?;
    let exits = event::poll(&mut [PollFd::new(&end, PollFlags::IN)], Some(&timeout))?;
    if exits == 0 {
        process::kill_process(waiter, process::Signal::KILL)?;
    }
    process::waitpid(Some(waiter), process::WaitOptions::empty())?;
    assert_eq!(exits, 1);
    Ok(())
}

#[test]
fn workers_and_unknown_conversations_have_no_mailbox() -> io::Result<()> {
    for session in ["00000000-0000-4000-8000-000000000003", "unknown"] {
        let machine = Machine::new(&[])?;
        let agent = Agent::start(&machine, "claude", &prompt(session))?;
        assert_eq!(agent.result(0)?, "");
        assert!(
            !machine
                .0
                .path()
                .join("state/cargo-courier/mailboxes")
                .try_exists()?
        );
    }
    Ok(())
}

#[test]
fn invalid_json_and_extra_arguments_report_the_cause_once() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    let path = machine.0.path().join("input");
    let valid = prompt("unknown").to_string();
    for (words, input, cause) in [
        (&["hook"][..], "{", "invalid hook JSON"),
        (&["hook", "extra"], valid.as_str(), "extra"),
    ] {
        fs::write(&path, input)?;
        let output = machine.command(words).stdin(File::open(&path)?).output()?;
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert_eq!(output.stdout, [] as [u8; 0]);
        let error = String::from_utf8_lossy(&output.stderr);
        assert_eq!(error.lines().count(), 1);
        assert!(error.contains(cause), "{error}");
    }
    Ok(())
}

#[test]
fn only_claude_can_wait_without_settings() -> io::Result<()> {
    for (name, session, id, family, caller) in [
        ("claude", READER, INBOX, "session", "reader"),
        ("codex", SENDER, CODEX_INBOX, "codex", "writer"),
    ] {
        let machine = Machine::new(&[("size.short.seconds=30\n", "")])?;
        let folder = mailbox(&machine, id);
        fs::create_dir_all(&folder)?;
        fs::write(folder.join("signaled"), "old\n")?;
        let agent = Agent::start(&machine, name, &prompt(session))?;
        let error = if name == "claude" {
            agent.verify_claude()?;
            assert!(!mailbox(&machine, INBOX).join("quiet-until").try_exists()?);
            fs::read_to_string(machine.0.path().join("err"))?
        } else {
            agent.result(1)?
        };
        assert_eq!(error.lines().count(), 1);
        assert!(error.contains("size.short.seconds"));
        assert_eq!(fs::read(folder.join("signaled"))?, [] as [u8; 0]);
        assert!(
            machine
                .0
                .path()
                .join("state/cargo-courier/settings-notice")
                .try_exists()?
        );
        let notices =
            fs::read_dir(mailbox(&machine, DUTY).join("new"))?.collect::<io::Result<Vec<_>>>()?;
        assert_eq!(notices.len(), 1);
        let mail: Value = serde_json::from_slice(&fs::read(notices[0].path())?)?;
        let sender = format!("cargo-courier, started by {caller}");
        let native = format!("{family}:{session}");
        assert_eq!(mail["from"]["name"], sender);
        assert_eq!(mail["from"]["identity"]["native_id"], native);
    }
    Ok(())
}

#[test]
fn prompt_files_never_follow_links() -> io::Result<()> {
    for name in ["quiet-until", ".quiet-until", "signaled"] {
        let machine = Machine::new(&[])?;
        let folder = mailbox(&machine, INBOX);
        fs::create_dir_all(&folder)?;
        let target = folder.join("target");
        fs::write(&target, "keep")?;
        symlink(&target, folder.join(name))?;
        if name != "signaled" {
            fs::write(folder.join("signaled"), "old\n")?;
        }
        let agent = Agent::start(&machine, "claude", &prompt(READER))?;
        agent.verify_claude()?;
        assert_eq!(fs::read_to_string(target)?, "keep");
        assert_eq!(fs::read(folder.join("signaled"))?, [] as [u8; 0]);
        assert_eq!(
            fs::read_to_string(machine.0.path().join("err"))?
                .lines()
                .count(),
            usize::from(name == ".quiet-until")
        );
    }
    Ok(())
}
