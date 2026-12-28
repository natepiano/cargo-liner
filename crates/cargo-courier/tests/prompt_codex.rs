//! Codex prompt holds and the quiet period of routine mail.

#[path = "support/codex_faults.rs"]
mod codex_faults;
#[path = "support/codex_server.rs"]
mod codex_server;
#[path = "support/folder.rs"]
mod folder;
#[path = "support/machine.rs"]
mod machine;
#[path = "support/recorded_machine.rs"]
mod recorded_machine;
#[path = "support/recorders.rs"]
mod recorders;
#[path = "support/request.rs"]
mod request;
#[path = "support/request_replies.rs"]
mod request_replies;
#[path = "support/short_folder.rs"]
mod short_folder;
#[path = "support/staff_record.rs"]
mod staff_record;
#[path = "support/temporary_machine.rs"]
mod temporary_machine;

use std::fs;
use std::io;
#[cfg(target_os = "linux")]
use std::os::fd::OwnedFd;
#[cfg(target_os = "linux")]
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;
use std::time::SystemTime;

use codex_faults::Behavior;
use codex_faults::TestClient;
use codex_server::CodexServer;
use codex_server::QUEUE_ADD;
use machine::BUILDER;
use machine::SYSTEMD_RUN;
use request::Request;
#[cfg(target_os = "linux")]
use rustix::fs::inotify;
#[cfg(target_os = "linux")]
use rustix::io as unix_io;
use serde_json::Value;
use serde_json::json;
use temporary_machine::TemporaryMachine;
use uuid::Uuid;

const CODEX_ON: &str = "courier.route.codex=on\n";
const PAST: &str = "2026-01-01T00:00:00.000000Z";
const PROGRAM: &str = env!("CARGO_BIN_EXE_cargo-courier");
const QUIET_MINUTES: u64 = 20_000;
const STARTED: &str = include_str!("fixtures/codex_history/started.jsonl");
const TEXT: &str = "Read \"one\".\n\nDelivery ID: 00000000-0000-7000-8000-000000000001";
const TURN: &str = "turn-1";

struct Scene {
    machine: TemporaryMachine,
    thread:  String,
    history: PathBuf,
}

impl Scene {
    fn new(settings: &str) -> io::Result<Self> {
        // Slow file calls must not make routine mail due or end a prompt hold.
        let settings = format!(
            "producer_batch_minutes={QUIET_MINUTES}\nsession_batch_minutes={QUIET_MINUTES}\n{settings}"
        );
        let machine = recorded_machine::new(PROGRAM, &settings)?;
        let thread = Uuid::now_v7().to_string();
        let home = machine.runtime().join(".codex");
        fs::create_dir_all(home.join("archived_sessions"))?;
        fs::create_dir(home.join("app-server-control"))?;
        let history = home.join(format!("archived_sessions/rollout-example-{thread}.jsonl"));
        fs::write(&history, "")?;
        staff_record::change_staff(&machine, |staff| {
            for row in staff["rows"].as_array_mut().into_iter().flatten() {
                if row["name"] == "builder" || row["name"] == "courier" {
                    row["home"] = json!(home);
                }
                if row["name"] == "builder" {
                    row["current_session"] = json!(thread);
                }
            }
        })?;
        staff_record::set_duties(
            &machine,
            &[
                ("courier", &["codex-delivery"]),
                ("reader", &[staff_record::OWNER_DUTY]),
            ],
        )?;
        let scene = Self {
            machine,
            thread,
            history,
        };
        scene.run(&["staff-index", "build"])?;
        Ok(scene)
    }

    fn waiting(settings: &str) -> io::Result<Self> {
        let scene = Self::new(settings)?;
        mail("Routine report").assert_reply(&scene.machine, "kept")?;
        Ok(scene)
    }

    fn server(&self, behavior: Behavior) -> io::Result<CodexServer> {
        let socket = self
            .machine
            .runtime()
            .join(".codex/app-server-control/app-server-control.sock");
        behavior.start(&socket, &[&self.thread])
    }

    fn run(&self, words: &[&str]) -> io::Result<()> {
        let output = self.machine.run(words, b"")?;
        assert!(output.status.success(), "{words:?} {output:?}");
        if words[0] == "prompt" {
            assert_eq!(output.stdout, Vec::<u8>::new(), "{output:?}");
        }
        Ok(())
    }

