use std::io;
use std::io::Error;
use std::io::ErrorKind;
use std::io::Read;
use std::process::Child;
use std::process::Command;
use std::process::ExitStatus;
use std::process::Output;
use std::process::Stdio;
use std::sync::mpsc;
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

pub(crate) fn run(command: &mut Command, limit: Duration) -> Result<Output, ChildError> {
    let started = Instant::now();
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(ChildError::Start)?;
    let mut stderr = Vec::new();
    let result = collect(limit, &mut child, started, &mut stderr);
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let (status, stdout) = result?;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

enum PipeOutput {
    Stdout(Vec<u8>),
    Stderr(Vec<u8>),
}

fn collect(
    limit: Duration,
    child: &mut Child,
    started: Instant,
    stderr: &mut Vec<u8>,
) -> Result<(ExitStatus, Vec<u8>), ChildError> {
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
    let mut bytes = Vec::new();
    loop {
        let remaining = limit.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err(ChildError::Timeout(std::mem::take(stderr)));
        }
        match receive.recv_timeout(remaining) {
            Ok(Ok(PipeOutput::Stdout(chunk))) => bytes.extend(chunk),
            Ok(Ok(PipeOutput::Stderr(chunk))) => stderr.extend(chunk),
            Ok(Err(error)) => return Err(error.into()),
            Err(RecvTimeoutError::Timeout) => {
                return Err(ChildError::Timeout(std::mem::take(stderr)));
            },
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    // A child can close both pipes and then stop. On macOS, `waitid` with `WEXITED` also returns
    // for a stopped child, so only `Child::try_wait` shows the end.
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok((status, bytes));
        }
        let remaining = limit.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err(ChildError::Timeout(std::mem::take(stderr)));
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
    use std::fs;
    use std::process::Command;
    use std::process::Output;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use rustix::process::Pid;
    use rustix::process::Signal;
    use tempfile::TempDir;

    use super::ChildError;
    use crate::constants::BASH;

    type TestResult = Result<(), Box<dyn Error>>;

    const REPLY_LIMIT: Duration = Duration::from_secs(5);
    const ENDED_CHILD_LIMIT: Duration = Duration::from_secs(2);
    /// The child needs about 3 ms to stop, so it stops long before this limit.
    const STOPPED_CHILD_LIMIT: Duration = Duration::from_millis(700);

    /// Run `script` in a thread, and kill the child if `super::run` does not return.
    fn run_script(
        script: &str,
        limit: Duration,
    ) -> Result<Result<Output, ChildError>, Box<dyn Error>> {
        let dir = TempDir::new()?;
        let mut command = Command::new(BASH);
        command
            .args(["-c", &format!("echo $$ >pid\n{script}")])
            .current_dir(dir.path());
        let (send, receive) = mpsc::channel();
        let runner = thread::spawn(move || {
            let _ = send.send(super::run(&mut command, limit));
        });
        let reply = receive.recv_timeout(REPLY_LIMIT);
        if reply.is_err() {
            let pid = fs::read_to_string(dir.path().join("pid"))?.trim().parse()?;
            let pid = Pid::from_raw(pid).ok_or("the child wrote no pid")?;
            rustix::process::kill_process(pid, Signal::KILL)?;
        }
        let _ = runner.join();
        Ok(reply?)
    }

    #[test]
    fn stopped_child_with_closed_pipes_times_out() -> TestResult {
        let result = run_script(
            "echo fault >&2\nexec 1>&- 2>&-\nkill -STOP $$",
            STOPPED_CHILD_LIMIT,
        )?;
        assert!(
            matches!(&result, Err(ChildError::Timeout(stderr)) if stderr == b"fault\n"),
            "{result:?}"
        );
        Ok(())
    }

    #[test]
    fn child_that_ends_after_its_pipes_close_gives_its_status() -> TestResult {
        let output = run_script(
            "echo out\necho fault >&2\nexec 1>&- 2>&-\nsleep 0.05\nexit 7",
            ENDED_CHILD_LIMIT,
        )??;
        assert_eq!(output.status.code(), Some(7));
        assert_eq!(output.stdout, b"out\n");
        assert_eq!(output.stderr, b"fault\n");
        Ok(())
    }
}
