//! Worker delivery through the executable and a temporary agent process.

#![cfg(target_os = "linux")]

mod support;

use std::fs;
use std::fs::File;
use std::io::Error;
use std::io::Result as IoResult;
use std::os::unix::fs as unix_fs;
use std::path::PathBuf;
use std::process;
use std::process::Command;
use std::process::Output;
use std::process::Stdio;
use std::sync::Barrier;
use std::thread;

use jiff::Timestamp;
use serde_json::Value;
use serde_json::json;
use support::machine::INBOX;
use support::machine::Machine;
use support::machine::READER;
use support::machine::SENDER;

const WORKER: &str = "s00000000003";
const SESSION: &str = "00000000-0000-4000-8000-000000000003";
const SIBLING: &str = "00000000-0000-4000-8000-000000000008";
const ADDRESS: &str = "worker:reader/helper";

struct Worker {
    machine: Machine,
    shell:   PathBuf,
}

impl Worker {
    fn new(family: &str) -> IoResult<Self> {
        let machine = Machine::new(&[("body_bytes=4096", "body_bytes=16384")])?;
        let root = machine.0.path();
        let path = root.join("staff.json");
        let mut staff: Value = serde_json::from_slice(&fs::read(&path)?)?;
        let rows = staff["rows"]
            .as_array_mut()
            .ok_or_else(|| Error::other("missing rows"))?;
        rows[2]["home"] = json!(root.join(format!(".{family}")));
        if family == "codex" {
            rows[2]["kind"] = json!("test_worker");
        }
        let mut other = rows[2].clone();
        other["id"] = json!("s00000000010");
        other["parent"] = json!("s00000000001");
        other["current_session"] = json!("other");
        rows.push(other);
        fs::write(path, staff.to_string())?;
        let shell = root.join("agent").join(family);
        fs::create_dir(root.join("agent"))?;
        unix_fs::symlink("/bin/sh", &shell)?;
        Ok(Self { machine, shell })
    }