    fn hold(&self, turn: &str, at: &str, text: &str) -> io::Result<()> {
        let digest = request::checksum(text.as_bytes());
        self.run(&[
            "prompt",
            "hold",
            "--thread",
            &self.thread,
            "--turn",
            turn,
            "--at",
            at,
            "--digest",
            digest.trim_start_matches("sha256:"),
        ])
    }

    fn settle(&self) -> io::Result<()> {
        self.run(&["prompt", "settle", "--thread", &self.thread, "--turn", TURN])
    }

    fn wake(&self) -> io::Result<()> {
        let schedule = self.schedule()?;
        self.run(&Self::wake_words(&schedule)?)
    }

    fn wake_words(schedule: &Value) -> io::Result<[&str; 5]> {
        let version = schedule["wake"]["unit"]
            .as_str()
            .and_then(|unit| unit.rsplit('-').next())
            .ok_or(io::ErrorKind::InvalidData)?;
        Ok(["wake", "--mailbox", BUILDER, "--version", version])
    }

    fn schedule(&self) -> io::Result<Value> {
        Ok(serde_json::from_slice(&fs::read(
            self.machine.mailbox(BUILDER).join("schedule.json"),
        )?)?)
    }

    fn store(&self, schedule: &Value) -> io::Result<()> {
        fs::write(
            self.machine.mailbox(BUILDER).join("schedule.json"),
            schedule.to_string(),
        )
    }

    fn urgent(&self) -> io::Result<()> {
        mail("Urgent report")
            .with("/message/priority", json!("urgent"))
            .assert_reply(&self.machine, "kept")
    }
}

fn mail(body: &str) -> Request { Request::new(body).with("/quiet/minutes", json!(QUIET_MINUTES)) }

fn hold(thread: &str, turn: &str, at: &str) -> Value {
    json!({"thread":thread, "turn":turn, "at":at, "digest":request::checksum(TEXT.as_bytes())})
}

#[test]
fn a_pass_delays_routine_mail_for_an_open_hold() -> io::Result<()> {
    let scene = Scene::waiting("")?;
    let now = SystemTime::now();
    let batch_start = now - Duration::from_mins(10);
    let prompt = now - Duration::from_mins(1);
    let quiet = Duration::from_mins(QUIET_MINUTES);
    let at = request::time(prompt);
    let earlier = request::time(batch_start + quiet);
    let later = request::time(prompt + quiet);
    let mut schedule = scene.schedule()?;
    schedule["batch_start"] = json!(request::time(batch_start));
    schedule["deadlines"]["delivery"] = json!(earlier);
    scene.store(&schedule)?;
    scene.hold(TURN, &at, TEXT)?;
    let calls = scene.machine.calls(SYSTEMD_RUN)?;
    scene.wake()?;
    let waiting = scene.schedule()?;
    assert_eq!(waiting["wake"]["armed_for"], later);
    assert_eq!(waiting["deadlines"]["delivery"], later);
    assert_eq!(waiting["wake"]["state"], "confirmed");
    assert_eq!(
        scene.machine.calls(SYSTEMD_RUN)?.lines().count(),
        calls.lines().count() + 1
    );
    Ok(())
}

#[cfg(target_os = "linux")]
fn watch_reads(path: &Path) -> io::Result<OwnedFd> {
    let events = inotify::init(inotify::CreateFlags::NONBLOCK | inotify::CreateFlags::CLOEXEC)?;
    inotify::add_watch(&events, path, inotify::WatchFlags::ACCESS)?;
    Ok(events)
}

#[cfg(target_os = "linux")]
fn assert_unread(events: &OwnedFd) {
    assert_eq!(
        unix_io::read(events, &mut [0_u8; 4096]),
        Err(unix_io::Errno::AGAIN)
    );
}

