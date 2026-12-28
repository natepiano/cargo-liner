//! Descriptor-held serialization for every ledger mutation.

use std::cell::Cell;
use std::error::Error;
use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::fs::File;
use std::fs::OpenOptions;
use std::fs::TryLockError;
use std::io::Write;
use std::net::UdpSocket;
use std::path::Path;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::mpsc;
use std::sync::mpsc::Receiver;
use std::sync::mpsc::RecvTimeoutError;
use std::thread;
use std::time::Duration;

use super::FileOperationError;
use super::constants;
use super::constants::ACQUIRE_LEDGER_MUTATION_LOCK;
use super::constants::MUTATION_LOCK_CONTENTION_TOLERANCE_ENVIRONMENT;
use super::constants::MUTATION_LOCK_READY_PATH_ENVIRONMENT;
use super::constants::OPEN_LEDGER_MUTATION_LOCK;
use super::constants::OPEN_LOCK_ACQUISITION_LOG;
use super::constants::OPEN_LOCK_WAIT_LOG;
use super::constants::START_WAITER_LEDGER_MUTATION_LOCK;
use super::constants::WRITE_LOCK_ACQUISITION_LOG;
use super::constants::WRITE_LOCK_WAIT_LOG;
use crate::gate_timing::GateStep;
#[cfg(test)]
use crate::test_work;
#[cfg(test)]
use crate::test_work::Work;

const WAIT_SOCKET: &str = "127.0.0.1:0";

fn send_wait_notification(destination: &str) -> Result<(), MutationLockError> {
    let socket = UdpSocket::bind(WAIT_SOCKET).map_err(MutationLockError::BindNotificationSocket)?;
    socket
        .send_to(b"queued", destination)
        .map_err(|source| MutationLockError::Notification {
            destination: destination.to_owned(),
            source,
        })?;
    Ok(())
}

/// A held advisory lock whose descriptor releases automatically on process death.
#[derive(Debug)]
pub(super) struct MutationLock {
    descriptor: File,
}

/// The notice that `notify_mutation_lock_waits` registers for this process.
static MUTATION_LOCK_WAIT_NOTICE: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

/// Run `notice` each time this process queues on a mutation lock.
///
/// Only the first registration in a process takes effect. The trunk gate registers one for its
/// test deadline (`GATE_DEADLINE_ENVIRONMENT`), so that deadline counts from its worker's wait.
pub(crate) fn notify_mutation_lock_waits(notice: impl Fn() + Send + Sync + 'static) {
    std::mem::drop(MUTATION_LOCK_WAIT_NOTICE.set(Box::new(notice)));
}

#[derive(Clone, Copy)]
enum MutationLockWait {
    CallerLimit,
    TryOnce,
}

thread_local! {
    static MUTATION_LOCK_WAIT: Cell<MutationLockWait> = const { Cell::new(MutationLockWait::CallerLimit) };
}

/// Try each mutation lock once during this operation. Restore the previous policy on return.
pub(crate) fn without_mutation_lock_wait<Output>(operation: impl FnOnce() -> Output) -> Output {
    struct RestoreWait(MutationLockWait);

    impl Drop for RestoreWait {
        fn drop(&mut self) { MUTATION_LOCK_WAIT.set(self.0); }
    }

    let _restore = RestoreWait(MUTATION_LOCK_WAIT.replace(MutationLockWait::TryOnce));
    operation()
}

/// An immediate grant or one kernel-queued acquisition, before applying the caller's deadline.
enum MutationLockRequest {
    Granted(MutationLock),
    Queued(Receiver<std::io::Result<MutationLock>>),
}

/// The result of a wait for the lock of one file.
pub(crate) enum FileLock {
    /// This process holds the lock until it closes the file.
    Locked(File),
    /// Another holder kept the lock for the whole wait.
    Busy,
}

