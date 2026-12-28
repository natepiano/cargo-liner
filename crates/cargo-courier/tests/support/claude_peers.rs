//! A Courier and a recipient for the Claude route.
//!
//! The process of the caller has both conversations. The caller also makes each command of the
//! route. A step that does not end as it must is an error.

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
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::path::PathBuf;
use std::process;
use std::process::Child;
use std::process::Command;
use std::process::ExitStatus;
use std::process::Stdio;
use std::sync::mpsc;
use std::sync::mpsc::Receiver;
use std::thread;
use std::thread::JoinHandle;

use rustix::process::Pid;
use rustix::process::Signal;
use serde_json::Value;
use serde_json::json;

use super::live_process;
use super::live_process::WaitLimit;

/// The folder of the `listen` endpoints below the folder of the sockets.
const ENDPOINTS: &str = "cargo-courier/claude";
const ENDPOINT_FILE: &str = "endpoint.json";
const GET_REQUEST: &[u8] = b"GET /request HTTP/1.1\r\nContent-Length: 0\r\n\r\n";
/// The end of the head of an HTTP message.
pub(super) const HEAD_END: &str = "\r\n\r\n";
const OK: &str = "HTTP/1.1 200 OK\r\n";
/// The session record of the recipient.
pub(super) const RECIPIENT_RECORD: &str = "recipient.json";
const RECIPIENT_SOCKET: &str = "recipient.sock";
const SEND_TOOL: &str = "SendMessage";
/// The session records below the home folder.
const SESSIONS: &str = ".claude/sessions";
/// A record with no use for the check.
pub(super) const SMALL_RECORD: &str = "{\"a\":[]}\n";
/// The folder of one project with its transcripts below the home folder.
const TRANSCRIPTS: &str = ".claude/projects/project";
const UDS_PREFIX: &str = "uds:";

/// Makes a command of the program from its words.
type MakeCommand<'a> = dyn Fn(&[&str]) -> Command + 'a;

/// Where the commands of the route run, and the two conversations.
pub(crate) struct Scene<'a> {
    /// Makes the command of the program with these words. Its variables name the two folders.
    pub(crate) command:   Box<MakeCommand<'a>>,
    /// The folder of `HOME`.
    pub(crate) home:      &'a Path,
    /// The folder of `XDG_RUNTIME_DIR`. Its path leaves room for the path of a socket.
    pub(crate) runtime:   &'a Path,
    /// The conversation that holds the duty of the Claude delivery.
    pub(crate) courier:   &'a str,
    pub(crate) recipient: &'a str,
}

impl Scene<'_> {
    fn command(&self, words: &[&str]) -> Command {
        let mut command = (self.command)(words);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        command
    }

    /// The folder of the session records.
    pub(super) fn sessions(&self) -> PathBuf { self.home.join(SESSIONS) }

    /// The transcript of the recipient.
    pub(super) fn transcript(&self) -> PathBuf {
        self.home
            .join(TRANSCRIPTS)
            .join(format!("{}.jsonl", self.recipient))
    }

    /// Writes the session record of each conversation, and a transcript with no message.
    fn write_records(&self) -> io::Result<()> {
        let pid = process::id();
        let sessions = self.sessions();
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

/// The two conversations with the `listen` process of the Courier. The drop ends that process.
pub(crate) struct ClaudePeers<'a> {
    pub(super) scene: Scene<'a>,
    listen:           Child,
    /// The lines of `listen`.
    wakes:            Receiver<String>,
    /// The thread that reads those lines. It ends when `listen` ends.
    reader:           Option<JoinHandle<()>>,
    recipient:        UnixListener,
}

/// The input that the Courier gave to a request.
pub(super) struct Submitted {
    /// The connection that waits for the end of the request.
    pub(super) courier: UnixStream,
    frame:              String,
}

