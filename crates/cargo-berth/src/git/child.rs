// Deadlines and process-group ownership shared by Git and fixture commands.

use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::io;
use std::io::Error;
use std::io::ErrorKind;
use std::io::Read;
use std::io::Write;
use std::mem;
use std::ops::Range;
use std::os::fd::AsFd;
use std::os::fd::OwnedFd;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Child;
use std::process::Command;
use std::process::ExitStatus;
use std::process::Output;
use std::process::Stdio;
use std::sync::Mutex;
use std::sync::PoisonError;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::sync::mpsc::Receiver;
use std::sync::mpsc::RecvTimeoutError;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use rustix::event::PollFd;
use rustix::event::PollFlags;
use rustix::event::Timespec;
use rustix::process::Signal;
use serde::Serialize;
use serde::Serializer;

use super::constants::CHILD_EXIT;
use super::constants::CHILD_NO_OPTIONAL_LOCKS_ARG as GIT_NO_OPTIONAL_LOCKS_ARG;
use super::constants::GIT_BINARY;
use super::constants::GIT_DIR_PREFIX;
use super::constants::OUTPUT_END;
use super::constants::OUTPUT_READ_BUFFER_SIZE;
use super::constants::PIPE_EOF_DEADLINE;
use super::constants::REAP_CHECK_INTERVAL;
use super::constants::REAP_DEADLINE;
use super::constants::TERMINATION_DEADLINE;
use super::with_spawn_lock;

pub(crate) static GIT_PROCESSES: AtomicU64 = AtomicU64::new(0);
static FINISHED_GIT: Mutex<FinishedGit> = Mutex::new(FinishedGit::EMPTY);

#[derive(Clone, Serialize)]
pub(crate) struct FinishedGit {
    #[serde(rename = "git_ms", serialize_with = "serialize_milliseconds")]
    total:       Duration,
    slowest_git: SlowestGit,
}

impl FinishedGit {
    const EMPTY: Self = Self {
        total:       Duration::ZERO,
        slowest_git: SlowestGit::NoProcess,
    };

    pub(crate) fn snapshot() -> Self {
        FINISHED_GIT
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn record(&mut self, operation: &str, elapsed: Duration) {
        self.total += Duration::from_micros(microseconds(elapsed));
        self.slowest_git.record(operation, elapsed);
    }
}

#[derive(Clone, Serialize)]
#[serde(untagged)]
enum SlowestGit {
    NoProcess,
    Finished {
        operation: String,
        #[serde(rename = "ms", serialize_with = "serialize_milliseconds")]
        elapsed:   Duration,
    },
}

impl SlowestGit {
    fn record(&mut self, operation: &str, elapsed: Duration) {
        if matches!(self, Self::Finished { elapsed: longest, .. } if *longest >= elapsed) {
            return;
        }
        *self = Self::Finished {
            operation: operation.trim_start_matches('-').to_owned(),
            elapsed,
        };
    }
}

#[cfg(test)]
enum DrainScheduling {
    Ready,
    Paused(Receiver<()>),
}

#[cfg(test)]
thread_local! {
    static NEXT_DRAIN: std::cell::RefCell<DrainScheduling> = const {
        std::cell::RefCell::new(DrainScheduling::Ready)
    };
    static DRAINS_AFTER_CLEANUP: std::cell::RefCell<Vec<mpsc::Sender<()>>> = const {
        std::cell::RefCell::new(Vec::new())
    };
}

enum ChildDescription {
    Other(String),
    Git {
        text:      String,
        operation: Range<usize>,
    },
}

impl From<&Command> for ChildDescription {
    fn from(command: &Command) -> Self {
        if command.get_program() != GIT_BINARY {
            let description = std::iter::once(command.get_program())
                .chain(command.get_args())
                .map(|arg| arg.to_string_lossy())
                .collect::<Vec<_>>()
                .join(" ");
            return Self::Other(description);
        }
        let operation = command
            .get_args()
            .find(|argument| {
                *argument != GIT_NO_OPTIONAL_LOCKS_ARG
                    && !argument
                        .as_encoded_bytes()
                        .starts_with(GIT_DIR_PREFIX.as_bytes())
            })
            .unwrap_or_default()
            .to_string_lossy();
        let directory = command.get_current_dir().unwrap_or_else(|| Path::new("."));
        let start = GIT_BINARY.len() + 1;
        Self::Git {
            text:      format!("{GIT_BINARY} {operation} at {}", directory.display()),
            operation: start..start + operation.len(),
        }
    }
}

/// Omit revisions and path arguments from Git diagnostics.
pub(super) fn description(command: &Command) -> String {
    match ChildDescription::from(command) {
        ChildDescription::Other(text) | ChildDescription::Git { text, .. } => text,
    }
}

/// A failure that already identifies the child and its working directory.
#[derive(Debug)]
struct ChildFailure(String);

impl Display for ChildFailure {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result { formatter.write_str(&self.0) }
}

impl std::error::Error for ChildFailure {}

pub(super) fn process_error(command: &str, source: Error) -> Error {
    if let Some(error) = source.get_ref()
        && error.is::<ChildFailure>()
    {
        return source;
    }
    Error::new(
        source.kind(),
        ChildFailure(format!("Cannot run {command}: {source}")),
    )
}

/// A deadline whose error identifies both the child command and the pending work.
pub(super) struct ChildDeadline {
    command: String,
    purpose: &'static str,
    end:     Instant,
}

impl ChildDeadline {
    /// Start a deadline for one named child operation.
    #[must_use]
    pub(super) fn new(command: &str, purpose: &'static str, duration: Duration) -> Self {
        Self {
            command: command.to_owned(),
            purpose,
            end: Instant::now() + duration,
        }
    }