impl MutationLock {
    /// Open and acquire the ledger's mutation lock.
    pub(super) fn acquire(
        lock_path: &Path,
        acquisition_timeout: Duration,
    ) -> Result<Self, MutationLockError> {
        let _step = GateStep::LockWait.enter();
        let acquisition_timeout = match MUTATION_LOCK_WAIT.get() {
            MutationLockWait::CallerLimit => constants::shortened_by_environment(
                MUTATION_LOCK_CONTENTION_TOLERANCE_ENVIRONMENT,
                acquisition_timeout,
            ),
            MutationLockWait::TryOnce => Duration::ZERO,
        };
        match Self::request(lock_path, acquisition_timeout)? {
            MutationLockRequest::Granted(lock) => Ok(lock),
            MutationLockRequest::Queued(receiver) => {
                if let Some(ready_path) = std::env::var_os(MUTATION_LOCK_READY_PATH_ENVIRONMENT) {
                    let ready_path = Path::new(&ready_path);
                    let mut waits = OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(ready_path)
                        .map_err(FileOperationError::at(OPEN_LOCK_WAIT_LOG, ready_path))?;
                    writeln!(waits, "{acquisition_timeout:?}")
                        .map_err(FileOperationError::at(WRITE_LOCK_WAIT_LOG, ready_path))?;
                }
                if let Some(socket_address) =
                    std::env::var_os("CARGO_BERTH_TEST_MUTATION_LOCK_READY_SOCKET")
                {
                    send_wait_notification(&socket_address.to_string_lossy())?;
                }
                match receiver.recv_timeout(acquisition_timeout) {
                    Ok(acquired) => acquired
                        .map_err(FileOperationError::at(
                            ACQUIRE_LEDGER_MUTATION_LOCK,
                            lock_path,
                        ))
                        .map_err(MutationLockError::Io),
                    Err(RecvTimeoutError::Timeout) => {
                        Err(MutationLockError::AcquisitionTimedOut(lock_path.to_owned()))
                    },
                    Err(RecvTimeoutError::Disconnected) => {
                        Err(MutationLockError::Io(FileOperationError::new(
                            ACQUIRE_LEDGER_MUTATION_LOCK,
                            lock_path,
                            std::io::Error::other(
                                "ledger lock waiter stopped before acquiring the lock",
                            ),
                        )))
                    },
                }
            },
        }
    }

    fn request(
        lock_path: &Path,
        acquisition_timeout: Duration,
    ) -> Result<MutationLockRequest, MutationLockError> {
        let descriptor = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)
            .map_err(FileOperationError::at(OPEN_LEDGER_MUTATION_LOCK, lock_path))?;
        if let Some(ready_path) = std::env::var_os(MUTATION_LOCK_READY_PATH_ENVIRONMENT) {
            let path = Path::new(&ready_path).with_extension("acquisitions");
            let mut acquisitions = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .map_err(FileOperationError::at(OPEN_LOCK_ACQUISITION_LOG, &path))?;
            writeln!(acquisitions, "acquire")
                .map_err(FileOperationError::at(WRITE_LOCK_ACQUISITION_LOG, &path))?;
        }
        #[cfg(test)]
        test_work::record(Work::MutationLockAttempt);
        match descriptor.try_lock() {
            Ok(()) => return Ok(MutationLockRequest::Granted(Self { descriptor })),
            Err(TryLockError::Error(error)) => {
                return Err(MutationLockError::Io(FileOperationError::new(
                    ACQUIRE_LEDGER_MUTATION_LOCK,
                    lock_path,
                    error,
                )));
            },
            Err(TryLockError::WouldBlock) => {},
        }
        if acquisition_timeout.is_zero() {
            return Err(MutationLockError::AcquisitionTimedOut(lock_path.to_owned()));
        }
        #[cfg(test)]
        test_work::record(Work::MutationLockWait);
        let receiver = queue_lock(descriptor, |descriptor| Self { descriptor }).map_err(
            FileOperationError::at(START_WAITER_LEDGER_MUTATION_LOCK, lock_path),
        )?;
        if let Some(notice) = MUTATION_LOCK_WAIT_NOTICE.get() {
            notice();
        }
        Ok(MutationLockRequest::Queued(receiver))
    }
}

impl Drop for MutationLock {
    fn drop(&mut self) {
        // Closing the descriptor is sufficient if this explicit unlock fails.
        std::mem::drop(self.descriptor.unlock());
    }
}

/// Queue in the kernel instead of competing with later arrivals after a backoff.
///
/// On timeout the receiver closes. The worker then drops the acquired lock, so an abandoned
/// request can never leave a lock held in the background.
fn queue_lock<Held: Send + 'static>(
    file: File,
    hold: impl FnOnce(File) -> Held + Send + 'static,
) -> std::io::Result<Receiver<std::io::Result<Held>>> {
    let (sender, receiver) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("ledger-lock-wait".to_owned())
        .spawn(move || {
            let acquired = file.lock().map(|()| hold(file));
            std::mem::drop(sender.send(acquired));
        })?;
    Ok(receiver)
}

