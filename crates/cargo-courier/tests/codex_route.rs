//! The Codex route with a server on a local socket.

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
#[path = "support/short_folder.rs"]
mod short_folder;
#[path = "support/staff_record.rs"]
mod staff_record;
#[path = "support/temporary_machine.rs"]
mod temporary_machine;

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::io::Read;
use std::io::Write;
use std::os::unix::net::UnixListener;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::Command;
use std::process::Output;
use std::process::Stdio;

use codex_faults::Behavior;
use codex_faults::TestClient;
use codex_server::CodexServer;
use codex_server::QUEUE_ADD;
use jiff::Timestamp;
use machine::BUILDER;
use machine::SYSTEMD_RUN;
use serde_json::Value;
use serde_json::json;
use staff_record::OWNER_DUTY;
use temporary_machine::TemporaryMachine;
use uuid::Uuid;

const BODY: &str = "stop the \"first\" work";
const CODEX_ON: &str = "courier.route.codex=on\n";
const CODEX_THREAD: &str = "CODEX_THREAD_ID";
const CONTROL_FOLDER: &str = "app-server-control";
const NO_SERVER: &str = "FAILED: no server is proved to own the conversation";
const PROGRAM: &str = env!("CARGO_BIN_EXE_cargo-courier");
/// The mailbox of reader, which gets the alerts.
const READER: &str = "staff-s00000000007";
const SENDER_THREAD: &str = "00000000-0000-4000-8000-00000000000a";

/// A machine on which builder and courier are Codex conversations of one account.
struct Scene {
    client:  TestClient,
    machine: TemporaryMachine,
    history: PathBuf,
    /// The thread of builder. Each scene has its own one, because the program looks for clients in
    /// all processes of the user, also in those of the other tests.
    thread:  String,
}

impl Scene {
    fn new() -> io::Result<Self> {
        let machine = recorded_machine::new(PROGRAM, CODEX_ON)?;
        let thread = Uuid::now_v7();
        let (seconds, _) = thread
            .get_timestamp()
            .ok_or(io::ErrorKind::InvalidData)?
            .to_unix();
        let time = Timestamp::from_second(i64::try_from(seconds).map_err(io::Error::other)?)
            .map_err(io::Error::other)?;
        let folder = machine
            .runtime()
            .join(".codex/sessions")
            .join(time.strftime("%Y/%m/%d").to_string());
        fs::create_dir_all(&folder)?;
        let history = folder.join(format!(
            "rollout-{}-{thread}.jsonl",
            time.strftime("%FT%H-%M-%S")
        ));
        fs::write(&history, b"")?;
        let scene = Self {
            client: TestClient::default(),
            machine,
            history,
            thread: thread.to_string(),
        };
        fs::create_dir_all(scene.home().join(CONTROL_FOLDER))?;
        staff_record::change_staff(&scene.machine, |staff| {
            for row in staff["rows"].as_array_mut().into_iter().flatten() {
                if row["name"] == "builder" || row["name"] == "courier" {
                    row["home"] = json!(scene.home());
                }
                if row["name"] == "builder" {
                    row["current_session"] = json!(scene.thread);
                }
            }
        })?;
        staff_record::set_duties(
            &scene.machine,
            &[("courier", &["codex-delivery"]), ("reader", &[OWNER_DUTY])],
        )?;
        Ok(scene)
    }

    /// The folder of the account. Its path leaves room for the path of the socket.
    fn home(&self) -> PathBuf { self.machine.runtime().join(".codex") }

    fn socket(&self) -> PathBuf {
        self.home()
            .join(CONTROL_FOLDER)
            .join("app-server-control.sock")
    }

    /// Starts a server that has the thread of builder.
    fn owner(&self, behavior: Behavior) -> io::Result<CodexServer> {
        behavior.start(&self.socket(), &[&self.thread])
    }

    /// Starts a server that has no thread.
    fn empty_server(&self) -> io::Result<CodexServer> {
        Behavior::Complete(self.history.clone()).start(&self.socket(), &[])
    }

    /// The one delivery record of builder.
    fn record(&self) -> io::Result<PathBuf> {
        let records = fs::read_dir(self.machine.mailbox(BUILDER).join("delivery"))?
            .map(|entry| Ok(entry?.path()))
            .collect::<io::Result<Vec<_>>>()?;
        assert_eq!(records.len(), 1, "{records:?}");
        Ok(records[0].clone())
    }

    /// Sends an urgent text to builder from another Codex conversation, so it goes as direct mail.
    fn send(&self) -> io::Result<Output> { self.send_to("builder") }

