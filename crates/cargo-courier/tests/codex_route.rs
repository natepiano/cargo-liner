//! The Codex route with a server on a local socket.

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
#[path = "support/staff_record.rs"]
mod staff_record;
#[path = "support/temporary_machine.rs"]
mod temporary_machine;

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::process::Output;
use std::process::Stdio;

use codex_server::Behavior;
use codex_server::CodexServer;
use codex_server::QUEUE_ADD;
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
    machine: TemporaryMachine,
    /// The thread of builder. Each scene has its own one, because the program looks for clients in
    /// all processes of the user, also in those of the other tests.
    thread:  String,
}

impl Scene {
    fn new() -> io::Result<Self> {
        let machine = recorded_machine::new(PROGRAM, CODEX_ON)?;
        let scene = Self {
            machine,
            thread: Uuid::now_v7().to_string(),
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
        CodexServer::start(&self.socket(), behavior, &[&self.thread])
    }

    /// Starts a server that has no thread.
    fn empty_server(&self) -> io::Result<CodexServer> {
        CodexServer::start(&self.socket(), Behavior::Queue, &[])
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
        self.machine
            .command(&["send", "--to", recipient, "--urgent", "--text", BODY])
            .env(CODEX_THREAD, SENDER_THREAD)
            .stdin(Stdio::null())
            .output()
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
    let server = scene.owner(Behavior::Queue)?;
    let output = scene.send()?;
    assert_outcome(&output, "SENT: ", 0);
    let stdout = String::from_utf8_lossy(&output.stdout);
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
fn a_conversation_with_no_known_account_gets_no_request() -> io::Result<()> {
    let scene = Scene::new()?;
    let server = scene.owner(Behavior::Queue)?;
    // An address of a conversation names no staff member, and so no account.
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

#[test]
fn a_connection_that_closes_before_the_request_permits_another_send() -> io::Result<()> {
    let scene = Scene::new()?;
    let server = scene.owner(Behavior::CloseBeforeRequest)?;
    let output = scene.send()?;
    assert_outcome(&output, "FAILED: ", 3);
    // The system decides which write of the client is the first one that fails.
    let line = String::from_utf8_lossy(&output.stdout);
    assert!(line.contains("Broken pipe"), "{line}");
    assert_eq!(server.received(QUEUE_ADD), Vec::<Value>::new());
    drop(server);
    fs::remove_file(scene.socket())?;

    let server = scene.owner(Behavior::Queue)?;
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
        let server = scene.owner(behavior)?;
        assert_outcome(&scene.send()?, "PENDING: ", 5);
        assert_one_request(&scene, &server);
    }
    Ok(())
}

#[test]
fn stored_mail_with_an_unknown_reply_is_not_submitted_again() -> io::Result<()> {
    let scene = Scene::new()?;
    let server = scene.owner(Behavior::CloseAfterRequest)?;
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
    let claim = claim.to_string();
    fs::write(&record, &claim)?;
    scene.machine.run(&["wake", "--mailbox", BUILDER], b"")?;
    // The pass did the check.
    assert_ne!(fs::read_to_string(&record).ok(), Some(claim));
    assert_one_request(&scene, &server);
    Ok(())
}

/// Only Linux has the search for clients that run without the server.
#[cfg(target_os = "linux")]
mod standalone_client {
    use std::io;
    use std::os::unix::fs::symlink;
    use std::process::Child;
    use std::process::Command;
    use std::process::Stdio;

    use serde_json::Value;

    use super::Behavior;
    use super::QUEUE_ADD;
    use super::Scene;

    /// The drop ends the client.
    struct StandaloneClient {
        process: Child,
    }

    impl StandaloneClient {
        /// Starts a client that runs the thread of builder without the server.
        fn start(scene: &Scene) -> io::Result<Self> {
            let program = scene.machine.runtime().join("codex");
            symlink("/bin/sh", &program)?;
            let process = Command::new(program)
                .args(["-c", "read -r line", "resume", &scene.thread, "--no-daemon"])
                .env_clear()
                .env("CODEX_HOME", scene.home())
                .stdin(Stdio::piped())
                .spawn()?;
            Ok(Self { process })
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
        let scene = Scene::new()?;
        let server = scene.empty_server()?;
        let _client = StandaloneClient::start(&scene)?;
        super::assert_outcome(&scene.send()?, "SENT: ", 0);
        super::assert_one_request(&scene, &server);
        Ok(())
    }

    #[test]
    fn a_thread_with_two_owners_gets_no_request() -> io::Result<()> {
        let scene = Scene::new()?;
        let server = scene.owner(Behavior::Queue)?;
        let _client = StandaloneClient::start(&scene)?;
        super::assert_outcome(
            &scene.send()?,
            "FAILED: more than one server can own the conversation",
            3,
        );
        assert_eq!(server.received(QUEUE_ADD), Vec::<Value>::new());
        Ok(())
    }
}
