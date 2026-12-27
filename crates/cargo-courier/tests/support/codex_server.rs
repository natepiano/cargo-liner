//! A Codex server on a local socket for the tests of the Codex route.

use std::fs;
use std::fs::OpenOptions;
use std::io;
use std::io::ErrorKind;
use std::io::Read;
use std::io::Write;
use std::net::Shutdown;
use std::os::unix::net::UnixListener;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::PoisonError;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::thread;
use std::thread::JoinHandle;

use serde_json::Value;
use serde_json::json;

const ACCEPTED: &[u8] = b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\
    Connection: Upgrade\r\n\r\n";
const HEAD_END: &[u8] = b"\r\n\r\n";
/// The size that a reply of `Behavior::DeclareLargeReply` declares.
const LARGE_REPLY_BYTES: u64 = 1_260_000_000;
/// The bits of the second byte of a frame that hold its length.
const LENGTH_BITS: u8 = 0x7f;
/// The mark of a frame whose bytes are changed with a mask.
const MASKED: u8 = 0x80;
pub(crate) const QUEUE_ADD: &str = "thread/queue/add";
/// The length byte of a frame with its length in the next two bytes.
const SHORT_LENGTH: u8 = 126;
const TEXT_FRAME: u8 = 0x81;
/// The length byte of a frame with its length in the next eight bytes.
const WIDE_LENGTH: u8 = 127;

/// What the server does with the queue request.
pub(crate) enum Behavior {
    /// Records the completed input before the reply.
    Complete(PathBuf),
    /// Accepts the message without proof of a read.
    Queue(PathBuf),
    #[cfg(target_os = "linux")]
    SwitchThread(Box<dyn Fn() -> io::Result<()> + Send>),
    Refuse,
    /// Reads nothing after `initialize` of each connection after the first one, and closes it. The
    /// program proves its route with the first connection, so no request can arrive.
    CloseBeforeRequest,
    /// Reads the request and closes the connection with no reply.
    CloseAfterRequest(PathBuf),
    /// Sends the header of a reply that is much too large.
    DeclareLargeReply(PathBuf),
    /// Refuses `initialize` with `experimentalApi`.
    RefuseExperimental,
}

/// A server with the loaded threads `threads`. The drop ends it.
///
/// Other programs of the machine can also connect to the socket. The server counts and records only
/// the connections of the client with the name of this package.
pub(crate) struct CodexServer {
    socket:   PathBuf,
    requests: Arc<Mutex<Vec<Value>>>,
    stopped:  Arc<AtomicBool>,
    /// The connection that the server reads now.
    current:  Arc<Mutex<Option<UnixStream>>>,
    thread:   Option<JoinHandle<()>>,
}

impl CodexServer {
    pub(crate) fn start(socket: &Path, behavior: Behavior, threads: &[&str]) -> io::Result<Self> {
        let listener = UnixListener::bind(socket)?;
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stopped = Arc::new(AtomicBool::new(false));
        let current = Arc::new(Mutex::new(None));
        let connection = Connection {
            behavior,
            threads: threads.iter().copied().map(str::to_owned).collect(),
            requests: Arc::clone(&requests),
        };
        let thread = thread::spawn({
            let stopped = Arc::clone(&stopped);
            let current = Arc::clone(&current);
            move || {
                let mut connections = 0;
                for stream in listener.incoming().flatten() {
                    *current.lock().unwrap_or_else(PoisonError::into_inner) =
                        stream.try_clone().ok();
                    // The drop sets this before it closes the current connection.
                    if stopped.load(Ordering::SeqCst) {
                        break;
                    }
                    // The program can close the connection at each step.
                    let _ = connection.serve(stream, &mut connections);
                    // The copy keeps the connection open for the client.
                    *current.lock().unwrap_or_else(PoisonError::into_inner) = None;
                }
            }
        });
        Ok(Self {
            socket: socket.to_owned(),
            requests,
            stopped,
            current,
            thread: Some(thread),
        })
    }

    /// The parameters of each request of `method` that arrived.
    pub(crate) fn received(&self, method: &str) -> Vec<Value> {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|request| request["method"] == method)
            .map(|request| request["params"].clone())
            .collect()
    }
}

impl Drop for CodexServer {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::SeqCst);
        let current = self
            .current
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(stream) = current {
            // The other end can be closed already.
            let _ = stream.shutdown(Shutdown::Both);
        }
        // The connection ends the wait of the server for a client.
        drop(UnixStream::connect(&self.socket));
        if let Some(thread) = self.thread.take() {
            let result = thread.join();
            // A second panic would hide the text of the first one.
            assert!(
                result.is_ok() || thread::panicking(),
                "the thread of the Codex server failed"
            );
        }
    }
}

struct Connection {
    behavior: Behavior,
    threads:  Vec<String>,
    requests: Arc<Mutex<Vec<Value>>>,
}