    fn send_to(&self, recipient: &str) -> io::Result<Output> {
        self.send_command(recipient).output()
    }

    fn send_command(&self, recipient: &str) -> Command {
        let mut command = self
            .machine
            .command(&["send", "--to", recipient, "--urgent", "--text", BODY]);
        command
            .env(CODEX_THREAD, SENDER_THREAD)
            .stdin(Stdio::null());
        command
    }
}

/// Requires that reader has one alert after the command with the output `output`, and that it
/// contains `cause`.
fn assert_alert(scene: &Scene, output: &Output, cause: &str) -> io::Result<()> {
    let alerts = scene.machine.pending(READER)?;
    assert_eq!(alerts.len(), 1, "{alerts:?} {output:?}");
    let alert = fs::read_to_string(&alerts[0])?;
    assert!(alert.contains(cause), "{alert}");
    Ok(())
}

fn assert_outcome(output: &Output, outcome: &str, code: i32) {
    assert_eq!(output.status.code(), Some(code), "{output:?}");
    assert!(output.stdout.starts_with(outcome.as_bytes()), "{output:?}");
}

/// Requires that `server` got one message for the thread of builder, and gives its ID.
fn assert_one_request(scene: &Scene, server: &CodexServer) -> String {
    let requests = server.received(QUEUE_ADD);
    assert_eq!(requests.len(), 1, "{requests:?}");
    let request = &requests[0];
    assert_eq!(request["threadId"], scene.thread);
    let delivery = request["clientUserMessageId"].as_str().unwrap_or_default();
    assert!(Uuid::parse_str(delivery).is_ok(), "{request}");
    let inputs = request["input"].as_array().map_or(0, Vec::len);
    assert_eq!(inputs, 1, "{request}");
    assert_eq!(request["input"][0]["type"], "text");
    let text = request["input"][0]["text"].as_str().unwrap_or_default();
    assert!(text.contains(&format!("URGENT: {BODY}")), "{text}");
    delivery.to_owned()
}

#[test]
fn one_message_gives_one_queue_request() -> io::Result<()> {
    let scene = Scene::new()?;
    let server = scene.owner(Behavior::Complete(scene.history.clone()))?;
    let output = scene.send()?;
    assert_outcome(&output, "SENT: ", 0);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("SEND_STATE: confirmed\n"), "{stdout}");
    assert_one_request(&scene, &server);
    Ok(())
}

#[test]
fn a_queue_reply_without_a_read_keeps_the_direct_record() -> io::Result<()> {
    let scene = Scene::new()?;
    let server = scene.owner(Behavior::Queue(scene.history.clone()))?;
    let output = scene.send()?;
    assert_outcome(&output, "SENT: ", 0);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout.lines().next(),
        Some("SENT: the Codex queue of the conversation has the message and keeps it")
    );
    assert!(stdout.contains("SEND_STATE: submitted\n"), "{stdout}");
    let delivery = assert_one_request(&scene, &server);

    // The record stays for the check of the receipt, which a timer starts.
    let record = scene.record()?;
    assert_eq!(record.file_stem(), Some(OsStr::new(&delivery)));
    let timers = scene.machine.calls(SYSTEMD_RUN)?;
    assert_eq!(timers.lines().count(), 1, "{timers}");
    assert!(timers.contains(BUILDER), "{timers}");
    Ok(())
}

#[test]
fn a_thread_without_an_owner_gets_no_request() -> io::Result<()> {
    let scene = Scene::new()?;
    // No file, then the socket of a server that ended.
    assert_outcome(&scene.send()?, NO_SERVER, 3);
    drop(UnixListener::bind(scene.socket())?);
    assert_outcome(&scene.send()?, NO_SERVER, 3);
    fs::remove_file(scene.socket())?;

    let server = scene.empty_server()?;
    assert_outcome(&scene.send()?, NO_SERVER, 3);
    assert_eq!(server.received(QUEUE_ADD), Vec::<Value>::new());
    Ok(())
}

#[test]
fn a_refused_connection_gets_no_request() -> io::Result<()> {
    let scene = Scene::new()?;
    let server = scene.owner(Behavior::RefuseExperimental)?;
    assert_outcome(
        &scene.send()?,
        "FAILED: the server refused the connection",
        3,
    );
    assert_eq!(server.received(QUEUE_ADD), Vec::<Value>::new());
    Ok(())
}

