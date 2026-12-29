//! Local stream sockets whose transfers end at the deadline of an attempt.

use std::fs::DirBuilder;
use std::io::Error;
use std::io::ErrorKind;
use std::io::Read;
use std::io::Result as IoResult;
use std::io::Write;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::UnixListener;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::path::PathBuf;

use rustix::event;
use rustix::event::PollFd;
use rustix::event::PollFlags;
use rustix::event::Timespec;
use rustix::io;
use rustix::io::Errno;
use rustix::io::FdFlags;
use rustix::net;
use rustix::net::AddressFamily;
use rustix::net::SocketAddrUnix;
use rustix::net::SocketType;

use crate::budget::Deadline;
use crate::constants;
use crate::constants::PRIVATE_FOLDER_MODE;
use crate::constants::SOCKET_PATH_BYTES;
use crate::constants::WRITE_CHUNK_BYTES;
use crate::mailbox::durable;

/// Limits each transfer of a nonblocking socket to the time that the attempt still has.
///
/// The socket stays nonblocking, because macOS refuses a new timeout option after the other end
/// closed the connection, also when bytes are still there to read.
pub(crate) struct TimedStream<'stream> {
    stream:   &'stream UnixStream,
    deadline: Deadline,
}

impl<'stream> TimedStream<'stream> {
    pub(crate) const fn new(stream: &'stream UnixStream, deadline: Deadline) -> Self {
        Self { stream, deadline }
    }

    /// Repeats `transfer` until the socket is ready for it or the deadline passes.
    fn when_ready(
        &self,
        ready: PollFlags,
        mut transfer: impl FnMut(&UnixStream) -> IoResult<usize>,
    ) -> IoResult<usize> {
        loop {
            time_left(&self.deadline)?;
            match transfer(self.stream) {
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    wait(&mut [PollFd::new(self.stream, ready)], &self.deadline)?;
                },
                Err(error) if error.kind() == ErrorKind::Interrupted => {},
                result => return result,
            }
        }
    }
}

impl Read for TimedStream<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> IoResult<usize> {
        self.when_ready(PollFlags::IN, |mut stream| stream.read(buffer))
    }
}

impl Write for TimedStream<'_> {
    fn write(&mut self, bytes: &[u8]) -> IoResult<usize> {
        self.when_ready(PollFlags::OUT, |mut stream| stream.write(bytes))
    }

    fn flush(&mut self) -> IoResult<()> { Ok(()) }
}

impl TimedStream<'_> {
    /// Writes `message` one time. The error says whether a byte left.
    pub(crate) fn write_message(&mut self, message: &[u8]) -> Result<(), WriteError> {
        let mut rest = message;
        while !rest.is_empty() {
            let written = match self.write(&rest[..rest.len().min(WRITE_CHUNK_BYTES)]) {
                Ok(0) => Err(ErrorKind::WriteZero.into()),
                result => result,
            };
            match written {
                Ok(count) => rest = &rest[count..],
                Err(error) if rest.len() == message.len() => {
                    return Err(WriteError::NothingWritten(error));
                },
                Err(error) => return Err(WriteError::Partial(error)),
            }
        }
        Ok(())
    }
}

/// What is known about the bytes of a message that was not written completely.
#[derive(Debug, thiserror::Error)]
pub(crate) enum WriteError {
    /// Proof that no byte left this process.
    #[error(transparent)]
    NothingWritten(Error),
    /// The socket took some of the bytes, so the write is possible.
    #[error(transparent)]
    Partial(Error),
}

/// The system has a fixed length for the address of a local socket.
#[derive(Debug, thiserror::Error)]
#[error("the socket path `{}` has more than {} bytes", .0.display(), SOCKET_PATH_BYTES - 1)]
struct SocketPathError(PathBuf);