    /// Receive a worker result without waiting past the operation's deadline.
    ///
    /// # Errors
    /// Returns a named timeout, a worker error, or an error if the worker panicked.
    pub(super) fn receive<T>(&self, receiver: &Receiver<io::Result<T>>) -> io::Result<T> {
        match receiver.recv_timeout(self.end.saturating_duration_since(Instant::now())) {
            Ok(result) => result,
            Err(RecvTimeoutError::Timeout) => Err(self.timeout()),
            Err(RecvTimeoutError::Disconnected) => Err(process_error(
                &self.command,
                io::Error::other(format!("worker ended while waiting for {}", self.purpose)),
            )),
        }
    }

    fn timeout(&self) -> Error {
        process_error(
            &self.command,
            io::Error::new(
                ErrorKind::TimedOut,
                format!("deadline exceeded while waiting for {}", self.purpose),
            ),
        )
    }
}

#[derive(Default)]
enum GitTiming {
    #[default]
    Inactive,
    Running {
        started:   Instant,
        operation: Range<usize>,
    },
}

/// An owned child and process group, stopped and reaped on every exit path.
pub(super) struct ChildProcess<Cleanup: DescendantCleanup = OwnedProcessGroup> {
    git_timing: GitTiming,
    child:      Child,
    command:    String,
    cleanup:    GroupCleanup,
    group:      Cleanup,
    output_eof: Vec<OwnedFd>,
}

/// The descendants an owner may terminate when its child exits or times out.
pub(super) trait DescendantCleanup {
    /// Terminate descendants owned by this policy, never the parent's group.
    fn stop_descendants(&self, child_id: u32);

    /// Adopted children do not own their parent's group or all their pipe writers.
    fn owns_process_group(&self) -> bool { false }
}

/// Whether EOF follows owned-group cleanup or still depends on unowned writers.
pub(super) enum PipeCompletion {
    GroupStopped,
    InheritedWritersTerminated,
    UnownedWriters,
}

impl PipeCompletion {
    /// Collect a worker after owned writers have stopped. A process that left the group can
    /// still hold a pipe, so the wait ends at the command's deadline.
    ///
    /// # Errors
    /// Returns the worker's I/O error, a disconnected worker, or a named timeout.
    pub(super) fn receive<T>(
        &self,
        deadline: &ChildDeadline,
        receiver: &Receiver<io::Result<T>>,
    ) -> io::Result<T> {
        if matches!(self, Self::UnownedWriters) {
            return ChildDeadline::new(
                &deadline.command,
                "unowned child output EOF",
                PIPE_EOF_DEADLINE,
            )
            .receive(receiver);
        }
        deadline.receive(receiver)
    }

    /// Report inherited pipe writers independently of worker scheduling.
    ///
    /// # Errors
    /// Returns a named error when cleanup had to terminate inherited pipe writers.
    pub(super) fn check(&self, command: &str) -> io::Result<()> {
        if matches!(self, Self::InheritedWritersTerminated) {
            return Err(process_error(
                command,
                io::Error::other(
                    "child exited with inherited pipe writers still open; terminated the process group before collecting output EOF",
                ),
            ));
        }
        Ok(())
    }
}

/// A private process group created by `ChildProcess::spawn`.
pub(super) struct OwnedProcessGroup;

impl DescendantCleanup for OwnedProcessGroup {
    fn stop_descendants(&self, child_id: u32) { signal_group(child_id, Signal::KILL); }