#[test]
fn hold_leaves_the_history_for_settle() -> io::Result<()> {
    let scene = Scene::waiting("")?;
    fs::write(&scene.history, STARTED.replace("queue", "user"))?;
    #[cfg(target_os = "linux")]
    let events = watch_reads(&scene.history)?;
    scene.hold(TURN, PAST, TEXT)?;
    #[cfg(target_os = "linux")]
    assert_unread(&events);
    let schedule = scene.schedule()?;
    assert_eq!(
        schedule["prompt_holds"],
        json!([hold(&scene.thread, TURN, PAST)])
    );
    assert_eq!(schedule["last_user_prompt"], Value::Null);
    // The thread keeps its own mailbox after its staff row changes.
    let conversation = scene.machine.mailbox(&format!("codex-{}", scene.thread));
    fs::rename(scene.machine.mailbox(BUILDER), &conversation)?;
    staff_record::change_staff(&scene.machine, |staff| {
        for row in staff["rows"].as_array_mut().into_iter().flatten() {
            if row["name"] == "builder" {
                row["current_session"] = json!("");
            }
        }
    })?;
    scene.run(&["staff-index", "build"])?;
    scene.settle()?;
    let after: Value = serde_json::from_slice(&fs::read(conversation.join("schedule.json"))?)?;
    assert_eq!(after["prompt_holds"], schedule["prompt_holds"]);
    assert_eq!(after["last_user_prompt"], Value::Null);
    Ok(())
}

#[test]
fn the_oldest_of_65_holds_becomes_a_prompt() -> io::Result<()> {
    let scene = Scene::waiting("")?;
    let now = request::time(SystemTime::now());
    let mut holds: Vec<_> = (0..64)
        .map(|i| hold(&scene.thread, &format!("old-{i}"), &now))
        .collect();
    holds[23]["at"] = json!(PAST);
    let mut schedule = scene.schedule()?;
    schedule["prompt_holds"] = json!(holds);
    scene.store(&schedule)?;
    scene.hold(TURN, &now, TEXT)?;
    let after = scene.schedule()?;
    assert_eq!(after["last_user_prompt"], PAST);
    holds.remove(23);
    holds.push(hold(&scene.thread, TURN, &now));
    let remaining = after["prompt_holds"]
        .as_array()
        .ok_or(io::ErrorKind::InvalidData)?;
    assert_eq!(remaining.len(), 64);
    assert!(holds.iter().all(|entry| remaining.contains(entry)));
    Ok(())
}

fn queued_input(server: &CodexServer) -> io::Result<Value> {
    let requests = server.received(QUEUE_ADD);
    assert_eq!(requests.len(), 1, "{requests:?}");
    Ok(requests
        .into_iter()
        .next()
        .ok_or(io::ErrorKind::InvalidData)?)
}

#[test]
fn a_direct_send_keeps_a_record_even_if_the_reply_was_lost() -> io::Result<()> {
    for behavior in [
        Behavior::Queue,
        Behavior::CloseAfterRequest,
        Behavior::DeclareLargeReply,
    ] {
        let scene = Scene::waiting(CODEX_ON)?;
        let server = scene.server(behavior(scene.history.clone()))?;
        let output = scene
            .machine
            .command(&[
                "send",
                "--to",
                "builder",
                "--urgent",
                "--text",
                "Urgent report",
            ])
            .env("CODEX_THREAD_ID", "00000000-0000-4000-8000-00000000000a")
            .output()?;
        assert!(matches!(output.status.code(), Some(0 | 5)), "{output:?}");
        let input = queued_input(&server)?;
        let delivery = input["clientUserMessageId"]
            .as_str()
            .ok_or(io::ErrorKind::InvalidData)?;
        let path = scene
            .machine
            .mailbox(BUILDER)
            .join(format!("delivery/{delivery}.json"));
        let record: Value = serde_json::from_slice(&fs::read(&path)?)?;
        assert_eq!(record["state"], "direct");
    }
    Ok(())
}

#[test]
fn a_failed_urgent_delivery_keeps_both_messages() -> io::Result<()> {
    let client = TestClient::default();
    for behavior in [
        Behavior::RefuseExperimental,
        Behavior::CloseBeforeRequest(client.clone()),
        Behavior::Refuse,
        #[cfg(target_os = "linux")]
        Behavior::SwitchThread(Box::new(|| Err(io::ErrorKind::ConnectionAborted.into()))),
    ] {
        let scene = Scene::waiting(CODEX_ON)?;
        let close_before_request = matches!(behavior, Behavior::CloseBeforeRequest(_));
        let server = scene.server(behavior)?;
        scene.urgent()?;
        let schedule = scene.schedule()?;
        let words = Scene::wake_words(&schedule)?;
        let mut command = scene.machine.command(&words);
        let output = if close_before_request {
            client.output(&mut command)?
        } else {
            command.output()?
        };
        assert!(output.status.success(), "{words:?} {output:?}");
        assert_eq!(scene.machine.pending(BUILDER)?.len(), 2);
        assert_ne!(server.received("initialize"), Vec::<Value>::new());
    }
    Ok(())
}

