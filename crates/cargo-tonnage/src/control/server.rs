//! Owns the control socket and handles requests.

use std::fs;
use std::fs::Metadata;
use std::fs::Permissions;
use std::io;
use std::io::ErrorKind;
use std::io::Write;
use std::os::fd::OwnedFd;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::fs::FileTypeExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::thread;
use std::time::Instant;

use anyhow::Context;
use rustix::fs::FlockOperation;
use rustix::fs::Mode;
use rustix::fs::OFlags;
use rustix::fs::fchmod;
use rustix::fs::flock;
use rustix::fs::open;
use rustix::io::Errno;
use rustix::net;
use rustix::net::AddressFamily;
use rustix::net::Shutdown;
use rustix::net::SocketAddrUnix;
use rustix::net::SocketFlags;
use rustix::net::SocketType;
use thiserror::Error;

use super::line;
use super::request::InvalidRequestLineError;
use super::request::RewalkTarget;
use crate::constants::ANSWER_ERROR_PREFIX;
use crate::constants::ANSWER_OK;
use crate::constants::BINARY_NAME;
use crate::constants::CONTROL_CLIENT_TIMEOUT;
use crate::constants::CONTROL_SOCKET_MODE;
use crate::constants::CONTROL_SOCKET_NAME;
use crate::constants::RUNTIME_DIRECTORY_MODE;
use crate::drive::DriveCommand;
use crate::drive::DriveWorker;
use crate::drive::RewalkDecision;
use crate::roots::LayoutError;
use crate::roots::RootConfig;
use crate::roots::RootLayout;
use crate::roots::SharedLayout;
use crate::text;

/// Why the service has no control socket.
#[derive(Debug, Error)]
enum BindError {
    #[error("another {BINARY_NAME} serves {}", .0.display())]
    InUse(PathBuf),
    #[error("control path {}", .path.display())]
    Socket { path: PathBuf, source: io::Error },
}

/// The socket at which the service takes requests.
#[derive(Debug)]
pub(crate) struct ControlSocket {
    listener: UnixListener,
    socket:   OwnedSocket,
}

/// The socket installed by this service.
#[derive(Debug)]
struct OwnedSocket {
    path:           PathBuf,
    identity:       SocketIdentity,
    directory_lock: OwnedFd,
}