    fn owns_process_group(&self) -> bool { true }
}

enum GroupCleanup {
    Required,
    Completed,
}

impl ChildProcess<OwnedProcessGroup> {
    /// Spawn in a private process group, preserving the command's configured streams.
    /// The caller owns the spawn lock when it also creates pipes.
    ///
    /// # Errors
    /// Returns the operating system's spawn error.
    pub(super) fn spawn(command: &mut Command) -> io::Result<Self> {
        let description = ChildDescription::from(&*command);
        let started = Instant::now();
        let child = command.process_group(0).spawn()?;
        let mut process = match description {
            ChildDescription::Other(text) => Self::from_child(child, text, OwnedProcessGroup),
            ChildDescription::Git { text, operation } => {
                GIT_PROCESSES.fetch_add(1, Ordering::Relaxed);
                let mut process = Self::from_child(child, text, OwnedProcessGroup);
                process.git_timing = GitTiming::Running { started, operation };
                process
            },
        };
        // Keep close-on-exec read handles even when a drain or protocol worker
        // owns the original streams. EOF is a kernel fact, not worker progress.
        for pipe in process
            .child
            .stdout
            .iter()
            .map(AsFd::as_fd)
            .chain(process.child.stderr.iter().map(AsFd::as_fd))
        {
            process.output_eof.push(pipe.try_clone_to_owned()?);
        }
        Ok(process)
    }
}

impl<Cleanup: DescendantCleanup> ChildProcess<Cleanup> {
    /// Adopt a child with its command description and explicit group ownership.
    #[must_use]
    pub(super) const fn from_child(child: Child, command: String, group: Cleanup) -> Self {
        Self {
            child,
            command,
            git_timing: GitTiming::Inactive,
            cleanup: GroupCleanup::Required,
            group,
            output_eof: Vec::new(),
        }
    }

    /// Access standard-library pipe handles and nonblocking readiness queries.
    pub(super) const fn child_mut(&mut self) -> &mut Child { &mut self.child }

    /// Describe the command in a timeout diagnostic.
    #[must_use]
    pub(super) fn command(&self) -> &str { &self.command }

    /// Limit the collection of this command's output. Create it before the wait for the exit,
    /// so that the exit and the output share one time limit.
    #[must_use]
    pub(super) fn output_deadline(&self, duration: Duration) -> ChildDeadline {
        ChildDeadline::new(&self.command, OUTPUT_END, duration)
    }

    /// Wait for exit without letting a stalled child block the caller indefinitely.
    ///
    /// # Errors
    /// Returns a named timeout or an operating system wait error.
    pub(super) fn wait(&mut self, duration: Duration) -> io::Result<ExitStatus> {
        let result = wait_for_exit(&mut self.child, &self.command, duration);
        if result.is_err() {
            self.terminate(TERMINATION_DEADLINE);
            self.stop();
        } else {
            self.record_git_exit();
        }
        result
    }

    fn record_git_exit(&mut self) {
        if let GitTiming::Running { started, operation } = mem::take(&mut self.git_timing) {
            let elapsed = started.elapsed();
            FINISHED_GIT
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .record(&self.command[operation], elapsed);
        }
    }

    /// Let a late child remove its lock files before `stop` kills it. A stopped child handles
    /// SIGTERM only after SIGCONT. The wait for its exit ends after `duration`.
    fn terminate(&mut self, duration: Duration) {
        if self.group.owns_process_group() {
            signal_group(self.child.id(), Signal::TERM);
            signal_group(self.child.id(), Signal::CONT);
            let _ = wait_for_exit(&mut self.child, &self.command, duration);
        }
    }

    /// Collect output while independently draining both pipes and supplying input.
    ///
    /// # Errors
    /// Returns a named timeout or a pipe, worker, or wait error.
    pub(super) fn output(
        mut self,
        input: Vec<u8>,
        duration: Duration,
        after_exit: impl FnOnce(&mut Self),
    ) -> io::Result<Output> {
        let deadline = self.output_deadline(duration);
        let output = collect_output(
            self.child.stdout.take().map(OwnedFd::from),
            self.child.stderr.take().map(OwnedFd::from),
        )?;
        let stdin = self.child.stdin.take();
        let written = match stdin {
            Some(mut stdin) => worker(move || stdin.write_all(&input))?,
            None => completed(()),
        };
        let status = self.wait(duration)?;
        after_exit(&mut self);
        let completion = self.finish_output()?;
        let OutputStreams { stdout, stderr } = output.receive(&completion, &deadline)?;
        let written = completion.receive(&deadline, &written);
        completion.check(self.command())?;
        match written {
            Err(error) if error.kind() == ErrorKind::BrokenPipe && !status.success() => {},
            result => result?,
        }
        Ok(Output {
            status,
            stdout,
            stderr,
        })
    }

