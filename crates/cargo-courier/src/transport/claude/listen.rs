//! The `listen` command, which gives each wake of a sender to the Courier.

use std::fs;
use std::io;
use std::io::Error;
use std::io::ErrorKind;
use std::io::Read;
use std::io::Result as IoResult;
use std::io::Write;
use std::num::NonZeroU64;
use std::os::fd::AsFd;
use std::os::unix::net::UnixListener;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process;
use std::process::ExitCode;

use rustix::event;
use rustix::event::PollFd;
use rustix::event::PollFlags;
use rustix::fs::FileType;
use rustix::io as system_io;
use rustix::io::Errno;
use serde::Serialize;
use serde_json::Error as SerdeError;

use super::constants::ENDPOINT_FILE;
use super::constants::ENDPOINT_FILES;
use super::constants::GENERATION_OPTION;
use super::constants::LISTEN_OPTIONS;
use super::constants::NEW_ENDPOINT_FILE;
use super::constants::PROTOCOL_VERSION;
use super::constants::SESSION_OPTION;
use super::constants::UNUSED_INPUT_BYTES;
use super::constants::WAKE_LIMITS;
use super::constants::WAKE_READ_BYTES;
use super::constants::WAKE_SOCKET;
use super::constants::WAKE_TIMEOUT;
use super::endpoint;
use super::endpoint::Endpoint;
use super::endpoint::Wake;
use super::held_folder::HeldFolder;
use super::held_folder::HoldError;
use super::peer::PeerError;
use super::peer::Program;
use super::request::SendFolder;
use crate::bounded;
use crate::bounded::ReadError;
use crate::bounded::json_shape;
use crate::bounded::json_shape::JsonError;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::budget::ReadAllowance;
use crate::cli;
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
use crate::stream;
use crate::stream::TimedStream;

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

impl ListenOptions {
    fn read(arguments: &Arguments) -> Result<Self, OptionError> {
        let read = arguments.read(&LISTEN_OPTIONS)?;
        read.no_words()?;
        let generation = read.required(GENERATION_OPTION)?;
        Ok(Self {
            session:    NativeId::new(Family::Claude, read.required(SESSION_OPTION)?)?,
            generation: generation
                .parse()
                .map_err(|_| OptionError::Generation(generation.to_owned()))?,
        })
    }
}

