//! Start the waiter and follow mailbox events.

use std::ffi::OsString;
use std::fmt::Arguments;
use std::fs::DirBuilder;
use std::fs::File;
use std::io;
use std::io::Write;
use std::os::fd::OwnedFd;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::ExitCode;

use anyhow::Context;
use anyhow::Result;
use anyhow::bail;
use anyhow::ensure;
use rustix::event;
use rustix::event::PollFd;
use rustix::event::PollFlags;
use rustix::event::Timespec;
use rustix::fs;
use rustix::fs::FlockOperation;
use rustix::fs::inotify;
use rustix::fs::inotify::CreateFlags;
use rustix::fs::inotify::WatchFlags;
use rustix::io::Errno;
use rustix::process;
use rustix::process::Pid;
use rustix::process::Signal;

use super::codex;
use super::codex::Owner;
use super::codex::Session;
use super::constants::EVENT_BYTES;
use super::constants::MAIL_DUE;
use super::constants::PRIVATE_FILE_MODE;
use super::constants::SIGNAL_END;
use super::constants::WAITER_LOCK;
use super::mail;
use super::mail::Deadline;
use super::mail::Pause;
use super::pages;
use crate::constants;
use crate::constants::FAILURE_STATUS;
use crate::constants::NEW;
use crate::constants::PRIVATE_FOLDER_MODE;
use crate::constants::PROGRAM;
use crate::mailbox::MAILBOXES_FOLDER;

enum Agent<'a> {
    Claude,
    Codex(Session<'a>),
}

pub(super) fn message(count: usize) -> String {
    let words = if count == 1 {
        "message waits"
    } else {
        "messages wait"
    };
    format!("{count} {words} {SIGNAL_END}")
}

fn report(line: Arguments<'_>) {
    // The hook can close the error pipe before the waiter ends.
    let _ = writeln!(io::stderr(), "{line}");
}

pub(crate) fn run(args: impl Iterator<Item = OsString>) -> ExitCode {
    let parent = process::getppid();
    let args = args
        .map(OsString::into_string)
        .collect::<Result<Vec<_>, _>>();
    match args
        .map_err(|_| anyhow::anyhow!("invalid UTF-8 argument"))
        .and_then(|args| start(parent, &args))
    {
        Ok(status) => status,
        Err(error) => {
            report(format_args!("{PROGRAM} wait: {error:#}"));
            ExitCode::from(FAILURE_STATUS)
        },
    }
}

fn start(parent: Option<Pid>, args: &[String]) -> Result<ExitCode> {
    let id = args.get(1).context("missing mailbox ID")?;
    ensure!(
        !matches!(id.as_str(), "" | "." | "..") && !id.contains('/'),
        "invalid mailbox ID"
    );
    let agent = match args {
        [kind, _] if kind == "claude" => {
            process::set_parent_process_death_signal(Some(Signal::TERM))
                .context("request SIGTERM on parent exit")?;
            if process::getppid() != parent {
                return Ok(ExitCode::SUCCESS);
            }
            Agent::Claude
        },
        [kind, _, thread, pid, seconds] if kind == "codex" && !thread.is_empty() => {
            match Session::open(thread, pid, seconds)? {
                Owner::Live(session) => Agent::Codex(session),
                Owner::Ended => return Ok(ExitCode::SUCCESS),
            }
        },
        _ => bail!("expected claude <mailbox> or codex <mailbox> <thread> <pid> <seconds>"),
    };
    listen(&agent, id)
}

fn listen(agent: &Agent<'_>, id: &str) -> Result<ExitCode> {
    let root = constants::state_root()?;
    let folder = root.join(MAILBOXES_FOLDER).join(id);
    let new = folder.join(NEW);
    DirBuilder::new()
        .recursive(true)
        .mode(PRIVATE_FOLDER_MODE)
        .create(&new)
        .context("create mailbox")?;
    // Keep one descriptor open until exit. Closing any descriptor for this file releases the lock.
    let lock = lock_file(&folder.join(WAITER_LOCK))?;
    match fs::fcntl_lock(&lock, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => {},
        Err(Errno::AGAIN | Errno::ACCESS) => return Ok(ExitCode::SUCCESS),
        Err(error) => return Err(error).context("lock mailbox waiter"),
    }

    let events = inotify::init(CreateFlags::CLOEXEC).context("start inotify")?;
    watch(&events, &new)?;
    watch(&events, &folder)?;
    let mut pause = Pause::Inactive;
    loop {
        if let Agent::Codex(session) = agent
            && codex::ended(&session.pidfd)?
        {
            return Ok(ExitCode::SUCCESS);
        }
        let mut scan = || mail::scan(&folder, id, &events, &mut pause).context("scan mailbox");
        let batch = scan()?;
        if batch.count == 0 {
            let deadline = batch.deadline;
            drop(batch);
            wait_for_mail(&events, agent, deadline)?;
            continue;
        }
        let Agent::Codex(session) = agent else {
            batch.record(&folder)?;
            report(format_args!("{}", message(batch.count)));
            return Ok(ExitCode::from(MAIL_DUE));
        };
        drop(batch);
        let lock = codex::lock(&root)?;
        if codex::ended(&session.pidfd)? {
            return Ok(ExitCode::SUCCESS);
        }
        let due = scan()?;
        if due.count > 0 {
            if codex::ended(&session.pidfd)? {
                return Ok(ExitCode::SUCCESS);
            }
            due.record(&folder)?;
            if let Err(error) =
                codex::signal(&session.home, session.thread, due.count, session.limit)
            {
                report(format_args!("{PROGRAM} wait: codex queue: {error:#}"));
            }
        }
        drop(lock);
    }
}

pub(super) fn lock_file(path: &Path) -> Result<File> {
    File::options()
        .append(true)
        .create(true)
        .mode(PRIVATE_FILE_MODE)
        .open(path)
        .context("open lock file")
}

pub(super) fn watch(events: &OwnedFd, path: &Path) -> Result<i32> {
    inotify::add_watch(events, path, WatchFlags::MOVED_TO).context("watch folder for renames")
}

pub(super) fn poll(fds: &mut [PollFd<'_>], deadline: Deadline) -> Result<usize> {
    loop {
        let timeout = match deadline {
            Deadline::At(due) => Some(Timespec::try_from(due.saturating_sub(mail::now()))?),
            Deadline::OnChange => None,
        };
        match event::poll(fds, timeout.as_ref()) {
            Err(Errno::INTR) => {},
            result => return result.context("poll descriptors"),
        }
    }
}

fn wait_for_mail(events: &OwnedFd, agent: &Agent<'_>, deadline: Deadline) -> Result<()> {
    let mut fds = vec![PollFd::new(events, PollFlags::IN)];
    if let Agent::Codex(session) = agent {
        fds.push(PollFd::new(&session.pidfd, PollFlags::IN));
    }
    pages::release();
    poll(&mut fds, deadline)?;
    if let Some(fd) = fds.first()
        && fd.revents().contains(PollFlags::IN)
    {
        match rustix::io::read(events, &mut [0_u8; EVENT_BYTES][..]) {
            // A new scan also covers an interrupted read.
            Ok(_) | Err(Errno::INTR) => {},
            Err(error) => return Err(error).context("read rename events"),
        }
    }
    Ok(())
}
