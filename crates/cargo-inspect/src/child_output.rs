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
use std::time::Duration;
use std::time::Instant;

use rustix::io::retry_on_intr;
use rustix::process::Pid;
use rustix::process::WaitId;
use rustix::process::WaitIdOptions;
use rustix::process::waitid;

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
    let pid = Pid::from_child(child);
    let exit = send.clone();
    // Keep the child available for kill and wait until both pipes close.
    std::thread::spawn(move || {
        let options = WaitIdOptions::EXITED | WaitIdOptions::NOWAIT;
        if let Err(error) = retry_on_intr(|| waitid(WaitId::Pid(pid), options)) {
            let _ = exit.send(Err(error.into()));
        }
    });
    let output = send.clone();
    std::thread::spawn(move || read_pipe(stdout, PipeOutput::Stdout, &output));
    std::thread::spawn(move || read_pipe(errors, PipeOutput::Stderr, &send));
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
    Ok((child.wait()?, bytes))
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