impl<'a> ClaudePeers<'a> {
    /// Starts `listen` and waits until it accepts a wake.
    pub(crate) fn start(scene: Scene<'a>) -> io::Result<Self> {
        let recipient = UnixListener::bind(scene.runtime.join(RECIPIENT_SOCKET))?;
        recipient.set_nonblocking(true)?;
        scene.write_records()?;
        // The process of `command` can start `listen` as its child. Their own group holds both.
        let mut listen = scene
            .command(&["listen", "--session", scene.courier])
            .process_group(0)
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
    /// that arrived. `record` gets the envelope and changes the transcript of the recipient.
    pub(super) fn deliver_next_with(
        &self,
        record: impl FnOnce(&str) -> io::Result<()>,
    ) -> io::Result<String> {
        self.deliver(&self.next_request()?, record)
    }

    /// The same for the approved `request`. The recipient closes the connection with no reply, as
    /// a session does.
    pub(super) fn deliver(
        &self,
        request: &Value,
        record: impl FnOnce(&str) -> io::Result<()>,
    ) -> io::Result<String> {
        let envelope = envelope(request)?;
        // `send` cannot write before it has the input of the Courier, so the transcript has its
        // last state before a check.
        record(&envelope)?;
        let Submitted { mut courier, frame } = submit(request, &envelope)?;

        let mut sender = self.accept()?;
        let mut arrived = String::new();
        sender.read_to_string(&mut arrived)?;
        require(arrived == frame, &arrived)?;
        drop(sender);
        require_no_reply(&mut courier)?;
        Ok(field(request, "message")?.to_owned())
    }

    /// Requires that no message waits at the recipient.
    pub(crate) fn require_no_arrival(&self) -> io::Result<()> {
        let arrival = self.recipient.accept().map_err(|error| error.kind());
        require(
            matches!(arrival, Err(ErrorKind::WouldBlock)),
            &format!("{arrival:?}"),
        )
    }

    /// Closes the input of `listen`, which ends the process, and waits for that end. A process that
    /// does not end is stopped, and the result is the error of the wait. A second call has no wait.
    pub(super) fn end_listen(&mut self) -> io::Result<ExitStatus> {
        drop(self.listen.stdin.take());
        let status = live_process::poll(|| self.listen.try_wait());
        if status.is_err() {
            let group = Pid::from_child(&self.listen);
            let _ = rustix::process::kill_process_group(group, Signal::KILL);
            let _ = self.listen.wait();
        }
        // Each process with the pipe is at its end, so the thread ends too.
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        status
    }

    /// Takes the request of the next wake and gets its approval.
    pub(super) fn next_request(&self) -> io::Result<Value> { self.request_at(&self.next_socket()?) }

    /// The socket of the request that the next wake names.
    pub(super) fn next_socket(&self) -> io::Result<String> {
        let wake = match WaitLimit::current() {
            WaitLimit::Measurement(limit) => {
                self.wakes.recv_timeout(limit).map_err(io::Error::other)?
            },
            WaitLimit::Runner => self.wakes.recv().map_err(io::Error::other)?,
        };
        let wake: Value = serde_json::from_str(&wake)?;
        field(&wake, "request_socket").map(str::to_owned)
    }

    /// Takes the request that waits at `socket` and gets its approval.
    pub(super) fn request_at(&self, socket: &str) -> io::Result<Value> {
        let request = get_request(socket)?;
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
        require(
            decision["permissionDecision"] == "allow",
            &decision.to_string(),
        )
    }

    /// Takes the next connection to the recipient.
    fn accept(&self) -> io::Result<UnixStream> {
        let (stream, _) = live_process::poll(|| match self.recipient.accept() {
            Err(error) if error.kind() == ErrorKind::WouldBlock => Ok(None),
            connection => connection.map(Some),
        })?;
        // A connection can have the mode of its listener.
        stream.set_nonblocking(false)?;
        set_read_timeout(&stream)?;
        Ok(stream)
    }

    /// Adds the read record of the message in `envelope`, as an idle conversation does.
    pub(super) fn record(&self, envelope: &str) -> io::Result<()> {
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

    pub(super) fn append(&self, records: &str) -> io::Result<()> {
        let mut transcript = OpenOptions::new()
            .append(true)
            .open(self.scene.transcript())?;
        transcript.write_all(records.as_bytes())
    }
}

impl Drop for ClaudePeers<'_> {
    fn drop(&mut self) { let _ = self.end_listen(); }
}

/// Gets the request that waits at `socket`.
fn get_request(socket: &str) -> io::Result<Value> {
    let mut stream = connect(socket)?;
    stream.write_all(GET_REQUEST)?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply)?;
    require(reply.starts_with(OK), &reply)?;
    let (_, body) = reply.split_once(HEAD_END).unwrap_or_default();
    Ok(serde_json::from_str(body)?)
}

/// The text of `request` in the envelope that Claude puts around it.
pub(super) fn envelope(request: &Value) -> io::Result<String> {
    let text = field(request, "message")?;
    Ok(format!(
        "<cross-session-message from=\"a\" from-name=\"b\">\n{text}\n</cross-session-message>"
    ))
}

/// Gives `envelope` to the address of `request`, as Claude does for the approved tool call.
pub(super) fn submit(request: &Value, envelope: &str) -> io::Result<Submitted> {
    let frame = json!({
        "type": "user",
        "priority": "next",
        "message": { "role": "user", "content": envelope },
    });
    let frame = format!("{frame}\n");
    let mut courier = connect(delivery_socket(request)?)?;
    courier.write_all(frame.as_bytes())?;
    courier.shutdown(Shutdown::Write)?;
    Ok(Submitted { courier, frame })
}

/// The socket that takes the input of the Courier for `request`.
pub(super) fn delivery_socket(request: &Value) -> io::Result<&str> {
    let address = field(request, "to")?;
    Ok(address.strip_prefix(UDS_PREFIX).unwrap_or(address))
}

/// Requires that the connection of the Courier ends with no byte.
pub(super) fn require_no_reply(courier: &mut UnixStream) -> io::Result<()> {
    let mut reply = String::new();
    courier.read_to_string(&mut reply)?;
    require(reply.is_empty(), &reply)
}

/// Gives the error `text` when a step did not end as it must.
pub(super) fn require(holds: bool, text: &str) -> io::Result<()> {
    holds.then_some(()).ok_or_else(|| io::Error::other(text))
}

fn set_read_timeout(stream: &UnixStream) -> io::Result<()> {
    stream.set_read_timeout(match WaitLimit::current() {
        WaitLimit::Runner => None,
        WaitLimit::Measurement(limit) => Some(limit),
    })
}

pub(super) fn connect(socket: &str) -> io::Result<UnixStream> {
    let stream = UnixStream::connect(socket)?;
    set_read_timeout(&stream)?;
    Ok(stream)
}

/// The text of the field `name`.
fn field<'value>(value: &'value Value, name: &str) -> io::Result<&'value str> {
    value[name]
        .as_str()
        .ok_or_else(|| io::Error::other(format!("no text `{name}`: {value}")))
}