    /// End owned pipe writers after direct-child exit, before collecting worker results.
    ///
    /// # Errors
    /// Returns an operating system error if pipe EOF cannot be inspected.
    pub(super) fn finish_output(&mut self) -> io::Result<PipeCompletion> {
        if matches!(self.cleanup, GroupCleanup::Completed) {
            return Ok(PipeCompletion::GroupStopped);
        }
        let completion = if self.group.owns_process_group() {
            self.output_writers_remain().map(|open| {
                if open {
                    PipeCompletion::InheritedWritersTerminated
                } else {
                    PipeCompletion::GroupStopped
                }
            })
        } else {
            Ok(PipeCompletion::UnownedWriters)
        };
        self.stop();
        completion
    }

    /// Whether a process still holds an output pipe open for writing. This check reads no bytes and
    /// does not wait for a drain.
    ///
    /// # Errors
    /// Returns an operating system error if pipe EOF cannot be inspected.
    pub(super) fn output_writers_remain(&self) -> io::Result<bool> {
        // Darwin registers the EOF filter only when input is requested.
        let mut descriptors: Vec<_> = self
            .output_eof
            .iter()
            .map(|pipe| PollFd::new(pipe, PollFlags::IN))
            .collect();
        loop {
            match rustix::event::poll(&mut descriptors, Some(&Timespec::default())) {
                Ok(_) => {
                    return Ok(descriptors
                        .iter()
                        .any(|descriptor| !descriptor.revents().contains(PollFlags::HUP)));
                },
                Err(rustix::io::Errno::INTR) => {},
                Err(error) => return Err(error.into()),
            }
        }
    }

    /// Kill the group, including inherited pipe writers, then reap the direct child.
    pub(super) fn stop(&mut self) {
        if matches!(self.cleanup, GroupCleanup::Completed) {
            return;
        }
        let _ = self.child.kill();
        self.group.stop_descendants(self.child.id());
        let end = Instant::now() + REAP_DEADLINE;
        if matches!(check_exit_until(&mut self.child, end), Ok(Some(_))) {
            self.record_git_exit();
            self.cleanup = GroupCleanup::Completed;
            #[cfg(test)]
            for continued in DRAINS_AFTER_CLEANUP.take() {
                let _ = continued.send(());
            }
        }
    }
}

impl<Cleanup: DescendantCleanup> Drop for ChildProcess<Cleanup> {
    fn drop(&mut self) { self.stop(); }
}

fn microseconds(elapsed: Duration) -> u64 { u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX) }

pub(super) fn add_microseconds(total: &AtomicU64, elapsed: Duration) {
    total.fetch_add(microseconds(elapsed), Ordering::Relaxed);
}

fn signal_group(group: u32, signal: Signal) {
    if let Ok(group) = i32::try_from(group)
        && let Some(group) = rustix::process::Pid::from_raw(group)
    {
        let _ = rustix::process::kill_process_group(group, signal);
    }
}

/// Run a pipe task whose result is received through a `ChildDeadline`.
///
/// # Errors
/// Returns an error if the operating system cannot start the worker.
pub(super) fn worker<T: Send + 'static>(
    operation: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<Receiver<io::Result<T>>> {
    let (sender, receiver) = mpsc::channel();
    thread::Builder::new()
        .name("child-pipe".to_owned())
        .spawn(move || {
            let _ = sender.send(operation());
        })?;
    Ok(receiver)
}

/// Drain an optional standard-library pipe on a worker, never on its waiting caller.
///
/// # Errors
/// Returns an error if the pipe worker cannot start.
pub(super) fn drain(
    pipe: Option<impl Read + Send + 'static>,
) -> io::Result<Receiver<io::Result<Vec<u8>>>> {
    let Some(mut pipe) = pipe else {
        return Ok(completed(Vec::new()));
    };
    #[cfg(test)]
    let scheduling = NEXT_DRAIN.replace(DrainScheduling::Ready);
    worker(move || {
        #[cfg(test)]
        if let DrainScheduling::Paused(continued) = scheduling {
            continued.recv().map_err(io::Error::other)?;
        }
        let mut bytes = Vec::new();
        pipe.read_to_end(&mut bytes)?;
        Ok(bytes)
    })
}