#[test]
fn a_codex_address_uses_the_account_of_its_current_member() -> io::Result<()> {
    let scene = Scene::new()?;
    let server = scene.owner(Behavior::Complete(scene.history.clone()))?;
    let output = scene.send_to(&format!("codex:{}", scene.thread))?;
    assert_outcome(&output, "SENT: ", 0);
    assert_one_request(&scene, &server);
    Ok(())
}

#[test]
fn a_conversation_with_no_known_account_gets_no_request() -> io::Result<()> {
    let scene = Scene::new()?;
    let server = scene.owner(Behavior::Complete(scene.history.clone()))?;
    staff_record::change_staff(&scene.machine, |staff| {
        for row in staff["rows"].as_array_mut().into_iter().flatten() {
            if row["name"] == "builder" {
                row["current_session"] = json!("");
            }
        }
    })?;
    let output = scene.send_to(&format!("codex:{}", scene.thread))?;
    assert_outcome(
        &output,
        "FAILED: the account of the conversation is not known",
        3,
    );
    assert_eq!(server.received(QUEUE_ADD), Vec::<Value>::new());
    assert_alert(
        &scene,
        &output,
        "the account of the conversation is not known",
    )
}

fn assert_closed_before_request(scene: &Scene, server: &CodexServer) -> io::Result<()> {
    let output = scene.client.output(&mut scene.send_command("builder"))?;
    assert_outcome(&output, "FAILED: ", 3);
    // The client reads the reply after the close. Its write of `initialized` must fail.
    let line = String::from_utf8_lossy(&output.stdout);
    assert!(line.contains("Broken pipe"), "{line}");
    assert_eq!(server.received(QUEUE_ADD), Vec::<Value>::new());
    Ok(())
}

#[test]
fn another_client_does_not_count_as_the_first_connection() -> io::Result<()> {
    let scene = Scene::new()?;
    let server = scene.owner(Behavior::CloseBeforeRequest(scene.client.clone()))?;
    let mut other = UnixStream::connect(scene.socket())?;
    other.write_all(
        b"GET / HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
          Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
    )?;
    let request = br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"clientInfo":{"name":"other"}}}"#;
    let length = u8::try_from(request.len()).map_err(io::Error::other)?;
    // A mask of four zero bytes leaves the text unchanged.
    other.write_all(&[0x81, 0x80 | length, 0, 0, 0, 0])?;
    other.write_all(request)?;
    let mut reply = Vec::new();
    other.read_to_end(&mut reply)?;
    let reply = String::from_utf8_lossy(&reply);
    assert!(reply.starts_with("HTTP/1.1 101 "), "{reply:?}");
    assert_eq!(
        reply.split_once("\r\n\r\n").map(|(_, frames)| frames),
        Some("")
    );

    assert_closed_before_request(&scene, &server)?;
    let requests = server.received("initialize");
    assert_eq!(requests.len(), 2);
    for params in requests {
        assert_eq!(params["clientInfo"]["name"], env!("CARGO_PKG_NAME"));
    }
    Ok(())
}

#[test]
fn a_connection_that_closes_before_the_request_permits_another_send() -> io::Result<()> {
    let scene = Scene::new()?;
    let server = scene.owner(Behavior::CloseBeforeRequest(scene.client.clone()))?;
    assert_closed_before_request(&scene, &server)?;
    drop(server);
    fs::remove_file(scene.socket())?;

    let server = scene.owner(Behavior::Complete(scene.history.clone()))?;
    assert_outcome(&scene.send()?, "SENT: ", 0);
    assert_one_request(&scene, &server);
    Ok(())
}

#[test]
fn a_refused_request_is_a_failure() -> io::Result<()> {
    let scene = Scene::new()?;
    let server = scene.owner(Behavior::Refuse)?;
    assert_outcome(
        &scene.send()?,
        "FAILED: the recipient refused the message",
        3,
    );
    assert_one_request(&scene, &server);
    Ok(())
}

#[test]
fn a_request_without_a_readable_reply_is_uncertain() -> io::Result<()> {
    for behavior in [Behavior::CloseAfterRequest, Behavior::DeclareLargeReply] {
        let scene = Scene::new()?;
        let server = scene.owner(behavior(scene.history.clone()))?;
        assert_outcome(&scene.send()?, "PENDING: ", 5);
        assert_one_request(&scene, &server);
    }
    Ok(())
}

struct StoredMail {
    scene:  Scene,
    server: CodexServer,
    record: PathBuf,
    claim:  Value,
}

