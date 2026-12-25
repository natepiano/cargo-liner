//! A Courier and a recipient for the Claude route.
//!
//! The process of the caller has both conversations, and each command of the route is an executable
//! that the caller names.

use std::fs;
use std::fs::OpenOptions;
use std::io;
use std::io::BufRead;
use std::io::BufReader;
use std::io::ErrorKind;
use std::io::Read;
use std::io::Write;
use std::net::Shutdown;
use std::os::unix::net::UnixListener;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::path::PathBuf;
use std::process;
use std::process::Child;
use std::process::Command;
use std::process::Stdio;
use std::sync::mpsc;
use std::sync::mpsc::Receiver;
use std::thread;
use std::thread::JoinHandle;

use serde_json::Value;
use serde_json::json;

use super::live_process;
use super::live_process::WAIT_LIMIT;

/// The folder of the `listen` endpoints below the folder of the sockets.
const ENDPOINTS: &str = "cargo-courier/claude";
const ENDPOINT_FILE: &str = "endpoint.json";
const GET_REQUEST: &[u8] = b"GET /request HTTP/1.1\r\nContent-Length: 0\r\n\r\n";
/// The end of the head of an HTTP message.
const HEAD_END: &str = "\r\n\r\n";
/// The size of each record of `ClaudePeers::add_large_records`, the largest that the program reads.
const LARGE_RECORD_BYTES: usize = 4_096;
/// These records alone have 131,072 bytes, the limit of one search. The records of the two
/// conversations bring the sum above it.
const LARGE_RECORDS: usize = 32;
/// The number of small records after a queue row. A command with the smallest read limit cannot
/// read all of them.
const LATER_RECORDS: usize = 64 * 1_024;
const OK: &str = "HTTP/1.1 200 OK\r\n";
/// The session record of the recipient.
const RECIPIENT_RECORD: &str = "recipient.json";
const RECIPIENT_SOCKET: &str = "recipient.sock";
const SEND_TOOL: &str = "SendMessage";
/// The session records below the home folder.
const SESSIONS: &str = ".claude/sessions";
/// A record with no use for the check.
const SMALL_RECORD: &str = "{}\n";
/// The folder of one project with its transcripts below the home folder.
const TRANSCRIPTS: &str = ".claude/projects/project";
const UDS_PREFIX: &str = "uds:";

/// Where the commands of the route run, and the two conversations.
pub(crate) struct Scene<'a> {
    pub(crate) program:   &'a Path,
    /// The folder of `HOME`.
    pub(crate) home:      &'a Path,
    /// The folder of `XDG_RUNTIME_DIR`. Its path leaves room for the path of a socket.
    pub(crate) runtime:   &'a Path,
    /// Each variable of the commands, also those of the two folders.
    pub(crate) variables: Vec<(&'static str, PathBuf)>,
    /// The conversation that holds the duty of the Claude delivery.
    pub(crate) courier:   &'a str,
    pub(crate) recipient: &'a str,
}

impl Scene<'_> {
    fn command(&self, words: &[&str]) -> Command {
        let mut command = Command::new(self.program);
        command
            .args(words)
            .env_clear()
            .envs(self.variables.iter().cloned())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        command
    }

    /// The transcript of the recipient.
    fn transcript(&self) -> PathBuf {
        self.home
            .join(TRANSCRIPTS)
            .join(format!("{}.jsonl", self.recipient))
    }

    /// Writes the session record of each conversation, and a transcript with no message.
    fn write_records(&self) -> io::Result<()> {
        let pid = process::id();
        let sessions = self.home.join(SESSIONS);
        fs::create_dir_all(&sessions)?;
        for (file, session) in [
            // A command finds its conversation through the record with the ID of its parent.
            (format!("{pid}.json"), self.courier),
            (RECIPIENT_RECORD.to_owned(), self.recipient),
        ] {
            let record = json!({
                "pid": pid,
                "sessionId": session,
                "procStart": live_process::process_start(pid)?,
                "messagingSocketPath": self.runtime.join(RECIPIENT_SOCKET),
            });
            fs::write(sessions.join(file), record.to_string())?;
        }
        fs::create_dir_all(self.home.join(TRANSCRIPTS))?;
        fs::write(self.transcript(), SMALL_RECORD)
    }

    /// Whether `listen` wrote its endpoint.
    fn has_endpoint(&self) -> bool {
        fs::read_dir(self.runtime.join(ENDPOINTS)).is_ok_and(|folders| {
            folders
                .flatten()
                .any(|folder| folder.path().join(ENDPOINT_FILE).exists())
        })
    }
}

/// What the transcript of the recipient shows about a message that it takes.
#[derive(Clone, Copy)]
pub(crate) enum Recording {
    /// The conversation read the message.
    Written,
    /// The message waits in the input queue. `LATER_RECORDS` come after its row.
    Queued,
    Missing,
    /// The transcript is empty, so no later check can find the message.
    TranscriptEmptied,
}