/// Urgent delivery continues even when the history reads stop early.
#[test]
fn a_pass_shares_the_read_limit_across_64_holds_and_delivers_urgent_mail() -> io::Result<()> {
    let scene = Scene::waiting(CODEX_ON)?;
    let server = scene.server(Behavior::Complete(scene.history.clone()))?;
    let threads = std::array::from_fn::<_, 4, _>(|_| Uuid::now_v7().to_string());
    let home = scene.machine.runtime().join(".codex");
    staff_record::change_staff(&scene.machine, |staff| {
        for (row, thread) in [1, 2, 3, 4].into_iter().zip(&threads) {
            staff["rows"][row]["current_session"] = json!(thread);
            staff["rows"][row]["home"] = json!(home);
        }
    })?;
    scene.run(&["staff-index", "build"])?;
    scene.urgent()?;
    let at = request::time(SystemTime::now());
    let mut holds = Vec::new();
    for thread in &threads {
        let mut records = String::new();
        for number in 0..16 {
            let turn = format!("turn-{number}");
            holds.push(hold(thread, &turn, &at));
            records.push_str(&STARTED.replace("queue", "user").replace(TURN, &turn));
        }
        let path = home.join(format!("archived_sessions/rollout-example-{thread}.jsonl"));
        let padding = " ".repeat(65_536 - records.len() - 1);
        fs::write(path, format!("{padding}\n{records}"))?;
    }
    let mut schedule = scene.schedule()?;
    schedule["prompt_holds"] = json!(holds);
    scene.store(&schedule)?;
    scene.wake()?;
    let after = scene.schedule()?;
    assert_eq!(after["counts"]["urgent"]["messages"], 0);
    assert_eq!(scene.machine.pending(BUILDER)?.len(), 1);
    let input = queued_input(&server)?;
    assert!(
        input["input"][0]["text"]
            .as_str()
            .is_some_and(|text| text.contains("Urgent report"))
    );
    Ok(())
}

#[test]
fn the_commands_accept_a_thread_without_a_mailbox() -> io::Result<()> {
    let scene = Scene::new("")?;
    scene.hold(TURN, PAST, TEXT)?;
    scene.settle()?;
    assert!(!scene.machine.mailbox(BUILDER).try_exists()?);
    assert!(
        !scene
            .machine
            .mailbox(&format!("codex-{}", scene.thread))
            .try_exists()?
    );
    Ok(())
}

#[test]
fn an_invalid_option_cannot_change_a_hold() -> io::Result<()> {
    let scene = Scene::waiting("")?;
    let digest = "a".repeat(64);
    let before = scene.schedule()?;
    let thread = scene.thread.as_str();
    let digits = digest.as_str();
    let upper = digest.to_uppercase();
    let long_turn = "a".repeat(65);
    for (thread, turn, at, value) in [
        (
            "codex:01900000-0000-7000-8000-000000000001",
            TURN,
            PAST,
            digits,
        ),
        (thread, "", PAST, digits),
        (thread, long_turn.as_str(), PAST, digits),
        (thread, TURN, "9999-01-01T00:00:00Z", digits),
        (thread, TURN, PAST, &digits[..63]),
        (thread, TURN, PAST, upper.as_str()),
    ] {
        let output = scene.machine.run(
            &[
                "prompt", "hold", "--thread", thread, "--turn", turn, "--at", at, "--digest", value,
            ],
            b"",
        )?;
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert_eq!(output.stdout, Vec::<u8>::new(), "{output:?}");
    }
    for turn in ["", long_turn.as_str()] {
        let output = scene.machine.run(
            &["prompt", "settle", "--thread", thread, "--turn", turn],
            b"",
        )?;
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert_eq!(output.stdout, Vec::<u8>::new(), "{output:?}");
    }
    assert_eq!(scene.schedule()?, before);
    Ok(())
}