/// Waits until one of `sockets` is ready. A signal can end the wait early.
pub(crate) fn wait(sockets: &mut [PollFd<'_>], deadline: &Deadline) -> IoResult<()> {
    let timeout = time_left(deadline)?;
    #[cfg(test)]
    deadline.clock.signal_wait();
    match event::poll(sockets, Some(&timeout)) {
        Ok(_) | Err(Errno::INTR) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Connects without a wait. `UnixStream::connect` has no time limit, and it waits while the queue
/// of the listener is full.
pub(crate) fn connect(path: &Path) -> IoResult<UnixStream> {
    require_short(path)?;
    let address = SocketAddrUnix::new(path)?;
    let socket = net::socket(AddressFamily::UNIX, SocketType::STREAM, None)?;
    io::fcntl_setfd(&socket, FdFlags::CLOEXEC)?;
    let stream = UnixStream::from(socket);
    stream.set_nonblocking(true)?;
    net::connect(&stream, &address)?;
    Ok(stream)
}

/// Creates `folder` and each missing parent for this user only. A link below `base` is an error.
/// When `base` is below the state root, a link between the two or at `base` is an error too.
pub(crate) fn create_folder(base: &Path, folder: &Path) -> IoResult<()> {
    let state_root = constants::state_root()
        .ok()
        .filter(|state_root| base.starts_with(state_root));
    durable::require_folders(state_root.as_deref().unwrap_or(base), folder)
        .map_err(Error::other)?;
    DirBuilder::new()
        .recursive(true)
        .mode(PRIVATE_FOLDER_MODE)
        .create(folder)
}

pub(crate) fn listen(path: &Path) -> IoResult<UnixListener> {
    require_short(path)?;
    let listener = UnixListener::bind(path)?;
    listener.set_nonblocking(true)?;
    Ok(listener)
}

/// Gives the next connection, or `None` when no other end waits now.
pub(crate) fn accept(listener: &UnixListener) -> IoResult<Option<UnixStream>> {
    match listener.accept() {
        Ok((stream, _)) => {
            stream.set_nonblocking(true)?;
            Ok(Some(stream))
        },
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::WouldBlock | ErrorKind::Interrupted | ErrorKind::ConnectionAborted
            ) =>
        {
            Ok(None)
        },
        Err(error) => Err(error),
    }
}

/// The error of the system names neither the path nor the limit.
fn require_short(path: &Path) -> IoResult<()> {
    if path.as_os_str().len() < SOCKET_PATH_BYTES {
        Ok(())
    } else {
        Err(Error::new(
            ErrorKind::InvalidFilename,
            SocketPathError(path.to_owned()),
        ))
    }
}

fn time_left(deadline: &Deadline) -> IoResult<Timespec> {
    let time_left = deadline
        .remaining()
        .map_err(|error| Error::new(ErrorKind::TimedOut, error))?;
    Timespec::try_from(time_left).map_err(Error::other)
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::io::ErrorKind;
    use std::path::Path;
    use std::time::Duration;

    use super::SOCKET_PATH_BYTES;
    use super::connect;
    use super::listen;
    use crate::budget::Deadline;
    use crate::constants::SHUTDOWN_HEADROOM;

    #[test]
    fn a_system_wait_can_end_before_the_deadline() {
        let left = Duration::from_millis(1);
        let deadline = Deadline::after(SHUTDOWN_HEADROOM + left);
        for _ in 0..2 {
            super::wait(&mut [], &deadline).unwrap();
            assert_eq!(deadline.remaining(), Ok(left));
        }
    }

    #[test]
    fn a_path_that_is_too_long_is_named_with_its_limit() {
        let path = "a".repeat(SOCKET_PATH_BYTES);
        let errors = [
            connect(Path::new(&path)).unwrap_err(),
            listen(Path::new(&path)).unwrap_err(),
        ];
        for error in errors {
            assert_eq!(error.kind(), ErrorKind::InvalidFilename);
            assert_eq!(
                error.to_string(),
                format!(
                    "the socket path `{path}` has more than {} bytes",
                    SOCKET_PATH_BYTES - 1
                )
            );
        }
        let error = connect(Path::new(&path[1..])).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::NotFound);
    }
}