impl Connection {
    /// Answers the requests of one connection. It adds the connection to `connections` at the first
    /// request, because the client can close it after each reply.
    fn serve(&self, mut stream: UnixStream, connections: &mut usize) -> io::Result<()> {
        let mut head = Vec::new();
        while !head.ends_with(HEAD_END) {
            head.extend(read_array::<1>(&mut stream)?);
        }
        stream.write_all(ACCEPTED)?;
        let earlier = *connections;
        loop {
            let request = read_request(&mut stream)?;
            if *connections == earlier {
                if request["method"] != "initialize"
                    || request["params"]["clientInfo"]["name"] != env!("CARGO_PKG_NAME")
                {
                    return Ok(());
                }
                *connections += 1;
            }
            self.requests
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(request.clone());
            let method = request["method"].as_str().unwrap_or_default();
            if method == QUEUE_ADD {
                match &self.behavior {
                    Behavior::Complete(path) => append_input(path, &request["params"])?,
                    Behavior::Queue(path)
                    | Behavior::CloseAfterRequest(path)
                    | Behavior::DeclareLargeReply(path) => {
                        // Keep the original file for a later proof. Stop the current check.
                        fs::rename(path, path.with_extension("original"))?;
                        fs::write(path, b"")?;
                    },
                    _ => {},
                }
            }
            let answer = match (method, &self.behavior) {
                #[cfg(target_os = "linux")]
                ("initialize", Behavior::SwitchThread(change)) if earlier == 1 => {
                    change()?;
                    json!({ "result": {} })
                },
                ("initialized", _) => continue,
                ("initialize", Behavior::RefuseExperimental)
                    if request["params"]["capabilities"]["experimentalApi"] == true =>
                {
                    refused()
                },
                (QUEUE_ADD, Behavior::Refuse) => refused(),
                (QUEUE_ADD, Behavior::CloseAfterRequest(_)) => return Ok(()),
                (QUEUE_ADD, Behavior::DeclareLargeReply(_)) => {
                    stream.write_all(&[TEXT_FRAME, WIDE_LENGTH])?;
                    stream.write_all(&LARGE_REPLY_BYTES.to_be_bytes())?;
                    continue;
                },
                ("thread/loaded/list", _) => json!({ "result": { "data": self.threads } }),
                ("thread/read", _) => json!({ "result": { "thread": {
                    "id": request["params"]["threadId"],
                    "threadSource": "user",
                    "ephemeral": false,
                    "parentThreadId": null,
                    "status": { "type": "idle" },
                } } }),
                ("initialize" | QUEUE_ADD, _) => json!({ "result": {} }),
                _ => json!({ "error": { "code": -32_601, "message": "unknown" } }),
            };
            if matches!(self.behavior, Behavior::CloseBeforeRequest) && earlier > 0 {
                // The next write of the client fails, also before the close.
                stream.shutdown(Shutdown::Read)?;
                return write_reply(&mut stream, &request, answer);
            }
            write_reply(&mut stream, &request, answer)?;
        }
    }
}

/// Adds the completed user input for one queue request.
pub(crate) fn append_input(path: &Path, params: &Value) -> io::Result<()> {
    let mut record: Value =
        serde_json::from_str(include_str!("../fixtures/codex_history/completed.jsonl"))?;
    let payload = &mut record["payload"];
    payload["thread_id"] = params["threadId"].clone();
    payload["item"]["client_id"] = params["clientUserMessageId"].clone();
    payload["item"]["content"][0]["text"] = params["input"][0]["text"].clone();
    let mut file = OpenOptions::new().append(true).open(path)?;
    writeln!(file, "{record}")
}

fn refused() -> Value { json!({ "error": { "code": -32_600, "message": "refused" } }) }

fn write_reply(stream: &mut UnixStream, request: &Value, mut answer: Value) -> io::Result<()> {
    answer["id"] = request["id"].clone();
    let text = answer.to_string();
    let length = u16::try_from(text.len()).map_err(io::Error::other)?;
    // The server can use the two byte form for each length.
    stream.write_all(&[TEXT_FRAME, SHORT_LENGTH])?;
    stream.write_all(&length.to_be_bytes())?;
    stream.write_all(text.as_bytes())
}

/// Reads one text frame of the program and takes its mask off.
fn read_request(stream: &mut UnixStream) -> io::Result<Value> {
    let [kind, length] = read_array(stream)?;
    if kind != TEXT_FRAME || length < MASKED {
        return Err(ErrorKind::InvalidData.into());
    }
    let length = match length & LENGTH_BITS {
        SHORT_LENGTH => u16::from_be_bytes(read_array(stream)?).into(),
        WIDE_LENGTH => u64::from_be_bytes(read_array(stream)?),
        length => length.into(),
    };
    let mask: [u8; 4] = read_array(stream)?;
    let mut text = vec![0; usize::try_from(length).map_err(io::Error::other)?];
    stream.read_exact(&mut text)?;
    for (byte, mask) in text.iter_mut().zip(mask.iter().cycle()) {
        *byte ^= mask;
    }
    Ok(serde_json::from_slice(&text)?)
}

fn read_array<const LENGTH: usize>(stream: &mut UnixStream) -> io::Result<[u8; LENGTH]> {
    let mut bytes = [0; LENGTH];
    stream.read_exact(&mut bytes)?;
    Ok(bytes)
}