/// The output streams collected from one command.
struct OutputStreams {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// The active output pipes select one bounded collection path.
enum CommandOutputPipes {
    NoPipes,
    Stdout(Receiver<io::Result<Vec<u8>>>),
    Stderr(Receiver<io::Result<Vec<u8>>>),
    Both(Receiver<io::Result<OutputStreams>>),
}

impl CommandOutputPipes {
    fn receive(
        self,
        completion: &PipeCompletion,
        deadline: &ChildDeadline,
    ) -> io::Result<OutputStreams> {
        match self {
            Self::NoPipes => Ok(OutputStreams {
                stdout: Vec::new(),
                stderr: Vec::new(),
            }),
            Self::Stdout(output) => Ok(OutputStreams {
                stdout: completion.receive(deadline, &output)?,
                stderr: Vec::new(),
            }),
            Self::Stderr(output) => Ok(OutputStreams {
                stdout: Vec::new(),
                stderr: completion.receive(deadline, &output)?,
            }),
            Self::Both(output) => completion.receive(deadline, &output),
        }
    }
}

/// A command output pipe remains open until its last writer closes it.
enum OutputPipe {
    Open { pipe: OwnedFd, bytes: Vec<u8> },
    Complete(Vec<u8>),
}

impl OutputPipe {
    fn new(pipe: Option<OwnedFd>) -> io::Result<Self> {
        match pipe {
            Some(pipe) => {
                rustix::io::ioctl_fionbio(&pipe, true)?;
                Ok(Self::Open {
                    pipe,
                    bytes: Vec::new(),
                })
            },
            None => Ok(Self::Complete(Vec::new())),
        }
    }

    fn register<'pipe>(&'pipe self, descriptors: &mut Vec<PollFd<'pipe>>) {
        if let Self::Open { pipe, .. } = self {
            descriptors.push(PollFd::new(pipe, PollFlags::IN));
        }
    }

    fn read_available(&mut self) -> io::Result<()> {
        let Self::Open { pipe, bytes } = self else {
            return Ok(());
        };
        let mut buffer = [0; OUTPUT_READ_BUFFER_SIZE];
        loop {
            match rustix::io::read(&*pipe, &mut buffer) {
                Ok(0) => break,
                Ok(length) => {
                    bytes.extend_from_slice(&buffer[..length]);
                    return Ok(());
                },
                Err(rustix::io::Errno::INTR) => {},
                Err(rustix::io::Errno::AGAIN) => return Ok(()),
                Err(error) => return Err(error.into()),
            }
        }
        let bytes = std::mem::take(bytes);
        *self = Self::Complete(bytes);
        Ok(())
    }

    fn into_bytes(self) -> io::Result<Vec<u8>> {
        match self {
            Self::Complete(bytes) => Ok(bytes),
            Self::Open { .. } => Err(io::Error::other(
                "output pipe remains open after collection",
            )),
        }
    }
}

/// Collect both active output pipes on one worker without blocking either pipe.
fn collect_output(
    stdout: Option<OwnedFd>,
    stderr: Option<OwnedFd>,
) -> io::Result<CommandOutputPipes> {
    let (stdout, stderr) = match (stdout, stderr) {
        (None, None) => return Ok(CommandOutputPipes::NoPipes),
        (Some(stdout), None) => {
            return drain(Some(std::fs::File::from(stdout))).map(CommandOutputPipes::Stdout);
        },
        (None, Some(stderr)) => {
            return drain(Some(std::fs::File::from(stderr))).map(CommandOutputPipes::Stderr);
        },
        (Some(stdout), Some(stderr)) => (stdout, stderr),
    };
    let mut stdout = OutputPipe::new(Some(stdout))?;
    let mut stderr = OutputPipe::new(Some(stderr))?;
    #[cfg(test)]
    let scheduling = NEXT_DRAIN.replace(DrainScheduling::Ready);
    worker(move || {
        #[cfg(test)]
        if let DrainScheduling::Paused(continued) = scheduling {
            continued.recv().map_err(io::Error::other)?;
        }
        loop {
            let mut descriptors = Vec::with_capacity(2);
            stdout.register(&mut descriptors);
            stderr.register(&mut descriptors);
            if descriptors.is_empty() {
                drop(descriptors);
                return Ok(OutputStreams {
                    stdout: stdout.into_bytes()?,
                    stderr: stderr.into_bytes()?,
                });
            }
            match rustix::event::poll(&mut descriptors, None) {
                Ok(_) => {},
                Err(rustix::io::Errno::INTR) => continue,
                Err(error) => return Err(error.into()),
            }
            let stdout_open = matches!(stdout, OutputPipe::Open { .. });
            let stdout_ready = stdout_open && !descriptors[0].revents().is_empty();
            let stderr_ready = matches!(stderr, OutputPipe::Open { .. })
                && !descriptors[usize::from(stdout_open)].revents().is_empty();
            drop(descriptors);
            if stdout_ready {
                stdout.read_available()?;
            }
            if stderr_ready {
                stderr.read_available()?;
            }
        }
    })
    .map(CommandOutputPipes::Both)
}

