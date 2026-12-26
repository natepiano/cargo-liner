use std::io;
use std::io::Error;
use std::io::ErrorKind;
use std::io::Read;
use std::process::Child;
use std::process::Command;
use std::process::Output;
use std::process::Stdio;
use std::sync::mpsc;
use std::sync::mpsc::Receiver;
use std::sync::mpsc::RecvTimeoutError;
use std::sync::mpsc::Sender;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use crate::constants::EXIT_POLL_INTERVAL;

#[derive(Debug, thiserror::Error)]
pub(crate) enum ChildError {
    #[error("cannot start child: {0}")]
    Start(#[source] Error),
    #[error("child timed out")]
    Timeout(Vec<u8>),
    #[error(transparent)]
    Read(#[from] Error),
}

/// Time that all steps of one child share.
struct TimeLimit {
    started:  Instant,
    duration: Duration,
}

impl TimeLimit {
    fn start(duration: Duration) -> Self {
        Self {
            started: Instant::now(),
            duration,
        }
    }

    fn remaining(&self) -> Duration { self.duration.saturating_sub(self.started.elapsed()) }
}

/// Bytes that a child wrote to its pipes.
#[derive(Default)]
struct PipeContent {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

enum PipeOutput {
    Stdout(Vec<u8>),
    Stderr(Vec<u8>),
}

pub(crate) fn run(command: &mut Command, limit: Duration) -> Result<Output, ChildError> {
    let limit = TimeLimit::start(limit);
    let mut child = start(command)?;
    let result = read_pipes(&mut child, &limit)
        .and_then(|pipe_content| wait_for_end(&mut child, pipe_content, &limit));
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

fn start(command: &mut Command) -> Result<Child, ChildError> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(ChildError::Start)
}

fn read_pipes(child: &mut Child, limit: &TimeLimit) -> Result<PipeContent, ChildError> {
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("missing child stdout"))?;
    let errors = child
        .stderr
        .take()
        .ok_or_else(|| io::Error::other("missing child stderr"))?;
    let (send, receive) = mpsc::channel();
    let output = send.clone();
    thread::spawn(move || read_pipe(stdout, PipeOutput::Stdout, &output));
    thread::spawn(move || read_pipe(errors, PipeOutput::Stderr, &send));
    collect_chunks(&receive, limit)
}

fn collect_chunks(
    receive: &Receiver<io::Result<PipeOutput>>,
    limit: &TimeLimit,
) -> Result<PipeContent, ChildError> {
    let mut pipe_content = PipeContent::default();
    loop {
        match receive.recv_timeout(limit.remaining()) {
            Ok(Ok(PipeOutput::Stdout(chunk))) => pipe_content.stdout.extend(chunk),
            Ok(Ok(PipeOutput::Stderr(chunk))) => pipe_content.stderr.extend(chunk),
            Ok(Err(error)) => return Err(error.into()),
            Err(RecvTimeoutError::Timeout) => break,
            Err(RecvTimeoutError::Disconnected) => return Ok(pipe_content),
        }
        // `recv_timeout` gives a queued chunk also after the limit, so a child that writes all
        // the time ends here.
        if limit.remaining().is_zero() {
            break;
        }
    }
    Err(ChildError::Timeout(pipe_content.stderr))
}

// A child can close both pipes and then stop. On macOS, `waitid` with `WEXITED` also returns
// for a stopped child, so only `Child::try_wait` shows the end.
fn wait_for_end(
    child: &mut Child,
    PipeContent { stdout, stderr }: PipeContent,
    limit: &TimeLimit,
) -> Result<Output, ChildError> {
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Output {
                status,
                stdout,
                stderr,
            });
        }
        let remaining = limit.remaining();
        if remaining.is_zero() {
            return Err(ChildError::Timeout(stderr));
        }
        thread::sleep(remaining.min(EXIT_POLL_INTERVAL));
    }
}