    fn hook(&self, input: &Value) -> IoResult<Command> {
        let mut agent = self.machine.program(&self.shell);
        agent
            .args(["-c", r#""$0" hook; exit $?"#])
            .arg(env!("CARGO_BIN_EXE_cargo-courier"))
            .stdin(support::body_pipe(input.to_string().as_bytes())?)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        Ok(agent)
    }

    fn event(&self, event: &str) -> IoResult<Output> {
        let output = self.hook(&input(event))?.output()?;
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stderr, [] as [u8; 0], "{output:?}");
        Ok(output)
    }

    fn new_mail(&self, owner: &str) -> IoResult<Vec<PathBuf>> {
        support::entries(&self.machine.mailbox(owner).join("new"))
    }

    fn director_send(&self, body: &str) -> IoResult<Output> {
        self.machine
            .send("helper", body)
            .env_remove("CODEX_THREAD_ID")
            .output()
    }
}

fn input(event: &str) -> Value {
    json!({"hook_event_name": event, "session_id": SESSION, "prompt": "continue"})
}

fn context(output: &Output, event: &str) -> IoResult<String> {
    assert!(output.status.success(), "{output:?}");
    assert!(output.stdout.len() <= 10_000);
    let response: Value = serde_json::from_slice(&output.stdout)?;
    let hook = &response["hookSpecificOutput"];
    assert_eq!(hook["hookEventName"], event);
    let text = hook["additionalContext"]
        .as_str()
        .ok_or_else(|| Error::other("no context"))?;
    assert!(text.starts_with("Mail from other agents of your user:\n\n"));
    Ok(text.to_owned())
}

#[test]
fn addresses_select_the_worker_and_idle_notices_keep_priority() -> IoResult<()> {
    for (family, prefix) in [("claude", "session"), ("codex", "codex")] {
        let worker = Worker::new(family)?;
        let machine = &worker.machine;
        let output = worker.director_send("first")?;
        let first = support::saved(&output)?;
        assert!(output.stdout.ends_with(b", not in a turn\n"));
        assert!(!machine.mailbox(INBOX).try_exists()?);
        let initial = worker.new_mail(WORKER)?;
        let mail: Value = serde_json::from_slice(&fs::read(&initial[0])?)?;
        let sent = mail["sent_at"]
            .as_str()
            .ok_or_else(|| Error::other("missing send time"))?
            .parse::<Timestamp>()
            .map_err(Error::other)?;
        assert!(initial[0].ends_with(format!("{}-routine-{first}", sent.as_millisecond())));
        let conversation = format!("{prefix}:{SESSION}");
        let sibling = machine
            .send("helper", "second")
            .env_remove("CODEX_THREAD_ID")
            .env("CLAUDE_CODE_SESSION_ID", SIBLING)
            .output()?;
        let second = support::saved(&sibling)?;
        for address in [ADDRESS, "staff:s00000000003", &conversation] {
            let output = machine.send(address, address).arg("--urgent").output()?;
            support::saved(&output)?;
            assert_eq!(output.stderr, [] as [u8; 0], "{output:?}");
            assert!(output.stdout.ends_with(b", not in a turn\n"));
        }
        assert_eq!(worker.new_mail(WORKER)?.len(), 5);
        let paths = worker.new_mail(INBOX)?;
        assert_eq!(paths.len(), 4);
        let mut urgent = 0;
        for file in paths {
            let notice: Value = serde_json::from_slice(&fs::read(file)?)?;
            if notice["priority"] == "urgent" {
                urgent += 1;
                assert_eq!(
                    notice["from"]["identity"]["native_id"],
                    format!("codex:{SENDER}")
                );
            } else {
                assert!(notice["body"].to_string().contains(&second));
            }
        }
        assert_eq!(urgent, 3);
        let event = "UserPromptSubmit";
        let text = context(&worker.event(event)?, event)?;
        assert!(text.contains(&first) && text.contains(&second));
        assert_eq!(worker.new_mail(WORKER)?, [] as [PathBuf; 0]);
        let folder = machine.mailbox(WORKER);
        assert!(!folder.join("waiter.lock").try_exists()?);
        assert!(!folder.join("signaled").try_exists()?);
        assert!(folder.join("turn").try_exists()?);
        let output = machine.send(ADDRESS, "after exit").output()?;
        support::saved(&output)?;
        assert!(output.stdout.ends_with(b", not in a turn\n"));
        assert_eq!(worker.new_mail(INBOX)?.len(), 5);
        assert_eq!(worker.event("Stop")?.stdout, [] as [u8; 0]);
        assert_eq!(fs::metadata(folder.join("turn"))?.len(), 0);
        assert_eq!(worker.new_mail(INBOX)?.len(), 5);
    }
    Ok(())
}

#[test]
fn a_paused_worker_gets_routine_mail_from_read_and_the_hook() -> IoResult<()> {
    let worker = Worker::new("claude")?;
    let machine = &worker.machine;
    let path = machine.0.path().join("staff.json");
    let mut staff: Value = serde_json::from_slice(&fs::read(&path)?)?;
    staff["rows"][2]["paused"] = json!({});
    fs::write(&path, staff.to_string())?;
    let output = machine
        .send(ADDRESS, "routine")
        .env_remove("CODEX_THREAD_ID")
        .arg("--during-pause")
        .output()?;
    let id = support::saved(&output)?;
    let files = worker.new_mail(WORKER)?;
    assert_eq!(files.len(), 1);
    let mail: Value = serde_json::from_slice(&fs::read(&files[0])?)?;
    assert_eq!(mail["priority"], "routine");
    let read = machine
        .command(&["read"])
        .env("CLAUDE_CODE_SESSION_ID", SESSION)
        .output()?;
    assert!(read.status.success(), "{read:?}");
    let text = String::from_utf8_lossy(&read.stdout);
    assert!(text.contains(&id), "{text}");
    assert!(!text.contains("end of the pause"), "{text}");

    let first = support::saved(&worker.director_send("first")?)?;
    let second = support::saved(&worker.director_send("URGENT: second")?)?;
    let event = "UserPromptSubmit";
    let text = context(&worker.event(event)?, event)?;
    assert!(text.contains(&first) && text.contains(&second), "{text}");
    assert!(!text.contains("end of the pause"), "{text}");
    assert_eq!(worker.new_mail(WORKER)?, [] as [PathBuf; 0]);

    for (pause, text) in [(json!({}), "paused worker"), (Value::Null, "active worker")] {
        staff["rows"][2]["paused"] = pause;
        fs::write(&path, staff.to_string())?;
        let urgent = || {
            machine
                .send(ADDRESS, text)
                .env_remove("CODEX_THREAD_ID")
                .args(["--urgent", "--during-pause"])
                .output()
        };
        support::saved(&urgent()?)?;
        support::saved(&urgent()?)?;
        let before = machine.snapshot()?;
        let third = urgent()?;
        assert_eq!(third.status.code(), Some(3), "{third:?}");
        assert!(third.stdout.starts_with(b"HELD: "), "{third:?}");
        assert_eq!(machine.snapshot()?, before);
    }
    Ok(())
}

#[test]
fn worker_program_mail_skips_only_the_notice_for_its_own_worker() -> IoResult<()> {
    enum Starter {
        Recipient,
        Sibling,
        Unknown,
    }

    let send = |worker: &Worker, starter: Starter| {
        let mut command = worker.machine.send(ADDRESS, "result");
        command
            .args(["--program", "detached-runs"])
            .env_remove("CODEX_THREAD_ID");
        match starter {
            Starter::Recipient => command.env("CLAUDE_CODE_SESSION_ID", SESSION),
            Starter::Sibling => command.env("CLAUDE_CODE_SESSION_ID", SIBLING),
            Starter::Unknown => command.env_remove("CLAUDE_CODE_SESSION_ID"),
        };
        command.output()
    };
    for (starter, notify) in [
        (Starter::Recipient, false),
        (Starter::Sibling, true),
        (Starter::Unknown, true),
    ] {
        let worker = Worker::new("claude")?;
        let output = send(&worker, starter)?;
        let id = support::saved(&output)?;
        assert!(output.stdout.ends_with(b", not in a turn\n"));
        let pending = worker.new_mail(WORKER)?;
        assert_eq!(pending.len(), 1);
        let check_notices = || -> IoResult<()> {
            if notify {
                let notices = worker.new_mail(INBOX)?;
                assert_eq!(notices.len(), 1);
                assert!(fs::read_to_string(&notices[0])?.contains(&id));
            } else {
                assert!(!worker.machine.mailbox(INBOX).try_exists()?);
            }
            Ok(())
        };
        check_notices()?;
        assert_eq!(worker.event("Stop")?.stdout, [] as [u8; 0]);
        check_notices()?;
        assert_eq!(worker.new_mail(WORKER)?, pending);
        let event = "UserPromptSubmit";
        assert!(context(&worker.event(event)?, event)?.contains(&id));
        assert_eq!(worker.new_mail(WORKER)?, [] as [PathBuf; 0]);
    }

    let worker = Worker::new("claude")?;
    assert_eq!(worker.event("UserPromptSubmit")?.stdout, [] as [u8; 0]);
    let turn = worker.machine.mailbox(WORKER).join("turn");
    fs::write(turn, process::id().to_string())?;
    let own = support::saved(&send(&worker, Starter::Recipient)?)?;
    let other = support::saved(&send(&worker, Starter::Sibling)?)?;
    assert!(!worker.machine.mailbox(INBOX).try_exists()?);
    assert_eq!(worker.event("Stop")?.stdout, [] as [u8; 0]);
    let notices = worker.new_mail(INBOX)?;
    assert_eq!(notices.len(), 1);
    let notice = fs::read_to_string(&notices[0])?;
    assert!(notice.contains(&other));
    assert!(!notice.contains(&own));
    Ok(())
}

#[test]
fn tool_events_report_one_settings_fault_and_deliver_mail_after_repair() -> IoResult<()> {
    let worker = Worker::new("claude")?;
    let id = support::saved(&worker.director_send("draft")?)?;
    let pending = worker.new_mail(WORKER)?;
    assert_eq!(pending.len(), 1);
    let zone = worker.machine.0.path().join("conf/user_zone.conf");
    fs::write(&zone, "zone=Invalid/Zone\n")?;
    for event in ["PostToolUse", "PostToolUseFailure"] {
        let output = worker.hook(&input(event))?.output()?;
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert_eq!(error.lines().count(), 1, "{error}");
        assert!(error.contains("user_zone.conf: zone:"), "{error}");
        assert_eq!(worker.new_mail(WORKER)?, pending);
    }
    let notices = worker.new_mail("s00000000005")?;
    assert_eq!(notices.len(), 1);
    let notice: Value = serde_json::from_slice(&fs::read(&notices[0])?)?;
    assert_eq!(notice["priority"], "urgent");
    assert_eq!(notice["from"]["name"], "cargo-courier, started by helper");
    assert_eq!(
        notice["from"]["identity"]["native_id"],
        format!("session:{SESSION}")
    );
    let mark = worker.machine.state().join("settings-notice");
    assert!(mark.metadata()?.len() > 0);

    fs::write(zone, "zone=UTC\n")?;
    let event = "PostToolUse";
    assert!(context(&worker.event(event)?, event)?.contains(&id));
    assert_eq!(worker.new_mail(WORKER)?, [] as [PathBuf; 0]);
    assert_eq!(mark.metadata()?.len(), 0);
    Ok(())
}

#[test]
fn a_paused_director_gets_routine_notices_at_send_and_stop() -> IoResult<()> {
    for in_turn in [false, true] {
        let worker = Worker::new("claude")?;
        let machine = &worker.machine;
        let path = machine.0.path().join("staff.json");
        let mut staff: Value = serde_json::from_slice(&fs::read(&path)?)?;
        staff["rows"][1]["paused"] = json!({});
        fs::write(path, staff.to_string())?;
        if in_turn {
            worker.event("UserPromptSubmit")?;
            fs::write(
                machine.mailbox(WORKER).join("turn"),
                process::id().to_string(),
            )?;
        }
        let id = support::saved(&machine.send(ADDRESS, "URGENT: change").output()?)?;
        if in_turn {
            assert!(!machine.mailbox(INBOX).try_exists()?);
            worker.event("Stop")?;
        }
        let notices = worker.new_mail(INBOX)?;
        assert_eq!(notices.len(), 1);
        let notice: Value = serde_json::from_slice(&fs::read(&notices[0])?)?;
        assert_eq!(notice["priority"], "routine", "in_turn={in_turn}");
        assert!(notice["body"].to_string().contains(&id));
        let messages = worker.new_mail(WORKER)?;
        assert_eq!(messages.len(), 1);
        let message: Value = serde_json::from_slice(&fs::read(&messages[0])?)?;
        assert_eq!(message["id"], id);
        assert_eq!(message["priority"], "urgent");
    }
    Ok(())
}

#[test]
fn tools_and_stop_respect_helpers_and_unread_mail() -> IoResult<()> {
    for (family, prefix) in [("claude", "session"), ("codex", "codex")] {
        let worker = Worker::new(family)?;
        let machine = &worker.machine;
        let before = machine.snapshot()?;
        for event in ["PostToolUse", "PostToolUseFailure"] {
            assert_eq!(worker.event(event)?.stdout, [] as [u8; 0]);
            let mut member = input(event);
            member["session_id"] = json!(if family == "claude" { READER } else { SENDER });
            let output = worker.hook(&member)?.output()?;
            assert!(output.status.success(), "{output:?}");
            assert_eq!(output.stdout, [] as [u8; 0]);
        }
        assert_eq!(machine.snapshot()?, before);
        assert_eq!(worker.event("UserPromptSubmit")?.stdout, [] as [u8; 0]);
        let turn = machine.mailbox(WORKER).join("turn");
        fs::write(&turn, process::id().to_string())?;
        let output = machine.send(ADDRESS, "URGENT: change").output()?;
        let id = support::saved(&output)?;
        assert!(!output.stdout.ends_with(b", not in a turn\n"));
        assert!(!machine.mailbox(INBOX).try_exists()?);
        let before = machine.snapshot()?;
        for (event, agent_id) in [
            ("PostToolUse", json!("nested")),
            ("PostToolUseFailure", json!("nested")),
            ("UserPromptSubmit", json!("nested")),
            ("Stop", json!("nested")),
            ("Interrupt", json!("nested")),
            ("StopFailure", json!("nested")),
            ("Stop", Value::Null),
        ] {
            let mut request = input(event);
            request["agent_id"] = agent_id;
            let output = worker.hook(&request)?.output()?;
            assert!(output.status.success(), "{output:?}");
            assert_eq!(output.stdout, [] as [u8; 0]);
            if request["agent_id"].is_null() {
                assert_eq!(fs::metadata(&turn)?.len(), 0);
                assert_eq!(worker.new_mail(INBOX)?.len(), 1);
            } else {
                assert_eq!(machine.snapshot()?, before);
            }
        }
        for _ in 0..2 {
            assert_eq!(worker.event("Stop")?.stdout, [] as [u8; 0]);
            assert_eq!(fs::metadata(&turn)?.len(), 0);
            let paths = worker.new_mail(INBOX)?;
            assert_eq!(paths.len(), 1);
            let notice: Value = serde_json::from_slice(&fs::read(&paths[0])?)?;
            assert!(notice["body"].to_string().contains(&id));
            assert_eq!(notice["priority"], "urgent");
            assert_eq!(
                notice["from"]["identity"]["native_id"],
                format!("{prefix}:{SESSION}")
            );
        }
        assert_eq!(worker.new_mail(WORKER)?.len(), 1);
        let event = "PostToolUseFailure";
        assert!(context(&worker.event(event)?, event)?.contains(&id));
        assert_eq!(worker.new_mail(WORKER)?, [] as [PathBuf; 0]);

        check_concurrent_stop(&worker, &id)?;
    }
    Ok(())
}

fn check_concurrent_stop(worker: &Worker, earlier: &str) -> IoResult<()> {
    let machine = &worker.machine;
    let turn = machine.mailbox(WORKER).join("turn");
    fs::write(turn, process::id().to_string())?;
    let pending = support::saved(&machine.send(ADDRESS, "before stop").output()?)?;
    let mut hook_command = worker.hook(&input("Stop"))?;
    let mut send_command = machine.send(ADDRESS, "during stop");
    let barrier = Barrier::new(2);
    let (joined, send_output) = thread::scope(|scope| {
        let task = scope.spawn(|| {
            barrier.wait();
            hook_command.output()
        });
        barrier.wait();
        let delivery = send_command.output();
        (task.join(), delivery)
    });
    let hook_output = joined.map_err(|_| Error::other("stop thread failed"))??;
    assert!(hook_output.status.success(), "{hook_output:?}");
    assert_eq!(hook_output.stdout, [] as [u8; 0]);
    let concurrent = support::saved(&send_output?)?;
    let check_notices = || -> IoResult<()> {
        let notices = worker
            .new_mail(INBOX)?
            .iter()
            .map(fs::read_to_string)
            .collect::<IoResult<Vec<_>>>()?;
        assert_eq!(notices.len(), 3);
        let expected = [earlier, pending.as_str(), concurrent.as_str()];
        for record in &notices {
            assert!(expected.iter().any(|&id| record.contains(id)), "{record}");
        }
        for message in expected {
            assert_eq!(
                notices.iter().filter(|text| text.contains(message)).count(),
                1,
                "{message}"
            );
        }
        Ok(())
    };
    check_notices()?;
    assert_eq!(worker.event("Stop")?.stdout, [] as [u8; 0]);
    check_notices()
}

#[test]
fn escaped_output_fits_and_only_successful_hooks_archive_mail() -> IoResult<()> {
    for family in ["claude", "codex"] {
        let worker = Worker::new(family)?;
        let event = "PostToolUse";
        let body = "\"".repeat(3000);
        let first = support::saved(&worker.director_send(&body)?)?;
        let second = support::saved(&worker.director_send(&body)?)?;
        let output = worker
            .hook(&input(event))?
            .stdout(File::create("/dev/full")?)
            .output()?;
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(String::from_utf8_lossy(&output.stderr).lines().count(), 1);
        assert_eq!(worker.new_mail(WORKER)?.len(), 2);
        let text = context(&worker.event(event)?, event)?;
        assert!(text.contains(&body));
        assert_ne!(text.contains(&first), text.contains(&second));
        assert_eq!(worker.new_mail(WORKER)?.len(), 1);
        let mut command = worker.hook(&input(event))?;
        let left = thread::spawn(move || command.output());
        let right = worker.hook(&input(event))?.output()?;
        let left = left
            .join()
            .map_err(|_| Error::other("hook thread failed"))??;
        assert!(left.status.success() && right.status.success());
        assert_ne!(left.stdout.is_empty(), right.stdout.is_empty());
        let other = if left.stdout.is_empty() { right } else { left };
        let next = context(&other, event)?;
        assert_ne!(text.contains(&first), next.contains(&first));
        assert_eq!(worker.new_mail(WORKER)?, [] as [PathBuf; 0]);
        let large = "\\".repeat(6000);
        let id = support::saved(&worker.director_send(&large)?)?;
        let text = context(&worker.event(event)?, event)?;
        assert!(text.contains(&id) && !text.contains(&large));
        let archive = worker.machine.mailbox(WORKER).join("read");
        let paths = support::entries(&archive)?
            .iter()
            .map(|date| support::entries(date))
            .collect::<IoResult<Vec<_>>>()?;
        assert!(
            paths
                .iter()
                .flatten()
                .any(|path| text.contains(path.to_string_lossy().as_ref())
                    && path.to_string_lossy().ends_with(&id))
        );
    }
    Ok(())
}

#[test]
fn notice_errors_preserve_mail_and_allow_stop() -> IoResult<()> {
    for family in ["claude", "codex"] {
        for missing in [false, true] {
            let worker = Worker::new(family)?;
            let machine = &worker.machine;
            if missing {
                let path = machine.0.path().join("staff.json");
                let mut staff: Value = serde_json::from_slice(&fs::read(&path)?)?;
                staff["rows"][2]["parent"] = json!("s00000000011");
                fs::write(path, staff.to_string())?;
            } else {
                let path = machine.0.path().join("conf/send.conf");
                let config = fs::read_to_string(&path)?;
                fs::write(
                    path,
                    config.replace("routine_messages=16", "routine_messages=1"),
                )?;
                support::saved(&machine.send("reader", "full").output()?)?;
            }
            let output = machine.send("staff:s00000000003", "draft").output()?;
            let id = support::saved(&output)?;
            assert_eq!(String::from_utf8_lossy(&output.stderr).lines().count(), 1);
            let stop = worker.hook(&input("Stop"))?.output()?;
            assert!(stop.status.success(), "{stop:?}");
            assert_eq!(stop.stdout, [] as [u8; 0]);
            assert_eq!(String::from_utf8_lossy(&stop.stderr).lines().count(), 1);
            assert!(!machine.mailbox(WORKER).join("turn").try_exists()?);
            assert_eq!(worker.new_mail(WORKER)?.len(), 1);
            let event = "UserPromptSubmit";
            assert!(context(&worker.event(event)?, event)?.contains(&id));
        }
    }
    Ok(())
}
