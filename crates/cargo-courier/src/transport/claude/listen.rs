//! The `listen` command, which gives each wake of a sender to the Courier.

use std::fs;
use std::fs::File;
use std::fs::TryLockError;
use std::io;
use std::io::Error;
use std::io::Write;
use std::num::NonZeroU64;
use std::os::unix::net::UnixListener;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::path::PathBuf;
use std::process;
use std::process::ExitCode;

use rustix::event;
use rustix::event::PollFd;
use rustix::event::PollFlags;
use rustix::io::Errno;
use serde::Serialize;
use serde_json::Error as SerdeError;

use super::constants::ENDPOINT_FILE;
use super::constants::GENERATION_OPTION;
use super::constants::LISTEN_OPTIONS;
use super::constants::NEW_ENDPOINT_FILE;
use super::constants::PROTOCOL_VERSION;
use super::constants::SESSION_OPTION;
use super::constants::WAKE_LIMITS;
use super::constants::WAKE_READ_BYTES;
use super::constants::WAKE_SOCKET;
use super::constants::WAKE_TIMEOUT;
use super::endpoint;
use super::endpoint::Endpoint;
use super::endpoint::Wake;
use super::peer::PeerError;
use super::peer::Program;
use super::request::SendFolder;
use super::stream;
use super::stream::TimedStream;
use crate::bounded;
use crate::bounded::ReadError;
use crate::bounded::json_shape;
use crate::bounded::json_shape::JsonError;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::budget::ReadAllowance;
use crate::cli::arguments::ArgumentError;
use crate::cli::arguments::Arguments;
use crate::config::Settings;
use crate::constants;
use crate::constants::HomeError;
use crate::constants::PROGRAM;
use crate::identity::Family;
use crate::identity::IdentityError;
use crate::identity::NativeId;
use crate::process as system_process;
use crate::process::Pid;
use crate::process::ProcessError;

/// Runs until the process at the other end of the standard input ends.
pub(crate) fn run(arguments: Arguments, _: &Settings) -> ExitCode {
    let options = match ListenOptions::read(&arguments) {
        Ok(options) => options,
        Err(error) => return arguments.usage_error(error),
    };
    match CourierListener::start(options).and_then(|listener| listener.serve()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => arguments.failure(error),
    }
}

/// The current conversation and the `delivery_generation` of the Courier.
struct ListenOptions {
    session:    NativeId,
    generation: NonZeroU64,
}