// Send each chunk before EOF. A descendant can keep the pipe open after the deadline.
fn read_pipe(
    mut pipe: impl Read,
    chunk: fn(Vec<u8>) -> PipeOutput,
    send: &Sender<io::Result<PipeOutput>>,
) {
    let mut buffer = [0; 8192];
    loop {
        match pipe.read(&mut buffer) {
            Ok(0) => return,
            Ok(count) => {
                if send.send(Ok(chunk(buffer[..count].to_vec()))).is_err() {
                    return;
                }
            },
            Err(error) if error.kind() == ErrorKind::Interrupted => {},
            Err(error) => {
                let _ = send.send(Err(error));
                return;
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::process::Child;
    use std::process::Command;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use rustix::process::Pid;
    use rustix::process::Signal;
    use rustix::process::WaitId;
    use rustix::process::WaitIdOptions;

    use super::ChildError;
    use super::PipeOutput;
    use super::TimeLimit;
    use crate::constants::BASH;
    use crate::constants::EXIT_POLL_INTERVAL;
    use crate::constants::EXPIRING_LIMIT;
    use crate::constants::HANG_GUARD;

    type TestResult = Result<(), Box<dyn Error>>;

    /// Child that ends with the test.
    struct OwnedChild(Child);

    impl Drop for OwnedChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn script(text: &str) -> Command {
        let mut command = Command::new(BASH);
        command.args(["-c", text]);
        command
    }

    fn wait_until_stopped(pid: Pid) -> TestResult {
        let guard = TimeLimit::start(HANG_GUARD);
        // `NOWAIT` keeps the stop visible to the code under test.
        let options = WaitIdOptions::STOPPED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
        while rustix::process::waitid(WaitId::Pid(pid), options)?.is_none() {
            if guard.remaining().is_zero() {
                return Err("the child did not stop".into());
            }
            thread::sleep(EXIT_POLL_INTERVAL);
        }
        Ok(())
    }

    #[test]
    fn stopped_child_with_closed_pipes_times_out() -> TestResult {
        let mut command = script("echo fault >&2\nexec 1>&- 2>&-\nkill -STOP $$");
        let mut owned = OwnedChild(super::start(&mut command)?);
        let child = &mut owned.0;
        let pid = Pid::from_child(child);
        let pipe_content = super::read_pipes(child, &TimeLimit::start(HANG_GUARD))?;
        wait_until_stopped(pid)?;
        let (send, receive) = mpsc::channel();
        let result = thread::scope(|scope| {
            scope.spawn(move || {
                let limit = TimeLimit::start(EXPIRING_LIMIT);
                let _ = send.send(super::wait_for_end(child, pipe_content, &limit));
            });
            receive.recv_timeout(HANG_GUARD).or_else(|_| {
                // A wait that ignores its limit returns only when the child ends.
                let _ = rustix::process::kill_process(pid, Signal::KILL);
                receive.recv()
            })
        })?;
        assert!(
            matches!(&result, Err(ChildError::Timeout(stderr)) if stderr == b"fault\n"),
            "{result:?}"
        );
        Ok(())
    }

    #[test]
    fn timeout_with_open_pipes_keeps_stderr() -> TestResult {
        let (send, receive) = mpsc::channel();
        send.send(Ok(PipeOutput::Stderr(b"fault\n".into())))?;
        let result = super::collect_chunks(&receive, &TimeLimit::start(Duration::ZERO));
        // A live sender is an open pipe.
        drop(send);
        assert!(
            matches!(&result, Err(ChildError::Timeout(stderr)) if stderr == b"fault\n"),
            "{:?}",
            result.err()
        );
        Ok(())
    }

    #[test]
    fn child_that_ends_after_its_pipes_close_gives_its_status() -> TestResult {
        let mut command = script("echo out\necho fault >&2\nexec 1>&- 2>&-\nsleep 0.05\nexit 7");
        let output = super::run(&mut command, HANG_GUARD)?;
        assert_eq!(output.status.code(), Some(7));
        assert_eq!(output.stdout, b"out\n");
        assert_eq!(output.stderr, b"fault\n");
        Ok(())
    }
}
