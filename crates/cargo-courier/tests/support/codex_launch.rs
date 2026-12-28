//! Events at the launch of the unit.

use std::fs;
use std::fs::File;
use std::fs::TryLockError;
use std::io;
use std::io::Write;
use std::os::fd::AsFd;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::process::Child;
use std::process::Command;
use std::process::Output;
use std::process::Stdio;
use std::time::Duration;

use rustix::event;
use rustix::event::PollFd;
use rustix::event::PollFlags;
use rustix::event::Timespec;
use rustix::fs::inotify;
use rustix::fs::inotify::WatchFlags;

use super::codex_unit::Account;

const LAUNCH_SIGNAL: &[u8] = b"started\n";
const RELEASE: &str = "release";

fn watch(path: &Path, flags: WatchFlags) -> io::Result<OwnedFd> {
    let events = inotify::init(inotify::CreateFlags::CLOEXEC)?;
    inotify::add_watch(&events, path, flags)?;
    Ok(events)
}

/// The timeout bounds a broken fixture.
fn require_input(source: &impl AsFd) -> io::Result<()> {
    let limit = Timespec::try_from(Duration::from_secs(30)).map_err(io::Error::other)?;
    let mut sources = [PollFd::new(source, PollFlags::IN)];
    if event::poll(&mut sources, Some(&limit))? == 0 {
        return Err(io::ErrorKind::TimedOut.into());
    }
    Ok(())
}

fn require_event(events: &OwnedFd) -> io::Result<()> {
    require_input(events)?;
    let mut bytes = [0_u8; 4096];
    rustix::io::read(events, &mut bytes[..])?;
    Ok(())
}

fn require_launch(pipe: &File) -> io::Result<()> {
    require_input(pipe)?;
    let mut bytes = [0_u8; LAUNCH_SIGNAL.len()];
    let count = rustix::io::read(pipe, &mut bytes[..])?;
    if &bytes[..count] != LAUNCH_SIGNAL {
        return Err(io::Error::other("invalid launch signal"));
    }
    Ok(())
}

fn launch(account: &Account, command: &mut Command) -> io::Result<Child> {
    let path = account.machine.root().join("launch");
    let pipe = named_pipe(&path)?;
    let mut sender = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .inspect_err(|_| {
            let _ = fs::remove_file(&path);
        })?;
    let reported = require_launch(&pipe);
    let removed = fs::remove_file(path);
    if let Err(error) = reported.and(removed) {
        let _ = sender.kill();
        let _ = sender.wait();
        return Err(error);
    }
    Ok(sender)
}

fn named_pipe(pipe: &Path) -> io::Result<File> {
    let status = Command::new("mkfifo").arg(pipe).status()?;
    assert!(status.success(), "{status}");
    File::options().read(true).write(true).open(pipe)
}

/// Stop the sender during the launch command, before the socket exists.
pub(super) fn interrupt(account: &Account, command: &mut Command) -> io::Result<()> {
    let path = account.machine.root().join(RELEASE);
    let release = named_pipe(&path)?;
    let mut sender = launch(account, command)?;
    sender.kill()?;
    sender.wait()?;
    // Keep the fixture in its read until the sender can no longer start a check.
    drop(release);
    fs::remove_file(path)
}

/// Hold the first launch until the other sender opens the same lock.
pub(super) fn together(account: &Account, second: &mut Command) -> io::Result<(Output, Output)> {
    let mut release = named_pipe(&account.machine.root().join(RELEASE))?;
    let lock = account.machine.runtime().join("cargo-courier-codex.lock");
    let probe = File::create(&lock)?;
    let first = launch(account, &mut account.direct())?;
    let other = start_second(&probe, &lock, second);
    drop(probe);
    writeln!(release, "continue")?;
    let first = first.wait_with_output()?;
    let (sender, opened) = other?;
    let output = sender.wait_with_output()?;
    opened?;
    Ok((first, output))
}

fn start_second(
    probe: &File,
    lock: &Path,
    second: &mut Command,
) -> io::Result<(Child, io::Result<()>)> {
    if !matches!(probe.try_lock(), Err(TryLockError::WouldBlock)) {
        return Err(io::Error::other(
            "the first sender does not hold the runtime lock",
        ));
    }
    let events = watch(lock, WatchFlags::OPEN)?;
    let sender = second.env("SECOND_SENDER", "yes").spawn()?;
    Ok((sender, require_event(&events)))
}