#[derive(Debug, thiserror::Error)]
enum OptionError {
    #[error(transparent)]
    Argument(#[from] ArgumentError),
    #[error("`{0}` is required")]
    Missing(&'static str),
    #[error(transparent)]
    Session(#[from] IdentityError),
    #[error("`{0}` is not a delivery generation")]
    Generation(String),
}

impl ListenOptions {
    fn read(arguments: &Arguments) -> Result<Self, OptionError> {
        let read = arguments.read(&LISTEN_OPTIONS)?;
        if let Some(word) = read.words().first() {
            return Err(ArgumentError::UnexpectedWord(word.clone()).into());
        }
        let required = |name| read.value(name)?.ok_or(OptionError::Missing(name));
        let generation = required(GENERATION_OPTION)?;
        Ok(Self {
            session:    NativeId::new(Family::Claude, required(SESSION_OPTION)?)?,
            generation: generation
                .parse()
                .map_err(|_| OptionError::Generation(generation.to_owned()))?,
        })
    }
}

#[derive(Debug, thiserror::Error)]
enum ListenError {
    #[error(transparent)]
    Home(#[from] HomeError),
    #[error(transparent)]
    Process(#[from] ProcessError),
    #[error("another process listens for this generation")]
    Held,
    #[error("the endpoint of the Courier: {0}")]
    Io(#[from] Error),
    #[error("the endpoint of the Courier: {0}")]
    Form(#[from] SerdeError),
}

/// Why a connection gives no line to the Courier.
#[derive(Debug, thiserror::Error)]
enum WakeError {
    #[error(transparent)]
    Peer(#[from] PeerError),
    #[error(transparent)]
    Read(#[from] ReadError),
    #[error(transparent)]
    Form(#[from] JsonError),
    #[error("the wake is for a different Courier")]
    OtherCourier,
    #[error("the wake does not name the socket of a request")]
    NoRequest,
}

/// The line that the Courier reads.
#[derive(Serialize)]
struct OpenRequest {
    request_socket: PathBuf,
}

/// The endpoint of one generation. The lock on its folder permits one process, and the drop
/// removes the files of this generation only.
struct CourierListener {
    run_root:   PathBuf,
    folder:     PathBuf,
    lock:       File,
    listener:   UnixListener,
    generation: NonZeroU64,
    program:    Program,
}

impl CourierListener {
    fn start(options: ListenOptions) -> Result<Self, ListenError> {
        let program = Program::current()?;
        let run_root = constants::run_root()?;
        let folder = endpoint::folder(&run_root, options.generation);
        stream::create_folder(&folder)?;
        let lock = File::open(&folder)?;
        lock.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => ListenError::Held,
            TryLockError::Error(error) => error.into(),
        })?;
        remove_files(&folder);
        let wake_socket = folder.join(WAKE_SOCKET);
        let listener = Self {
            listener: stream::listen(&wake_socket)?,
            run_root,
            folder,
            lock,
            generation: options.generation,
            program,
        };
        listener.publish(options.session, wake_socket)?;
        Ok(listener)
    }

    /// Writes the endpoint file in one step, after the socket accepts connections.
    fn publish(&self, session: NativeId, wake_socket: PathBuf) -> Result<(), ListenError> {
        let mut budget = wake_budget();
        let pid = system_process::parent(Pid::from(process::id()), &mut budget)?;
        let endpoint = serde_json::to_vec(&Endpoint {
            generation: self.generation,
            session,
            pid,
            start: system_process::process_start(pid, &mut budget)?,
            wake_socket,
        })?;
        let new = self.folder.join(NEW_ENDPOINT_FILE);
        fs::write(&new, endpoint)?;
        fs::rename(new, self.folder.join(ENDPOINT_FILE))?;
        Ok(())
    }

    /// Blocks until a sender connects or the Courier process ends. It has no timer.
    fn serve(&self) -> Result<(), ListenError> {
        let input = io::stdin();
        let mut events = PollFlags::HUP;
        loop {
            let mut sockets = [
                PollFd::new(&self.listener, PollFlags::IN),
                PollFd::new(&input, events),
            ];
            // An input with no other end, for example `/dev/null`, is not polled again.
            let sockets = if events.is_empty() {
                &mut sockets[..1]
            } else {
                &mut sockets[..]
            };
            match event::poll(sockets, None) {
                Ok(_) => {},
                Err(Errno::INTR) => continue,
                Err(error) => return Err(Error::from(error).into()),
            }
            if let Some(input) = sockets.get(1).map(PollFd::revents) {
                if input.contains(PollFlags::HUP) {
                    return Ok(());
                }
                if !input.is_empty() {
                    events = PollFlags::empty();
                }
            }
            if let Some(stream) = stream::accept(&self.listener)? {
                match self.receive(&stream) {
                    Ok(request) => print(&request)?,
                    Err(error) => eprintln!("{PROGRAM} listen: {error}"),
                }
            }
        }
    }

    fn receive(&self, stream: &UnixStream) -> Result<OpenRequest, WakeError> {
        let mut budget = wake_budget();
        self.program.require(stream)?;
        let timed = TimedStream::new(stream, budget.deadline);
        let text = bounded::read_capped(timed, WAKE_LIMITS.bytes, &mut budget)?;
        let wake: Wake = json_shape::parse(&text, WAKE_LIMITS)?;
        if wake.version != PROTOCOL_VERSION || wake.generation != self.generation {
            return Err(WakeError::OtherCourier);
        }
        SendFolder::around(&self.run_root, &wake.request_socket)
            .filter(|folder| folder.request_socket() == wake.request_socket)
            .ok_or(WakeError::NoRequest)?;
        Ok(OpenRequest {
            request_socket: wake.request_socket,
        })
    }
}

impl Drop for CourierListener {
    fn drop(&mut self) {
        remove_files(&self.folder);
        // The folder stays when it holds a file of another program.
        let _ = fs::remove_dir(&self.folder);
        let _ = self.lock.unlock();
    }
}

/// Removes the files of a `listen` process that ended. The caller has the lock of `folder`.
fn remove_files(folder: &Path) {
    for name in [ENDPOINT_FILE, NEW_ENDPOINT_FILE, WAKE_SOCKET] {
        // An absent file is the usual case, and the next use of the path shows another error.
        let _ = fs::remove_file(folder.join(name));
    }
}

fn print(request: &OpenRequest) -> Result<(), ListenError> {
    let mut line = serde_json::to_vec(request)?;
    line.push(b'\n');
    let mut output = io::stdout().lock();
    output.write_all(&line)?;
    Ok(output.flush()?)
}

fn wake_budget() -> Budget {
    Budget {
        reads:    ReadAllowance::new(WAKE_READ_BYTES),
        deadline: Deadline::after(WAKE_TIMEOUT),
    }
}
