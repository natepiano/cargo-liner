//! Run the hook under a named agent in a private home.

#![cfg(target_os = "linux")]

#[path = "support/until.rs"]
mod condition;
#[path = "support/machine.rs"]
mod machine;

use std::fs;
use std::fs::File;
use std::io;
use std::io::BufRead;
use std::io::BufReader;
use std::io::Write;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::path::PathBuf;
use std::process::Child;
use std::process::Stdio;
use std::sync::Mutex;
use std::sync::MutexGuard;
use std::sync::PoisonError;

use machine::INBOX;
use machine::Machine;
use machine::READER;
use machine::SENDER;
use rustix::event;
use rustix::event::PollFd;
use rustix::event::PollFlags;
use rustix::io::Errno;
use rustix::process;
use rustix::process::Flock;
use rustix::process::FlockType;
use rustix::process::Pid;
use rustix::process::PidfdFlags;
use rustix::process::Signal;
use rustix::process::WaitId;
use rustix::process::WaitIdOptions;
use rustix::process::WaitOptions;
use serde_json::Value;
use serde_json::json;

const SIGNAL: &str = "1 message waits for you from other agents of your user. Run this shell command now: cargo-courier read\n";
const CODEX_INBOX: &str = "s00000000001";
const DUTY: &str = "s00000000005";
const URGENT: &str = "1-urgent-01900000-0000-7000-8000-00000000000b";
const OTHER: &str = "2-urgent-01900000-0000-7000-8000-00000000000c";

// The subreaper belongs to the whole test process. Only one test can own its children.
fn own_children() -> MutexGuard<'static, ()> {
    static CHILDREN: Mutex<()> = Mutex::new(());
    CHILDREN.lock().unwrap_or_else(PoisonError::into_inner)
}

enum Hook {
    Starting,
    Running(OwnedFd),
}

struct Agent<'a> {
    hook:  Hook,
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
        let mut hook = machine.program(&shell);
        // Claude has no ID in the environment. Codex inherits the Claude ID.
        if name == "claude" {
            hook.env_remove("CLAUDE_CODE_SESSION_ID");
        }
        let child = hook
            .env("CODEX_HOME", root.join("account"))
            .env("PATH", root.join("bin"))
            .args([
                "-c",
                r#"
while :; do
: >pid || exit 1
./codex-code-mode -c '/bin/sh -c "$1" "$0"; exit $?' "$0" '
echo $$
echo $$ >pid
read -r ready || exit 1
exec "$0" hook <input >out 2>err
' 2>/dev/null
echo $? >status
[ -s pid ] || exit 1
read -r next || break
done
"#,
            ])
            .arg(env!("CARGO_BIN_EXE_cargo-courier"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut agent = Self {
            hook: Hook::Starting,
            child,
            root,
        };
        agent.release_hook()?;
        let path = format!("/proc/{}/status", agent.child.id());
        let expected = format!("Name:\t{name}");
        let mut status = Ok(String::new());
        // spawn() can return before Linux sets the new process name.
        condition::until(|| {
            status = fs::read_to_string(&path);
            let old_name = status
                .as_ref()
                .is_ok_and(|text| text.lines().next() != Some(expected.as_str()));
            (!old_name).then_some(())
        });
        assert_eq!(status?.lines().next(), Some(expected.as_str()));
        Ok(agent)
    }

    // The child waits for input before exec. Its descriptor stays valid across exec.
    fn release_hook(&mut self) -> io::Result<()> {
        let output = self
            .child
            .stdout
            .as_mut()
            .ok_or_else(|| io::Error::other("missing hook PID"))?;
        let mut line = String::new();
        if BufReader::new(output).read_line(&mut line)? == 0 {
            return Err(io::Error::other("hook wrapper exited without a PID"));
        }
        let raw = line.trim().parse::<i32>().map_err(io::Error::other)?;
        let pid = Pid::from_raw(raw).ok_or_else(|| io::Error::other("invalid hook PID"))?;
        self.hook = Hook::Running(process::pidfd_open(pid, PidfdFlags::empty())?);
        self.child
            .stdin
            .as_mut()
            .ok_or_else(|| io::Error::other("missing agent input"))?
            .write_all(b"ready\n")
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

    fn waiter(&self, id: &str) -> Pid { condition::until(|| self.holder(id)) }

    fn verify_claude(&self) -> io::Result<()> {
        let pid = self.waiter(INBOX).as_raw_nonzero();
        let hook = fs::read_to_string(self.root.join("pid"))?
            .trim()
            .parse::<i32>()
            .map_err(io::Error::other)?;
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
            .write_all(b"again\n")?;
        self.release_hook()
    }

    fn result(&self, expected: u8) -> io::Result<String> {
        // The shell writes the status only after it collects the hook.
        let code = condition::until(|| {
            fs::read_to_string(self.root.join("status"))
                .ok()?
                .trim()
                .parse::<u8>()
                .ok()
        });
        let error = fs::read_to_string(self.root.join("err"))?;
        assert_eq!(code, expected, "{error}");
        assert_eq!(fs::read(self.root.join("out"))?, [] as [u8; 0]);
        Ok(error)
    }
}

impl Drop for Agent<'_> {
    fn drop(&mut self) {
        // The hook can become the Claude waiter. A descriptor cannot signal a reused PID.
        if let Hook::Running(fd) = &self.hook {
            let _ = process::pidfd_send_signal(fd, Signal::KILL);
            // The kernel transfers any detached waiter to us when the hook exits.
            let mut hook = [PollFd::new(fd, PollFlags::IN)];
            while matches!(event::poll(&mut hook, None), Err(Errno::INTR)) {}
        }
        // Only an adopted Codex waiter can still be our live child here.
        if let Some(pid) = self.holder(CODEX_INBOX)
            && matches!(process::waitpid(Some(pid), WaitOptions::NOHANG), Ok(None))
        {
            let _ = process::kill_process(pid, Signal::KILL);
        }
        drop(self.child.stdin.take());
        let _ = self.child.wait();
        // Collect short-lived duplicate waiters and any recorder that lost its parent.
        while matches!(
            process::waitid(WaitId::All, WaitIdOptions::EXITED),
            Ok(Some(_)) | Err(Errno::INTR)
        ) {}
    }
}