/// The two conversations with the `listen` process of the Courier. The drop ends that process.
pub(crate) struct ClaudePeers<'a> {
    scene:     Scene<'a>,
    listen:    Child,
    /// The lines of `listen`.
    wakes:     Receiver<String>,
    /// The thread that reads those lines. It ends when `listen` ends.
    reader:    Option<JoinHandle<()>>,
    recipient: UnixListener,
}

/// The input that the Courier gave to a request.
struct Submitted {
    /// The connection that waits for the end of the request.
    courier: UnixStream,
    frame:   String,
}

impl<'a> ClaudePeers<'a> {
    /// Starts `listen` and waits until it accepts a wake.
    pub(crate) fn start(scene: Scene<'a>) -> io::Result<Self> {
        let recipient = UnixListener::bind(scene.runtime.join(RECIPIENT_SOCKET))?;
        recipient.set_nonblocking(true)?;
        scene.write_records()?;
        let mut listen = scene
            .command(&["listen", "--session", scene.courier])
            .spawn()?;
        let (sender, wakes) = mpsc::channel();
        let reader = listen.stdout.take().map(|output| {
            thread::spawn(move || {
                let lines = BufReader::new(output).lines().map_while(Result::ok);
                for line in lines {
                    if sender.send(line).is_err() {
                        break;
                    }
                }
            })
        });
        let mut peers = Self {
            scene,
            listen,
            wakes,
            reader,
            recipient,
        };
        live_process::poll(|| {
            if let Some(status) = peers.listen.try_wait()? {
                return Err(io::Error::other(format!("`listen` ended: {status}")));
            }
            Ok(peers.scene.has_endpoint().then_some(()))
        })?;
        Ok(peers)
    }

    /// Does the work of the Courier and of the recipient for the next request, and gives the text
    /// that arrived. The recipient closes the connection with no reply, as a session does.
    pub(crate) fn deliver_next(&self, recording: Recording) -> io::Result<String> {
        let request = self.next_request()?;
        let envelope = envelope(&request)?;
        // `send` cannot write before it has the input of the Courier, so the transcript has its
        // last state before a check.
        match recording {
            Recording::Written => self.record(&envelope)?,
            Recording::Queued => self.queue(&envelope)?,
            Recording::Missing => {},
            Recording::TranscriptEmptied => fs::write(self.scene.transcript(), "")?,
        }
        let Submitted { mut courier, frame } = submit(&request, &envelope)?;

        let mut sender = self.accept()?;
        let mut arrived = String::new();
        sender.read_to_string(&mut arrived)?;
        assert_eq!(arrived, frame);
        drop(sender);
        assert_no_reply(&mut courier)?;
        Ok(field(&request, "message")?.to_owned())
    }

    /// Does the work of the Courier for the next request, and ends the conversation of the
    /// recipient before the input of the Courier. The Courier gets no reply.
    pub(crate) fn lose_recipient(&self) -> io::Result<()> {
        let request = self.next_request()?;
        fs::remove_file(self.scene.home.join(SESSIONS).join(RECIPIENT_RECORD))?;
        let mut submitted = submit(&request, &envelope(&request)?)?;
        assert_no_reply(&mut submitted.courier)
    }

    /// Adds valid session records of other conversations. All records together are then above the
    /// limit of one search.
    pub(crate) fn add_large_records(&self) -> io::Result<()> {
        let record = json!({ "pid": 1, "sessionId": "other", "procStart": "1" }).to_string();
        // The spaces do not change the value of the record.
        let record = format!("{record:<LARGE_RECORD_BYTES$}");
        self.large_records()
            .try_for_each(|path| fs::write(path, &record))
    }

    pub(crate) fn remove_large_records(&self) -> io::Result<()> {
        self.large_records().try_for_each(fs::remove_file)
    }

    fn large_records(&self) -> impl Iterator<Item = PathBuf> {
        let sessions = self.scene.home.join(SESSIONS);
        (0..LARGE_RECORDS).map(move |number| sessions.join(format!("other-{number}.json")))
    }

    /// Requires that no message waits at the recipient.
    pub(crate) fn assert_no_arrival(&self) {
        let arrival = self.recipient.accept().map_err(|error| error.kind());
        assert!(matches!(arrival, Err(ErrorKind::WouldBlock)), "{arrival:?}");
    }

    /// Takes the request of the next wake and gets its approval.
    fn next_request(&self) -> io::Result<Value> {
        let wake = self
            .wakes
            .recv_timeout(WAIT_LIMIT)
            .map_err(io::Error::other)?;
        let request = get_request(field(&serde_json::from_str(&wake)?, "request_socket")?)?;
        self.approve(&request)?;
        Ok(request)
    }