#[derive(Debug, thiserror::Error)]
enum OptionError {
    #[error(transparent)]
    Argument(#[from] ArgumentError),
    #[error(transparent)]
    Session(#[from] IdentityError),
    #[error("`{0}` is not a delivery generation")]
    Generation(String),
}

#[derive(Debug, thiserror::Error)]
enum ListenError {
    #[error(transparent)]
    Home(#[from] HomeError),
    #[error(transparent)]
    Process(#[from] ProcessError),
    #[error(
        "the standard input is not a pipe or a socket, so it cannot show the end of the Courier"
    )]
    Input,
    #[error("another process listens for this generation")]
    Held,
    #[error("the endpoint of the Courier: {0}")]
    Io(#[from] Error),
    #[error("the endpoint of the Courier: {0}")]
    Form(#[from] SerdeError),
}

impl From<HoldError> for ListenError {
    fn from(error: HoldError) -> Self {
        match error {
            HoldError::Held => Self::Held,
            HoldError::Io(error) => error.into(),
        }
    }
}

/// Why a connection gives no line to the Courier.
#[derive(Debug, thiserror::Error)]
enum ReceiveError {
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

/// The endpoint of one generation. Its folder permits one process, and the drop of the folder
/// removes the files of this generation only.
struct CourierListener {
    run_root:   PathBuf,
    folder:     HeldFolder,
    listener:   UnixListener,
    generation: NonZeroU64,
    program:    Program,
}

impl CourierListener {
    fn start(options: ListenOptions) -> Result<Self, ListenError> {
        let input = rustix::fs::fstat(io::stdin()).map_err(Error::from)?;
        if !matches!(
            FileType::from_raw_mode(input.st_mode),
            FileType::Fifo | FileType::Socket
        ) {
            return Err(ListenError::Input);
        }
        let program = Program::current()?;
        let run_root = constants::run_root()?;
        let folder = HeldFolder::take(
            &endpoint::folder(&run_root, options.generation),
            &ENDPOINT_FILES,
        )?;
        let wake_socket = folder.path().join(WAKE_SOCKET);
        let listener = Self {
            listener: stream::listen(&wake_socket)?,
            run_root,
            folder,
            generation: options.generation,
            program,
        };
        listener.publish(options.session, wake_socket)?;
        if let Err(error) = SendFolder::remove_left(&listener.run_root) {
            cli::print_error(format_args!(
                "{PROGRAM} listen: the folder of a sender that ended stays: {error}"
            ));
        }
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
        let new = self.folder.path().join(NEW_ENDPOINT_FILE);
        fs::write(&new, endpoint)?;
        fs::rename(new, self.folder.path().join(ENDPOINT_FILE))?;
        Ok(())
    }

    /// Blocks until a sender connects or the Courier process ends. It has no timer.
    fn serve(&self) -> Result<(), ListenError> {
        let input = io::stdin();
        loop {
            let mut sockets = [
                PollFd::new(&self.listener, PollFlags::IN),
                PollFd::new(&input, PollFlags::IN),
            ];
            match event::poll(&mut sockets, None) {
                Ok(_) => {},
                Err(Errno::INTR) => continue,
                Err(error) => return Err(Error::from(error).into()),
            }
            if !sockets[1].revents().is_empty() && has_ended(&input)? {
                return Ok(());
            }
            if let Some(stream) = stream::accept(&self.listener)? {
                match self.receive(&stream, &input) {
                    Ok(request) => print(&request)?,
                    Err(error) => {
                        cli::print_error(format_args!("{PROGRAM} listen: {error}"));
                    },
                }
            }
        }
    }

    fn receive(&self, stream: &UnixStream, input: &impl AsFd) -> Result<OpenRequest, ReceiveError> {
        let mut budget = wake_budget();
        self.program.require(stream)?;
        let reader = WakeReader {
            stream,
            input,
            deadline: budget.deadline,
        };
        let text = bounded::read_capped(reader, WAKE_LIMITS.bytes, &mut budget)?;
        let wake: Wake = json_shape::parse(&text, WAKE_LIMITS)?;
        if wake.version != PROTOCOL_VERSION || wake.generation != self.generation {
            return Err(ReceiveError::OtherCourier);
        }
        SendFolder::around(&self.run_root, &wake.request_socket)
            .filter(|folder| folder.request_socket() == wake.request_socket)
            .ok_or(ReceiveError::NoRequest)?;
        Ok(OpenRequest {
            request_socket: wake.request_socket,
        })
    }
}

/// The bytes of one wake. The end of `input` ends the wait for them. A sender that stopped before
/// its wake then does not keep the folder from the next `listen` process.
struct WakeReader<'wake, Input> {
    stream:   &'wake UnixStream,
    input:    &'wake Input,
    deadline: Deadline,
}

impl<Input: AsFd> Read for WakeReader<'_, Input> {
    fn read(&mut self, buffer: &mut [u8]) -> IoResult<usize> {
        loop {
            let mut sockets = [
                PollFd::new(self.stream, PollFlags::IN),
                PollFd::new(self.input, PollFlags::IN),
            ];
            stream::wait(&mut sockets, &self.deadline)?;
            let [stream_ready, input_ready] = sockets.map(|socket| !socket.revents().is_empty());
            if input_ready && has_ended(self.input)? {
                return Err(Error::new(
                    ErrorKind::BrokenPipe,
                    "the Courier ended before the wake arrived",
                ));
            }
            if stream_ready {
                return TimedStream::new(self.stream, self.deadline).read(buffer);
            }
        }
    }
}

/// Reads the part of `input` that is ready and discards it. Data that stays there makes each
/// `poll` return at once, and the end of the input is behind it.
fn has_ended(input: &impl AsFd) -> IoResult<bool> {
    match system_io::read(input, &mut [0; UNUSED_INPUT_BYTES]) {
        Ok(count) => Ok(count == 0),
        Err(Errno::CONNRESET) => Ok(true),
        Err(Errno::INTR | Errno::AGAIN) => Ok(false),
        Err(error) => Err(error.into()),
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

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::io::ErrorKind;
    use std::io::Read;
    use std::io::Write;
    use std::os::unix::net::UnixStream;

    use super::WakeReader;
    use crate::budget::tests;

    const WAKE: &[u8] = b"wake";

    #[test]
    fn the_end_of_the_input_ends_the_wait_for_a_silent_sender() {
        let (_sender, stream) = UnixStream::pair().unwrap();
        let (courier, input) = UnixStream::pair().unwrap();
        drop(courier);
        let mut reader = WakeReader {
            stream:   &stream,
            input:    &input,
            deadline: tests::ample().deadline,
        };
        let error = reader.read(&mut [0; WAKE.len()]).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::BrokenPipe);
    }

    #[test]
    fn data_in_the_input_does_not_end_a_wake() {
        let (mut sender, stream) = UnixStream::pair().unwrap();
        let (mut courier, input) = UnixStream::pair().unwrap();
        courier.write_all(b"text").unwrap();
        sender.write_all(WAKE).unwrap();
        drop(sender);
        let mut reader = WakeReader {
            stream:   &stream,
            input:    &input,
            deadline: tests::ample().deadline,
        };
        let mut wake = Vec::new();
        reader.read_to_end(&mut wake).unwrap();
        assert_eq!(wake, WAKE);
    }
}