fn serialize_milliseconds<S: Serializer>(
    elapsed: &Duration,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_u128(elapsed.as_millis())
}

/// Run a command with bounded exit and output waits.
///
/// # Errors
/// Returns a spawn error, named timeout, or pipe error.
pub(super) fn command_output(command: &mut Command, duration: Duration) -> io::Result<Output> {
    with_spawn_lock(|| {
        ChildProcess::spawn(
            command
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped()),
        )
    })??
    .output(Vec::new(), duration, |_| {})
}

/// Wait for a standard-library child with a named deadline.
///
/// # Errors
/// Returns a named timeout or an operating system wait error. The owner stops
/// the child on error, using its own process-group policy.
pub(super) fn wait_for_exit(
    child: &mut Child,
    command: &str,
    duration: Duration,
) -> io::Result<ExitStatus> {
    if let Some(status) = child.try_wait()? {
        return Ok(status);
    }
    let deadline = ChildDeadline::new(command, CHILD_EXIT, duration);
    #[cfg(target_os = "linux")]
    match rustix::process::pidfd_open(
        rustix::process::Pid::from_child(child),
        rustix::process::PidfdFlags::empty(),
    ) {
        Ok(process) => return wait_with_descriptor(child, &process, &deadline),
        Err(rustix::io::Errno::NOSYS | rustix::io::Errno::PERM) => {},
        Err(error) => return Err(error.into()),
    }
    wait_with_checks(child, &deadline)
}

/// A completed pipe task uses the same collection path without a worker.
fn completed<T>(value: T) -> Receiver<io::Result<T>> {
    let (sender, receiver) = mpsc::channel();
    let _ = sender.send(Ok(value));
    receiver
}

/// Wait on a process descriptor, which becomes readable only when the process ends.
///
/// # Errors
/// Returns a named timeout or an operating system error.
#[cfg(target_os = "linux")]
fn wait_with_descriptor(
    child: &mut Child,
    process: &OwnedFd,
    deadline: &ChildDeadline,
) -> io::Result<ExitStatus> {
    let mut descriptors = [PollFd::new(process, PollFlags::IN)];
    loop {
        let remaining = deadline.end.saturating_duration_since(Instant::now());
        let timeout = Timespec::try_from(remaining).map_err(io::Error::other)?;
        match rustix::event::poll(&mut descriptors, Some(&timeout)) {
            // The child can end before its descriptor reports the end, so check it also at
            // the deadline.
            Ok(_) => return wait_with_checks(child, deadline),
            Err(rustix::io::Errno::INTR) => {},
            Err(error) => return child.try_wait()?.ok_or_else(|| error.into()),
        }
    }
}

/// Wait with checks at short intervals. On macOS, `waitid` with `WEXITED` also returns for a
/// child that only stopped, so only `Child::try_wait` shows the end.
///
/// # Errors
/// Returns a named timeout or an operating system wait error.
fn wait_with_checks(child: &mut Child, deadline: &ChildDeadline) -> io::Result<ExitStatus> {
    check_exit_until(child, deadline.end)?.ok_or_else(|| deadline.timeout())
}

/// Check for the end of a child until `end`. The last check is never before `end`.
///
/// # Errors
/// Returns an operating system wait error.
fn check_exit_until(child: &mut Child, end: Instant) -> io::Result<Option<ExitStatus>> {
    loop {
        let remaining = end.saturating_duration_since(Instant::now());
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if remaining.is_zero() {
            return Ok(None);
        }
        thread::sleep(remaining.min(REAP_CHECK_INTERVAL));
    }
}