    /// Runs `hook-check` for the tool call that the request asks for.
    fn approve(&self, request: &Value) -> io::Result<()> {
        let call = json!({
            "session_id": self.scene.courier,
            "hook_event_name": "PreToolUse",
            "tool_name": SEND_TOOL,
            "tool_input": {
                "to": request["to"],
                "message": request["message"],
                "summary": request["summary"],
            },
        });
        let mut hook = self.scene.command(&["hook-check"]).spawn()?;
        if let Some(mut input) = hook.stdin.take() {
            input.write_all(call.to_string().as_bytes())?;
        }
        let output = hook.wait_with_output()?;
        let decision: Value = serde_json::from_slice(&output.stdout)?;
        let decision = &decision["hookSpecificOutput"];
        assert_eq!(decision["permissionDecision"], "allow", "{decision}");
        Ok(())
    }

    /// Takes the next connection to the recipient.
    fn accept(&self) -> io::Result<UnixStream> {
        let (stream, _) = live_process::poll(|| match self.recipient.accept() {
            Err(error) if error.kind() == ErrorKind::WouldBlock => Ok(None),
            connection => connection.map(Some),
        })?;
        // A connection can have the mode of its listener.
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(WAIT_LIMIT))?;
        Ok(stream)
    }

    /// Adds the read record of the message in `envelope`, as an idle conversation does.
    fn record(&self, envelope: &str) -> io::Result<()> {
        let record = json!({
            "sessionId": self.scene.recipient,
            "isSidechain": false,
            "type": "user",
            "message": {
                "role": "user",
                "content": format!("Another Claude session sent a message:\n{envelope}\n"),
            },
            "origin": { "kind": "peer" },
        });
        self.append(&format!("{record}\n"))
    }

    /// Adds the queue row of the message in `envelope` and then `LATER_RECORDS`.
    fn queue(&self, envelope: &str) -> io::Result<()> {
        let row = json!({
            "type": "queue-operation",
            "operation": "enqueue",
            "timestamp": "2026-01-01T00:00:00.000Z",
            "sessionId": self.scene.recipient,
            "content": envelope,
        });
        self.append(&format!("{row}\n{}", SMALL_RECORD.repeat(LATER_RECORDS)))
    }

    fn append(&self, records: &str) -> io::Result<()> {
        let mut transcript = OpenOptions::new()
            .append(true)
            .open(self.scene.transcript())?;
        transcript.write_all(records.as_bytes())
    }
}

impl Drop for ClaudePeers<'_> {
    fn drop(&mut self) {
        let _ = self.listen.kill();
        let _ = self.listen.wait();
        // The end of the process closed the pipe, so the thread ends too.
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

/// Gets the request that waits at `socket`.
fn get_request(socket: &str) -> io::Result<Value> {
    let mut stream = connect(socket)?;
    stream.write_all(GET_REQUEST)?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply)?;
    assert!(reply.starts_with(OK), "{reply}");
    let (_, body) = reply.split_once(HEAD_END).unwrap_or_default();
    Ok(serde_json::from_str(body)?)
}

/// The text of `request` in the envelope that Claude puts around it.
fn envelope(request: &Value) -> io::Result<String> {
    let text = field(request, "message")?;
    Ok(format!(
        "<cross-session-message from=\"a\" from-name=\"b\">\n{text}\n</cross-session-message>"
    ))
}

/// Gives `envelope` to the address of `request`, as Claude does for the approved tool call.
fn submit(request: &Value, envelope: &str) -> io::Result<Submitted> {
    let address = field(request, "to")?;
    let frame = json!({
        "type": "user",
        "priority": "next",
        "message": { "role": "user", "content": envelope },
    });
    let frame = format!("{frame}\n");
    let mut courier = connect(address.strip_prefix(UDS_PREFIX).unwrap_or(address))?;
    courier.write_all(frame.as_bytes())?;
    courier.shutdown(Shutdown::Write)?;
    Ok(Submitted { courier, frame })
}

/// Requires that the connection of the Courier ends with no byte.
fn assert_no_reply(courier: &mut UnixStream) -> io::Result<()> {
    let mut reply = String::new();
    courier.read_to_string(&mut reply)?;
    assert_eq!(reply, "");
    Ok(())
}

fn connect(socket: &str) -> io::Result<UnixStream> {
    let stream = UnixStream::connect(socket)?;
    stream.set_read_timeout(Some(WAIT_LIMIT))?;
    Ok(stream)
}

/// The text of the field `name`.
fn field<'value>(value: &'value Value, name: &str) -> io::Result<&'value str> {
    value[name]
        .as_str()
        .ok_or_else(|| io::Error::other(format!("no text `{name}`: {value}")))
}