impl Drop for OwnedSocket {
    fn drop(&mut self) {
        if fs::symlink_metadata(&self.path).is_ok_and(|info| self.identity.matches(&info)) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[derive(Debug)]
struct SocketIdentity {
    device: u64,
    inode:  u64,
}

impl From<&Metadata> for SocketIdentity {
    fn from(info: &Metadata) -> Self {
        Self {
            device: info.dev(),
            inode:  info.ino(),
        }
    }
}

impl SocketIdentity {
    fn matches(&self, info: &Metadata) -> bool {
        info.file_type().is_socket() && self.device == info.dev() && self.inode == info.ino()
    }
}

/// A socket with private permissions that does not accept connections yet.
struct BoundControlSocket {
    fd:     OwnedFd,
    socket: OwnedSocket,
}

impl BoundControlSocket {
    /// Ask Linux to use its backlog limit, as `UnixListener::bind` does.
    const KERNEL_BACKLOG_LIMIT: i32 = -1;

    /// Bind the socket and set its mode before it can accept connections.
    fn bind(runtime_directory: &Path) -> Result<Self, BindError> {
        let directory_lock = lock_runtime_directory(runtime_directory)?;
        let path = runtime_directory.join(CONTROL_SOCKET_NAME);
        let failed = |source| BindError::Socket {
            path: path.clone(),
            source,
        };
        remove_stale_socket(&path)?;
        let address = SocketAddrUnix::new(&path).map_err(|source| failed(source.into()))?;
        let fd = net::socket_with(
            AddressFamily::UNIX,
            SocketType::STREAM,
            SocketFlags::CLOEXEC,
            None,
        )
        .map_err(|source| failed(source.into()))?;
        net::bind(&fd, &address).map_err(|source| failed(source.into()))?;
        let info = fs::symlink_metadata(&path).map_err(failed)?;
        let socket = OwnedSocket {
            path,
            identity: SocketIdentity::from(&info),
            directory_lock,
        };
        fchmod(
            &socket.directory_lock,
            Mode::from_bits_truncate(RUNTIME_DIRECTORY_MODE),
        )
        .map_err(|source| BindError::Socket {
            path:   runtime_directory.to_path_buf(),
            source: source.into(),
        })?;
        fs::set_permissions(&socket.path, Permissions::from_mode(CONTROL_SOCKET_MODE)).map_err(
            |source| BindError::Socket {
                path: socket.path.clone(),
                source,
            },
        )?;
        Ok(Self { fd, socket })
    }

    fn start_listening(self) -> Result<ControlSocket, BindError> {
        net::listen(&self.fd, Self::KERNEL_BACKLOG_LIMIT).map_err(|source| BindError::Socket {
            path:   self.socket.path.clone(),
            source: source.into(),
        })?;
        Ok(ControlSocket {
            listener: UnixListener::from(self.fd),
            socket:   self.socket,
        })
    }
}

impl ControlSocket {
    /// Bind the control socket and start listening.
    pub(crate) fn bind(runtime_directory: &Path) -> anyhow::Result<Self> {
        let socket =
            BoundControlSocket::bind(runtime_directory).context("bind the control socket")?;
        socket
            .start_listening()
            .context("listen on the control socket")
    }

    pub(crate) fn stop(&self) { let _ = net::shutdown(&self.listener, Shutdown::Read); }

    #[cfg(test)]
    pub(crate) fn listener_handle(&self) -> io::Result<OwnedFd> {
        Ok(rustix::io::dup(&self.listener)?)
    }

    /// Answer each request without waiting for other clients.
    pub(crate) fn answer_each(
        &self,
        drives: &[DriveWorker],
        roots: &[RootConfig],
        layout: &SharedLayout,
    ) {
        thread::scope(|scope| {
            for client in self.listener.incoming() {
                if let Err(error) = &client
                    && error.kind() == ErrorKind::InvalidInput
                {
                    break;
                }
                let started = client.and_then(|client| {
                    let deadline = Instant::now() + CONTROL_CLIENT_TIMEOUT;
                    thread::Builder::new().spawn_scoped(scope, move || {
                        if let Err(error) = answer(&client, drives, roots, layout, deadline) {
                            eprintln!("{BINARY_NAME}: control request: {error}");
                        }
                    })
                });
                if let Err(error) = started {
                    eprintln!(
                        "{BINARY_NAME}: accept a control client at {}: {error}",
                        self.socket.path.display()
                    );
                }
            }
        });
    }
}

/// Hold the directory lock for the life of the publisher and the socket.
fn lock_runtime_directory(path: &Path) -> Result<OwnedFd, BindError> {
    let failed = |source| BindError::Socket {
        path: path.to_path_buf(),
        source,
    };
    match fs::DirBuilder::new()
        .mode(RUNTIME_DIRECTORY_MODE)
        .create(path)
    {
        Ok(()) => {},
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {},
        Err(error) => return Err(failed(error)),
    }
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let directory = open(path, flags, Mode::empty()).map_err(|error| failed(error.into()))?;
    match flock(&directory, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => {},
        Err(Errno::WOULDBLOCK) => return Err(BindError::InUse(path.to_path_buf())),
        Err(error) => return Err(failed(error.into())),
    }
    Ok(directory)
}

fn remove_stale_socket(path: &Path) -> Result<(), BindError> {
    let failed = |source| BindError::Socket {
        path: path.to_path_buf(),
        source,
    };
    let info = match fs::symlink_metadata(path) {
        Ok(info) => info,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(failed(error)),
    };
    if !info.file_type().is_socket() {
        return Err(failed(io::Error::new(
            ErrorKind::AlreadyExists,
            "the path is not a socket",
        )));
    }
    match UnixStream::connect(path) {
        Ok(_) => Err(BindError::InUse(path.to_path_buf())),
        Err(error) if error.kind() == ErrorKind::ConnectionRefused => {
            let current = fs::symlink_metadata(path).map_err(failed)?;
            if !SocketIdentity::from(&info).matches(&current) {
                return Err(BindError::InUse(path.to_path_buf()));
            }
            fs::remove_file(path).map_err(failed)
        },
        Err(error) => Err(failed(error)),
    }
}

/// Why the service refuses a request.
#[derive(Debug, Error)]
enum RequestError {
    #[error(transparent)]
    InvalidLine(#[from] InvalidRequestLineError),
    #[error(transparent)]
    Layout(#[from] LayoutError),
    #[error("unknown root {}", .0.display())]
    UnknownRoot(PathBuf),
    #[error("the thread of root {} stopped", .0.display())]
    Stopped(PathBuf),
}

fn apply(
    target: &RewalkTarget,
    drives: &[DriveWorker],
    roots: &[RootConfig],
    layout: &SharedLayout,
) -> Result<(), RequestError> {
    if let RewalkTarget::OneRoot(path) = target
        && !drives.iter().any(|drive| drive.mount() == path)
    {
        return Err(RequestError::UnknownRoot(path.clone()));
    }
    let mut current = layout
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let next = RootLayout::read(roots)?;
    let decision = Arc::new(Mutex::new(RewalkDecision::Refused));
    // The workers wait for this decision before using their new exclusions.
    let mut accepted = decision
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for (index, drive) in drives.iter().enumerate() {
        let selected = match target {
            RewalkTarget::AllRoots => true,
            RewalkTarget::OneRoot(path) => drive.mount() == path,
        };
        let excluded = next.exclusions(index);
        if !selected && excluded == current.exclusions(index) {
            continue;
        }
        drive
            .rewalk(DriveCommand::Rewalk {
                decision: Arc::clone(&decision),
                excluded,
            })
            .map_err(|_| RequestError::Stopped(drive.mount().to_path_buf()))?;
    }
    *current = next;
    *accepted = RewalkDecision::Accepted;
    drop(accepted);
    drop(current);
    Ok(())
}

/// Read one request line from `client` and write the answer. A client that
/// sends no line within [`CONTROL_CLIENT_TIMEOUT`] is closed.
fn answer(
    mut client: &UnixStream,
    drives: &[DriveWorker],
    roots: &[RootConfig],
    layout: &SharedLayout,
    deadline: Instant,
) -> io::Result<()> {
    client.set_write_timeout(Some(CONTROL_CLIENT_TIMEOUT))?;
    let line = line::read_line(client, deadline)?;
    if line.is_empty() {
        // The client closed with no request: a check that the service runs.
        return Ok(());
    }
    let answer = match RewalkTarget::parse(&line)
        .map_err(RequestError::from)
        .and_then(|target| apply(&target, drives, roots, layout))
    {
        Ok(()) => format!("{ANSWER_OK}\n"),
        Err(refusal) => format!("{ANSWER_ERROR_PREFIX}{}\n", text::one_line(&refusal)),
    };
    client.write_all(answer.as_bytes())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::fs::File;
    use std::io::ErrorKind;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;
    use std::sync::RwLock;
    use std::sync::mpsc;
    use std::time::Duration;

    use super::BoundControlSocket;
    use super::RequestError;
    use super::RewalkTarget;
    use super::apply;
    use crate::constants::CONTROL_SOCKET_MODE;
    use crate::drive::DriveWake;
    use crate::drive::DriveWork;
    use crate::drive::DriveWorker;
    use crate::roots::Depth;
    use crate::roots::FollowMode;
    use crate::roots::RootConfig;
    use crate::roots::RootLayout;

    #[test]
    fn a_refused_rewalk_keeps_the_workers_on_the_current_layout() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let outer = directory.path().to_path_buf();
        let inner = outer.join("inner");
        let roots = [&outer, &inner].map(|path| RootConfig {
            path:   path.clone(),
            depth:  Depth::Root,
            follow: FollowMode::Measure,
        });
        let layout = Arc::new(RwLock::new(RootLayout::read(&roots)?));
        fs::create_dir(&inner)?;
        let (outer_commands, outer_worker) = mpsc::channel();
        let (inner_commands, inner_worker) = mpsc::channel();
        drop(inner_worker);
        let mut drives = [
            DriveWorker::from_channel(outer, outer_commands),
            DriveWorker::from_channel(inner.clone(), inner_commands),
        ];
        let refused = apply(&RewalkTarget::AllRoots, &drives, &roots, &layout);
        assert!(matches!(refused, Err(RequestError::Stopped(path)) if path == inner));
        let available = DriveWake::After(Duration::ZERO);
        assert!(matches!(
            DriveWork::receive(&outer_worker, &available),
            DriveWork::CheckChanges
        ));
        let exclusions = || {
            layout
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .exclusions(0)
        };
        assert_eq!(exclusions(), [] as [std::path::PathBuf; 0]);

        let (inner_commands, inner_worker) = mpsc::channel();
        drives[1] = DriveWorker::from_channel(inner, inner_commands);
        apply(&RewalkTarget::AllRoots, &drives, &roots, &layout)?;
        assert!(matches!(DriveWork::receive(&outer_worker, &available),
            DriveWork::Rewalk { excluded } if excluded == exclusions() && excluded == [std::path::Path::new("inner")]));
        assert!(matches!(
            DriveWork::receive(&inner_worker, &available),
            DriveWork::Rewalk { .. }
        ));
        Ok(())
    }

    #[test]
    fn the_control_socket_has_private_mode_before_listening() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let parent = File::open(directory.path())?;
        let bound = BoundControlSocket::bind(&crate::fixture::runtime_path(&parent))?;
        let mode = fs::symlink_metadata(&bound.socket.path)?
            .permissions()
            .mode();
        assert_eq!(mode & 0o7777, CONTROL_SOCKET_MODE);
        let connection = UnixStream::connect(&bound.socket.path);
        assert!(
            matches!(&connection, Err(error) if error.kind() == ErrorKind::ConnectionRefused),
            "{connection:?}"
        );

        let listening = bound.start_listening()?;
        assert!(UnixStream::connect(&listening.socket.path).is_ok());
        Ok(())
    }
}