/// Lock `file` unless another holder keeps the lock for the whole limit.
pub(crate) fn lock_file_within(file: File, limit: Duration) -> std::io::Result<FileLock> {
    match file.try_lock() {
        Ok(()) => return Ok(FileLock::Locked(file)),
        Err(TryLockError::Error(error)) => return Err(error),
        Err(TryLockError::WouldBlock) if limit.is_zero() => return Ok(FileLock::Busy),
        Err(TryLockError::WouldBlock) => {},
    }
    match queue_lock(file, std::convert::identity)?.recv_timeout(limit) {
        Ok(locked) => locked.map(FileLock::Locked),
        Err(RecvTimeoutError::Timeout) => Ok(FileLock::Busy),
        Err(RecvTimeoutError::Disconnected) => Err(std::io::Error::other(
            "journal lock waiter stopped before acquiring the lock",
        )),
    }
}

/// A failure while acquiring or releasing a descriptor-held mutation lock.
#[derive(Debug)]
pub(crate) enum MutationLockError {
    /// Opening or locking the descriptor failed.
    Io(FileOperationError),
    BindNotificationSocket(std::io::Error),
    Notification {
        destination: String,
        source:      std::io::Error,
    },
    /// Another live holder retained the descriptor for the full retry window.
    AcquisitionTimedOut(PathBuf),
}

impl Display for MutationLockError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => error.fmt(formatter),
            Self::BindNotificationSocket(source) => write!(
                formatter,
                "Cannot bind the ledger mutation lock wait socket at {WAIT_SOCKET}: {source}"
            ),
            Self::Notification {
                destination,
                source,
            } => write!(
                formatter,
                "Cannot send the ledger mutation lock wait notification to UDP destination {destination}: {source}"
            ),
            Self::AcquisitionTimedOut(path) => format_timeout(formatter, path),
        }
    }
}

pub(super) fn format_timeout(formatter: &mut Formatter<'_>, path: &Path) -> fmt::Result {
    write!(
        formatter,
        "Timed out waiting for the ledger lock at {}. Another cargo-berth operation is still running. Please wait for it to finish, then retry.",
        path.display(),
    )
}

impl Error for MutationLockError {}

impl From<FileOperationError> for MutationLockError {
    fn from(error: FileOperationError) -> Self { Self::Io(error) }
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    clippy::panic,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::env;
    use std::fs;
    use std::path::Path;
    use std::thread;
    use std::time::Duration;

    use cargo_berth_test_support::ChildDeadlineExt as _;
    use cargo_berth_test_support::FixtureCommand as Command;
    use tempfile::tempdir;

    use super::MutationLock;
    use super::MutationLockError;

    const HOLDER_LOCK_PATH_ENVIRONMENT: &str = "CARGO_BERTH_TEST_LOCK_PATH";
    const HOLDER_READY_PATH_ENVIRONMENT: &str = "CARGO_BERTH_TEST_READY_PATH";
    const HOLDER_STOP_PATH_ENVIRONMENT: &str = "CARGO_BERTH_TEST_STOP_PATH";
    const HOLDER_TEST_NAME: &str = "ledger::lock::tests::terminated_process_releases_the_lock";
    const LOCK_ACQUISITION_TIMEOUT: Duration = Duration::from_millis(100);
    const READY_WAIT_ATTEMPTS: usize = 100;
    const READY_WAIT_INTERVAL: Duration = Duration::from_millis(10);

    #[test]
    fn failed_wait_notification_names_the_destination() -> Result<(), Box<dyn std::error::Error>> {
        let destination = "127.0.0.1:invalid";
        let error = super::send_wait_notification(destination)
            .err()
            .ok_or("expected a send failure")?;
        let MutationLockError::Notification { source, .. } = &error else {
            return Err(error.into());
        };
        assert_eq!(
            error.to_string(),
            format!(
                "Cannot send the ledger mutation lock wait notification to UDP destination 127.0.0.1:invalid: {source}"
            )
        );
        Ok(())
    }