fn prompt(session: &str) -> Value {
    json!({"hook_event_name":"UserPromptSubmit", "session_id":session, "prompt":"continue"})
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
    let _children = own_children();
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
        assert_eq!(
            fs::read_to_string(folder.join("turn"))?.trim(),
            agent.child.id().to_string()
        );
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
    let _children = own_children();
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
fn stop_signals_unread_mail_only_once_more() -> io::Result<()> {
    let _children = own_children();
    let input = json!({"hook_event_name":"Stop","session_id":READER});
    for unread in [true, false] {
        let machine = Machine::new(&[])?;
        let folder = mailbox(&machine, INBOX);
        fs::create_dir_all(folder.join("new"))?;
        let path = folder.join("signaled");
        fs::write(&path, format!("{URGENT}\n"))?;
        let original = fs::metadata(&path)?.ino();
        if unread {
            fs::write(folder.join("new").join(URGENT), "")?;
        }
        let mut agent = Agent::start(&machine, "claude", &input)?;
        if unread {
            assert_eq!(agent.result(2)?, SIGNAL);
            assert_eq!(fs::read_to_string(&path)?, format!("{URGENT} twice\n"));
            agent.repeat()?;
        }
        agent.waiter(INBOX);
        if unread {
            assert_eq!(fs::read_to_string(&path)?, format!("{URGENT} twice\n"));
        } else {
            assert_eq!(fs::metadata(&path)?.ino(), original);
            assert_eq!(fs::read_to_string(&path)?, format!("{URGENT}\n"));
        }
        assert_eq!(fs::read_to_string(agent.root.join("err"))?, "");
        let pending = folder.join("pending");
        fs::write(&pending, "")?;
        fs::rename(pending, folder.join("new").join(OTHER))?;
        assert_eq!(agent.result(2)?, SIGNAL);
        let names = fs::read_to_string(&path)?;
        assert!(names.lines().any(|line| line == OTHER));
        assert_eq!(names.contains(URGENT), unread);
    }
    Ok(())
}

#[test]
fn one_read_per_signal_drains_all_urgent_batches() -> io::Result<()> {
    let _children = own_children();
    let machine = Machine::new(&[
        ("body_bytes=4096", "body_bytes=16384"),
        ("batch.bytes=32768", "batch.bytes=40000"),
        ("urgent_bytes=65536", "urgent_bytes=131072"),
    ])?;
    let bodies = ["a", "b", "c", "d", "e"].map(|letter| letter.repeat(16_384));
    for body in &bodies {
        let sent = machine
            .command(&["send", "--to", "reader", "--urgent", "--text", body])
            .output()?;
        assert!(sent.status.success(), "{sent:?}");
    }
    let folder = mailbox(&machine, INBOX);
    let new = folder.join("new");
    let stop = json!({"hook_event_name":"Stop","session_id":READER});
    let mut agent = Agent::start(&machine, "claude", &stop)?;
    let mut printed = String::new();
    // The byte limit fits two messages. Each Stop starts the next waiter.
    for remaining in [5, 3, 1] {
        let signal = agent.result(2)?;
        let prefix = format!("{remaining} message");
        assert!(signal.starts_with(&prefix), "{signal}");
        let read = machine.command(&["read"]).output()?;
        assert!(read.status.success(), "{read:?}");
        assert!(read.stderr.is_empty(), "{read:?}");
        printed.push_str(&String::from_utf8_lossy(&read.stdout));
        agent.repeat()?;
    }
    for body in &bodies {
        assert_eq!(printed.matches(body.as_str()).count(), 1);
    }
    assert_eq!(fs::read_dir(&new)?.count(), 0);
    agent.waiter(INBOX);
    let pending = folder.join("pending");
    fs::write(&pending, "")?;
    fs::rename(pending, new.join(URGENT))?;
    assert_eq!(agent.result(2)?, SIGNAL);
    Ok(())
}

#[test]
fn session_start_signals_unread_urgent_mail_again() -> io::Result<()> {
    let _children = own_children();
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

fn install_recorder(root: &Path) -> io::Result<()> {
    fs::create_dir(root.join("bin"))?;
    let recorder = root.join("bin/codex");
    fs::write(
        &recorder,
        r#"#!/bin/sh
printf '%s|%s|%s|%s|%s|%s\n' "$PPID" "$1" "$2" "$3" "$4" "$5" >> "$HOME/log"
"#,
    )?;
    fs::set_permissions(recorder, fs::Permissions::from_mode(0o700))
}

#[test]
fn codex_defers_startup_resume_and_clear_to_the_first_prompt() -> io::Result<()> {
    let _children = own_children();
    for (source, text) in [
        ("startup", "continue"),
        ("resume", "continue"),
        ("clear", "continue"),
        ("startup", SIGNAL),
    ] {
        let machine = Machine::new(&[])?;
        let root = machine.0.path();
        install_recorder(root)?;
        let folder = mailbox(&machine, CODEX_INBOX);
        fs::create_dir_all(folder.join("new"))?;
        fs::write(folder.join("new").join(URGENT), "")?;
        let path = folder.join("signaled");
        let names = format!("{URGENT}\n");
        fs::write(&path, &names)?;
        let original = fs::metadata(&path)?.ino();
        let input = json!({"hook_event_name":"SessionStart","session_id":SENDER,"source":source});
        let mut agent = Agent::start(&machine, "codex", &input)?;
        assert_eq!(agent.result(0)?, "");
        assert_eq!(agent.holder(CODEX_INBOX), None);
        assert_eq!(fs::metadata(&path)?.ino(), original);
        assert_eq!(fs::read_to_string(&path)?, names);

        let mut next = prompt(SENDER);
        next["prompt"] = json!(text);
        fs::write(root.join("input"), next.to_string())?;
        agent.repeat()?;
        assert_eq!(agent.result(0)?, "");
        let pid = agent.waiter(CODEX_INBOX).as_raw_nonzero();
        if text == SIGNAL {
            assert_eq!(fs::metadata(&path)?.ino(), original);
        } else {
            let log = condition::until(|| {
                let log = fs::read_to_string(root.join("log")).ok()?;
                log.ends_with('\n').then_some(log)
            });
            let expected = format!("{pid}|queue|--thread|{SENDER}|--message|{SIGNAL}");
            assert_eq!(log, expected);
            signal_lock_released(root)?;
        }
        assert_eq!(fs::read_to_string(&path)?, names);
    }
    Ok(())
}

#[test]
fn claude_prompt_resets_signals_and_starts_a_waiter_after_a_turn_error() -> io::Result<()> {
    let _children = own_children();
    let machine = Machine::new(&[])?;
    let folder = mailbox(&machine, INBOX);
    fs::create_dir_all(folder.join("turn"))?;
    let path = folder.join("signaled");
    fs::write(&path, "old\n")?;
    let agent = Agent::start(&machine, "claude", &prompt(READER))?;
    agent.verify_claude()?;
    let error = fs::read_to_string(machine.0.path().join("err"))?;
    assert_eq!(error.lines().count(), 1);
    assert!(error.contains("/turn"), "{error}");
    assert_eq!(fs::read(path)?, [] as [u8; 0]);
    Ok(())
}

#[test]
fn codex_stop_starts_a_waiter_without_renewing_signals_after_a_turn_error() -> io::Result<()> {
    let _children = own_children();
    let machine = Machine::new(&[])?;
    let folder = mailbox(&machine, CODEX_INBOX);
    fs::create_dir_all(folder.join("turn"))?;
    fs::create_dir(folder.join("new"))?;
    fs::write(folder.join("new").join(URGENT), "")?;
    let path = folder.join("signaled");
    fs::write(&path, format!("{URGENT}\n"))?;
    let original = path.metadata()?.ino();
    let input = json!({"hook_event_name":"Stop","session_id":SENDER});
    let agent = Agent::start(&machine, "codex", &input)?;
    let error = agent.result(0)?;
    assert_eq!(error.lines().count(), 1);
    assert!(error.contains("/turn"), "{error}");
    agent.waiter(CODEX_INBOX);
    assert_eq!(path.metadata()?.ino(), original);
    Ok(())
}

#[test]
fn codex_stop_starts_a_missing_waiter_and_preserves_signals() -> io::Result<()> {
    let _children = own_children();
    let machine = Machine::new(&[])?;
    let folder = mailbox(&machine, CODEX_INBOX);
    fs::create_dir_all(folder.join("new"))?;
    fs::write(folder.join("new").join(URGENT), "")?;
    let path = folder.join("signaled");
    let names = format!("{URGENT}\n");
    fs::write(&path, &names)?;
    let original = path.metadata()?.ino();
    fs::write(folder.join("turn"), "123")?;
    let input = json!({"hook_event_name":"Stop","session_id":SENDER});
    let agent = Agent::start(&machine, "codex", &input)?;
    assert_eq!(agent.result(0)?, "");
    agent.waiter(CODEX_INBOX);
    assert_eq!(folder.join("turn").metadata()?.len(), 0);
    assert_ne!(path.metadata()?.ino(), original);
    assert_eq!(fs::read_to_string(path)?, names);
    Ok(())
}

fn recorded_signals(root: &Path, count: usize) -> String {
    // The recorder creates the log during the first signal. Wait for a complete line.
    condition::until(|| {
        let text = fs::read_to_string(root.join("log")).ok()?;
        (text.ends_with('\n') && text.lines().count() >= count).then_some(text)
    })
}

fn signal_lock_released(root: &Path) -> io::Result<()> {
    // The waiter releases this lock after it collects the recorder.
    let lock = File::open(root.join("state/cargo-courier/codex-signal.lock"))?;
    condition::until(|| match lock.try_lock() {
        Ok(()) => Some(Ok(())),
        Err(fs::TryLockError::WouldBlock) => None,
        Err(fs::TryLockError::Error(error)) => Some(Err(error)),
    })?;
    drop(lock);
    Ok(())
}

#[test]
fn codex_signals_both_kept_messages_when_the_pause_ends() -> io::Result<()> {
    let _children = own_children();
    let machine = Machine::new(&[("batch.messages=8", "batch.messages=1")])?;
    let root = machine.0.path();
    let folder = mailbox(&machine, CODEX_INBOX);
    let new = folder.join("new");
    for body in ["first", "second"] {
        let sent = machine
            .command(&["send", "--to", "writer", "--text", body])
            .env_remove("CODEX_THREAD_ID")
            .output()?;
        assert!(sent.status.success(), "{sent:?}");
    }
    // Make both messages due before the first scan.
    let entries = fs::read_dir(&new)?.collect::<io::Result<Vec<_>>>()?;
    for entry in entries {
        let name = entry.file_name();
        let (_, suffix) = name
            .to_str()
            .and_then(|name| name.split_once('-'))
            .ok_or_else(|| io::Error::other("invalid mail name"))?;
        fs::rename(entry.path(), new.join(format!("1-{suffix}")))?;
    }
    install_recorder(root)?;
    let input = json!({"hook_event_name":"SessionStart","session_id":SENDER});
    let mut agent = Agent::start(&machine, "codex", &input)?;
    assert_eq!(agent.result(0)?, "");
    let pid = agent.waiter(CODEX_INBOX).as_raw_nonzero();
    let prefix = format!("{pid}|queue|--thread|{SENDER}|--message|");
    let two = SIGNAL.replace("1 message waits", "2 messages wait");
    let first = format!("{prefix}{two}");
    assert_eq!(recorded_signals(root, 1), first);
    signal_lock_released(root)?;

    let staff = root.join("staff.json");
    let original = fs::read(&staff)?;
    let mut paused: Value = serde_json::from_slice(&original)?;
    paused["rows"][0]["paused"] = json!({});
    let pending = root.join("pending");
    fs::write(&pending, paused.to_string())?;
    fs::rename(&pending, &staff)?;
    let read = machine
        .command(&["read"])
        .env_remove("CLAUDE_CODE_SESSION_ID")
        .env("CODEX_THREAD_ID", SENDER)
        .output()?;
    assert!(read.status.success(), "{read:?}");
    assert!(read.stderr.is_empty(), "{read:?}");
    assert_eq!(
        read.stdout,
        b"No due mail.\n2 messages wait for the end of the pause.\n"
    );
    assert_eq!(fs::read_dir(&new)?.count(), 2);
    // The third watch proves the waiter saw the pause after the reset.
    condition::until(|| {
        let files = fs::read_dir(format!("/proc/{pid}/fdinfo")).ok()?;
        files.flatten().find_map(|file| {
            let info = fs::read_to_string(file.path()).ok()?;
            (info.matches("inotify wd:").count() == 3).then_some(())
        })
    });
    let signaled = folder.join("signaled");
    assert_eq!(fs::read_to_string(&signaled)?, "");
    assert_eq!(fs::read_to_string(root.join("log"))?, first);

    let tool = json!({"hook_event_name":"PostToolUse","session_id":SENDER});
    fs::write(root.join("input"), tool.to_string())?;
    agent.repeat()?;
    assert_eq!(agent.result(0)?, "");
    assert_eq!(fs::read_dir(&new)?.count(), 2);

    fs::write(&pending, original)?;
    fs::rename(pending, staff)?;
    let both = recorded_signals(root, 2);
    assert_eq!(both, format!("{first}{first}"));
    signal_lock_released(root)?;
    assert_eq!(fs::read_to_string(root.join("log"))?, both);
    let records = fs::read_to_string(signaled)?;
    assert_eq!(records.lines().count(), 2);
    assert!(records.lines().all(|name| new.join(name).is_file()));
    Ok(())
}

#[test]
fn session_start_wakes_the_live_codex_waiter() -> io::Result<()> {
    let _children = own_children();
    let machine = Machine::new(&[])?;
    let root = machine.0.path();
    let folder = mailbox(&machine, CODEX_INBOX);
    fs::create_dir_all(folder.join("new"))?;
    fs::write(folder.join("new").join(URGENT), "")?;
    install_recorder(root)?;
    let input = json!({"hook_event_name":"SessionStart","session_id":SENDER});
    let mut agent = Agent::start(&machine, "codex", &input)?;
    assert_eq!(agent.result(0)?, "");
    let waiter = agent.waiter(CODEX_INBOX);
    let pid = waiter.as_raw_nonzero();
    let line = format!("{pid}|queue|--thread|{SENDER}|--message|{SIGNAL}");
    for count in 1..=2 {
        if count == 2 {
            agent.repeat()?;
            assert_eq!(agent.result(0)?, "");
        }
        recorded_signals(root, count);
        signal_lock_released(root)?;
        assert_eq!(
            fs::read_to_string(folder.join("signaled"))?,
            format!("{URGENT}\n")
        );
        // The waiter must consume its own rename before the next SessionStart.
        let stat = format!("/proc/{pid}/stat");
        condition::until(|| {
            // Retry if the process changes state during the read.
            let state = fs::read_to_string(&stat).ok()?;
            state.rsplit_once(')')?.1.starts_with(" S ").then_some(())
        });
        assert_eq!(fs::read_to_string(root.join("log"))?, line.repeat(count));
        assert_eq!(agent.holder(CODEX_INBOX), Some(waiter));
    }
    assert!(!folder.join("quiet-until").try_exists()?);
    Ok(())
}

#[test]
fn codex_waiter_follows_the_agent_after_the_hook_exits() -> io::Result<()> {
    let _children = own_children();
    let machine = Machine::new(&[])?;
    let mut agent = Agent::start(&machine, "codex", &prompt(SENDER))?;
    assert_eq!(agent.result(0)?, "");
    let waiter = agent.waiter(CODEX_INBOX);
    assert_eq!(
        fs::read_to_string(mailbox(&machine, CODEX_INBOX).join("turn"))?.trim(),
        agent.child.id().to_string()
    );
    let end = process::pidfd_open(waiter, PidfdFlags::empty())?;
    let args = fs::read_to_string(format!("/proc/{}/cmdline", waiter.as_raw_nonzero()))?;
    assert!(args.ends_with(&format!(
        "\0wait\0codex\0s00000000001\0{}\0{}\0{}\0",
        agent.child.id(),
        3_600_000,
        7_200_000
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
    let exits = event::poll(&mut [PollFd::new(&end, PollFlags::IN)], None)?;
    process::waitpid(Some(waiter), WaitOptions::empty())?;
    assert_eq!(exits, 1);
    Ok(())
}

#[test]
fn worker_prompts_mark_a_live_turn_and_unknown_sessions_create_no_mailbox() -> io::Result<()> {
    let _children = own_children();
    for session in ["00000000-0000-4000-8000-000000000003", "unknown"] {
        let machine = Machine::new(&[])?;
        let agent = Agent::start(&machine, "claude", &prompt(session))?;
        assert_eq!(agent.result(0)?, "");
        if session == "unknown" {
            assert!(
                !machine
                    .0
                    .path()
                    .join("state/cargo-courier/mailboxes")
                    .try_exists()?
            );
        } else {
            let folder = mailbox(&machine, "s00000000003");
            assert_eq!(
                fs::read_to_string(folder.join("turn"))?.trim(),
                agent.child.id().to_string()
            );
            let output = machine
                .command(&["send", "--to", "worker:reader/helper", "--text", "draft"])
                .output()?;
            assert!(output.status.success(), "{output:?}");
            assert!(!output.stdout.ends_with(b", not in a turn\n"));
            assert!(!folder.join("waiter.lock").try_exists()?);
            assert!(!mailbox(&machine, INBOX).try_exists()?);
        }
    }
    Ok(())
}

#[test]
fn invalid_json_and_extra_arguments_report_the_cause_once() -> io::Result<()> {
    let _children = own_children();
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
    let _children = own_children();
    for (name, session, id, family, caller) in [
        ("claude", READER, INBOX, "session", "reader"),
        ("codex", SENDER, CODEX_INBOX, "codex", "writer"),
    ] {
        let machine = Machine::new(&[("size.short.seconds=3600\n", "")])?;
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
    let _children = own_children();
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