fn stored_mail_with_an_unknown_reply() -> io::Result<StoredMail> {
    let scene = Scene::new()?;
    let server = scene.owner(Behavior::CloseAfterRequest(scene.history.clone()))?;
    // A sender with no conversation has no family, so its message is stored.
    let words = [
        "send", "--from", "tester", "--to", "builder", "--urgent", "--text", BODY,
    ];
    scene.machine.run(&words, b"")?;
    assert_one_request(&scene, &server);

    // This time makes the last check due.
    let record = scene.record()?;
    let mut claim: Value = serde_json::from_slice(&fs::read(&record)?)?;
    assert_eq!(claim["state"], "submitting");
    claim["submitted_at"] = json!("2026-01-01T00:00:00Z");
    fs::write(&record, claim.to_string())?;
    Ok(StoredMail {
        scene,
        server,
        record,
        claim,
    })
}

#[test]
fn stored_mail_with_an_unknown_reply_is_not_submitted_again() -> io::Result<()> {
    let StoredMail {
        scene,
        server,
        record,
        claim,
    } = stored_mail_with_an_unknown_reply()?;
    scene.machine.run(&["wake", "--mailbox", BUILDER], b"")?;
    // The pass did the check.
    assert_ne!(fs::read_to_string(&record).ok(), Some(claim.to_string()));
    let uncertain: Value = serde_json::from_slice(&fs::read(&record)?)?;
    assert_eq!(uncertain["state"], "uncertain");
    let delivery = assert_one_request(&scene, &server);
    assert_eq!(uncertain["delivery"], delivery);
    Ok(())
}

#[test]
fn a_later_check_confirms_stored_mail_with_an_unknown_reply() -> io::Result<()> {
    let StoredMail {
        scene,
        server,
        record,
        claim,
    } = stored_mail_with_an_unknown_reply()?;

    fs::rename(scene.history.with_extension("original"), &scene.history)?;
    codex_server::append_input(&scene.history, &server.received(QUEUE_ADD)[0])?;
    let output = scene.machine.run(&["wake", "--mailbox", BUILDER], b"")?;
    assert!(output.status.success(), "{output:?}");
    assert!(!record.try_exists()?);
    assert_eq!(scene.machine.pending(BUILDER)?, Vec::<PathBuf>::new());
    let receipts = scene.machine.mailbox(BUILDER).join("receipts/urgent");
    let mut entries = Vec::new();
    for file in fs::read_dir(receipts)? {
        let page: Value = serde_json::from_slice(&fs::read(file?.path())?)?;
        entries.extend(page["entries"].as_array().into_iter().flatten().cloned());
    }
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0]["id"], claim["messages"][0]);
    assert_eq!(entries[0]["result"], "confirmed");
    assert_one_request(&scene, &server);
    Ok(())
}

/// Only Linux has the search for clients that run without the server.
#[cfg(target_os = "linux")]
mod standalone_client {
    use std::io;
    use std::io::Read;
    use std::io::Write;
    use std::os::fd::OwnedFd;
    use std::os::unix::fs::symlink;
    use std::os::unix::net::UnixStream;
    use std::process::Child;
    use std::process::Command;
    use std::process::Stdio;

    use serde_json::Value;
    use uuid::Uuid;

    use super::Behavior;
    use super::NO_SERVER;
    use super::QUEUE_ADD;
    use super::Scene;

