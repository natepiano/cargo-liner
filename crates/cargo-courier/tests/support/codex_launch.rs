//! Events at the launch of the unit.

use std::fs::File;
use std::fs::TryLockError;
use std::io;
use std::io::Write;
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

fn watch(path: &Path, flags: WatchFlags) -> io::Result<OwnedFd> {
    let events = inotify::init(inotify::CreateFlags::CLOEXEC)?;
    inotify::add_watch(&events, path, flags)?;
    Ok(events)
}

/// The timeout bounds a broken fixture. Only the file event permits progress.
fn require_event(events: &OwnedFd) -> io::Result<()> {
    let limit = Timespec::try_from(Duration::from_secs(30)).map_err(io::Error::other)?;
    let mut sources = [PollFd::new(events, PollFlags::IN)];
    if event::poll(&mut sources, Some(&limit))? == 0 {
        return Err(io::ErrorKind::TimedOut.into());
    }
    let mut bytes = [0_u8; 4096];
    rustix::io::read(events, &mut bytes[..])?;
    Ok(())
}

fn launch(account: &Account) -> io::Result<Child> {
    account.set("launch", "")?;
    let events = watch(
        &account.machine.root().join("launch"),
        WatchFlags::CLOSE_WRITE,
    )?;
    let mut sender = account
        .direct()
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Err(error) = require_event(&events) {
        let _ = sender.kill();
        let _ = sender.wait();
        return Err(error);
    }
    Ok(sender)
}

/// Stop the sender after the manager accepts the launch but before the socket exists.
pub(super) fn interrupt(account: &Account) -> io::Result<()> {
    let mut sender = launch(account)?;
    sender.kill()?;
    sender.wait()?;
    Ok(())
}

/// Hold the first launch until the other sender opens the same lock.
pub(super) fn together(account: &Account, second: &mut Command) -> io::Result<(Output, Output)> {
    let pipe = account.machine.root().join("release");
    let status = Command::new("mkfifo").arg(&pipe).status()?;
    assert!(status.success(), "{status}");
    let mut release = File::options().read(true).write(true).open(pipe)?;
    let lock = account.machine.runtime().join("cargo-courier-codex.lock");
    let probe = File::create(&lock)?;
    let first = launch(account)?;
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