    #[test]
    fn lock_open_error_names_the_path() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempdir()?;
        let path = root.path().join("missing/mutation.lock");
        let cause = fs::read(&path).err().ok_or("expected missing directory")?;
        let error = MutationLock::acquire(&path, Duration::ZERO)
            .err()
            .ok_or("expected lock failure")?;
        assert_eq!(
            error.to_string(),
            format!(
                "Cannot open the ledger mutation lock at {}: {cause}",
                path.display()
            )
        );
        Ok(())
    }

    #[test]
    fn terminated_process_releases_the_lock() {
        if let Some(lock_path) = env::var_os(HOLDER_LOCK_PATH_ENVIRONMENT) {
            hold_lock_until_terminated(Path::new(&lock_path));
            return;
        }

        let temporary_directory = tempdir().expect("temporary directory should exist");
        let lock_path = temporary_directory.path().join("mutation.lock");
        let ready_path = temporary_directory.path().join("ready");
        let stop_path = temporary_directory.path().join("stop");
        let mut holder = Command::new(env::current_exe().expect("test executable should resolve"))
            .args(["--exact", HOLDER_TEST_NAME, "--nocapture"])
            .env(HOLDER_LOCK_PATH_ENVIRONMENT, &lock_path)
            .env(HOLDER_READY_PATH_ENVIRONMENT, &ready_path)
            .env(HOLDER_STOP_PATH_ENVIRONMENT, &stop_path)
            .spawn()
            .expect("lock holder should start");

        for _ in 0..READY_WAIT_ATTEMPTS {
            if ready_path.is_file() {
                break;
            }
            thread::sleep(READY_WAIT_INTERVAL);
        }
        assert!(ready_path.is_file());
        holder.kill().expect("lock holder should terminate");
        holder
            .bounded_wait()
            .expect("terminated holder should reap");

        assert!(MutationLock::acquire(&lock_path, LOCK_ACQUISITION_TIMEOUT).is_ok());
    }

    #[test]
    fn a_second_holder_times_out_with_the_lock_path() {
        let temporary_directory = tempdir().expect("temporary directory should exist");
        let lock_path = temporary_directory.path().join("mutation.lock");
        let first_holder = MutationLock::acquire(&lock_path, LOCK_ACQUISITION_TIMEOUT)
            .expect("first holder should acquire");

        let error = MutationLock::acquire(&lock_path, Duration::ZERO)
            .expect_err("second holder should time out");
        let message = error.to_string();

        assert!(matches!(error, MutationLockError::AcquisitionTimedOut(_)));
        assert!(message.contains("wait for it to finish"));
        assert!(message.contains("retry"));
        assert!(!message.contains("delete"));
        assert_eq!(
            message,
            format!(
                "Timed out waiting for the ledger lock at {}. Another cargo-berth operation is still running. Please wait for it to finish, then retry.",
                lock_path.display()
            )
        );
        std::mem::drop(first_holder);
    }

    #[test]
    fn queued_writer_acquires_without_a_retry_sleep_after_release() {
        let directory = tempdir().expect("scratch lock directory");
        let path = directory.path().join("mutation.lock");
        let holder =
            MutationLock::acquire(&path, LOCK_ACQUISITION_TIMEOUT).expect("initial holder");
        let counter = crate::test_work::WorkCounter::start();
        let super::MutationLockRequest::Queued(receiver) =
            MutationLock::request(&path, LOCK_ACQUISITION_TIMEOUT).expect("queued request")
        else {
            panic!("a second descriptor must queue while the holder owns the lock");
        };
        std::mem::drop(holder);
        let lock = receiver
            .recv()
            .expect("waiter reports")
            .expect("queued writer acquires");
        let work = counter.finish();
        assert_eq!(work.mutation_lock_attempts, 1);
        assert_eq!(work.mutation_lock_waits, 1);
        std::mem::drop(lock);
    }

    #[test]
    fn timed_out_waiter_cannot_keep_a_later_lock_held() {
        let directory = tempdir().expect("scratch lock directory");
        let path = directory.path().join("mutation.lock");
        let holder =
            MutationLock::acquire(&path, LOCK_ACQUISITION_TIMEOUT).expect("initial holder");
        assert!(matches!(
            MutationLock::acquire(&path, Duration::from_millis(5)),
            Err(MutationLockError::AcquisitionTimedOut(_))
        ));
        std::mem::drop(holder);
        let next = MutationLock::acquire(&path, LOCK_ACQUISITION_TIMEOUT)
            .expect("abandoned waiter releases its descriptor");
        std::mem::drop(next);
    }

    fn hold_lock_until_terminated(lock_path: &Path) {
        let lock_holder = MutationLock::acquire(lock_path, LOCK_ACQUISITION_TIMEOUT)
            .expect("holder should acquire lock");
        let ready_path = env::var_os(HOLDER_READY_PATH_ENVIRONMENT)
            .expect("holder ready path should be provided");
        let stop_path =
            env::var_os(HOLDER_STOP_PATH_ENVIRONMENT).expect("holder stop path should be provided");
        fs::write(ready_path, b"ready").expect("holder should report readiness");
        while !Path::new(&stop_path).exists() {
            thread::sleep(READY_WAIT_INTERVAL);
        }
        std::mem::drop(lock_holder);
    }
}