    const CLIENT: &str = r#"
        set -e
        while read -r action; do
            case "$action" in
                ready) ;;
                write) exec 3>>"$HISTORY" ;;
                read) exec 3<"$HISTORY" ;;
                change) exec 3>&-; exec 3>>"$OTHER" ;;
                both) exec 3>>"$HISTORY" 4>>"$OTHER" ;;
                *) exit 1 ;;
            esac
            printf '.'
        done
    "#;

    /// The drop ends the client.
    struct StandaloneClient {
        process: Child,
        control: UnixStream,
    }

    impl StandaloneClient {
        fn start(scene: &Scene) -> io::Result<Self> { Self::with_arguments(scene, &[]) }

        fn with_arguments(scene: &Scene, arguments: &[&str]) -> io::Result<Self> {
            let program = scene.machine.runtime().join("codex");
            if !program.try_exists()? {
                symlink("/bin/sh", &program)?;
            }
            let other = scene
                .history
                .with_file_name(format!("rollout-other-{}.jsonl", Uuid::now_v7()));
            let (control, shell) = UnixStream::pair()?;
            let process = Command::new(program)
                .args(["-c", CLIENT])
                .args(arguments)
                .env_clear()
                .env("CODEX_HOME", scene.home())
                .env("HISTORY", &scene.history)
                .env("OTHER", other)
                .stdin(Stdio::from(OwnedFd::from(shell.try_clone()?)))
                .stdout(Stdio::from(OwnedFd::from(shell)))
                .spawn()?;
            let client = Self { process, control };
            client.command("ready")?;
            Ok(client)
        }

        /// The shell replies only after the file change.
        fn command(&self, action: &str) -> io::Result<()> {
            let mut control = &self.control;
            writeln!(control, "{action}")?;
            let mut reply = [0];
            control.read_exact(&mut reply)?;
            assert_eq!(reply, *b".");
            Ok(())
        }
    }

    impl Drop for StandaloneClient {
        fn drop(&mut self) {
            let _ = self.process.kill();
            let _ = self.process.wait();
        }
    }

    #[test]
    fn a_client_without_the_server_gets_its_message_from_the_queue() -> io::Result<()> {
        for linked in [false, true] {
            let scene = Scene::new()?;
            if linked {
                let sessions = scene.home().join("sessions");
                let target = scene.machine.runtime().join("histories");
                std::fs::rename(&sessions, &target)?;
                symlink(target, sessions)?;
            }
            let server = scene.empty_server()?;
            let client = StandaloneClient::start(&scene)?;
            client.command("write")?;
            super::assert_outcome(&scene.send()?, "SENT: ", 0);
            super::assert_one_request(&scene, &server);
        }
        Ok(())
    }

    #[test]
    fn a_thread_with_two_owners_gets_no_request() -> io::Result<()> {
        for action in ["write", "both"] {
            let scene = Scene::new()?;
            let server = scene.owner(Behavior::Complete(scene.history.clone()))?;
            let client = StandaloneClient::start(&scene)?;
            client.command(action)?;
            super::assert_outcome(
                &scene.send()?,
                "FAILED: more than one server can own the conversation",
                3,
            );
            assert_eq!(server.received(QUEUE_ADD), Vec::<Value>::new());
        }
        Ok(())
    }

    #[test]
    fn another_app_server_with_the_history_gets_no_request() -> io::Result<()> {
        for action in ["write", "both"] {
            let scene = Scene::new()?;
            let server = scene.empty_server()?;
            let other = StandaloneClient::with_arguments(&scene, &["app-server"])?;
            other.command(action)?;
            super::assert_outcome(
                &scene.send()?,
                "FAILED: more than one server can own the conversation",
                3,
            );
            assert_eq!(server.received(QUEUE_ADD), Vec::<Value>::new());
        }
        Ok(())
    }

    #[test]
    fn two_clients_of_the_same_thread_get_no_request() -> io::Result<()> {
        for action in ["write", "both"] {
            let scene = Scene::new()?;
            let server = scene.empty_server()?;
            let first = StandaloneClient::start(&scene)?;
            let second = StandaloneClient::start(&scene)?;
            first.command("write")?;
            second.command(action)?;
            super::assert_outcome(
                &scene.send()?,
                "FAILED: more than one server can own the conversation",
                3,
            );
            assert_eq!(server.received(QUEUE_ADD), Vec::<Value>::new());
        }
        Ok(())
    }

    #[test]
    fn only_one_open_history_for_writing_proves_a_client() -> io::Result<()> {
        for actions in [&[][..], &["read"], &["both"], &["write", "change"]] {
            let scene = Scene::new()?;
            let server = scene.empty_server()?;
            let client = StandaloneClient::start(&scene)?;
            for action in actions {
                client.command(action)?;
            }
            super::assert_outcome(&scene.send()?, NO_SERVER, 3);
            assert_eq!(server.received(QUEUE_ADD), Vec::<Value>::new());
        }
        Ok(())
    }

    #[test]
    fn an_ended_client_gets_no_request() -> io::Result<()> {
        let scene = Scene::new()?;
        let server = scene.empty_server()?;
        let client = StandaloneClient::start(&scene)?;
        client.command("write")?;
        drop(client);
        super::assert_outcome(&scene.send()?, NO_SERVER, 3);
        assert_eq!(server.received(QUEUE_ADD), Vec::<Value>::new());
        Ok(())
    }

    #[test]
    fn a_client_that_changes_threads_after_the_proof_gets_no_request() -> io::Result<()> {
        let scene = Scene::new()?;
        let client = StandaloneClient::start(&scene)?;
        client.command("write")?;
        let change = Behavior::SwitchThread(Box::new(move || client.command("change")));
        let server = change.start(&scene.socket(), &[])?;
        super::assert_outcome(&scene.send()?, NO_SERVER, 3);
        assert_eq!(server.received("initialize").len(), 2);
        assert_eq!(server.received(QUEUE_ADD), Vec::<Value>::new());
        Ok(())
    }
}
