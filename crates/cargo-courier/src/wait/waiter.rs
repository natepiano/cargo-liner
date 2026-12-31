//! Start the waiter and follow mailbox events.

use std::ffi::OsString;
use std::fmt::Arguments;
use std::fs::DirBuilder;
use std::fs::File;
use std::io;
use std::io::Write;
use std::num::NonZeroU64;
use std::os::fd::OwnedFd;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;
use std::time::Instant;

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
use rustix::process::Flock;
use rustix::process::FlockType;
use rustix::process::Pid;
use rustix::process::PidfdFlags;

use super::codex;
use super::codex::Coverage;
use super::codex::QueueResult;
use super::codex::SignalTarget;
use super::constants::EVENT_BYTES;
use super::constants::LOCK_RETRY;
use super::constants::MAIL_DUE;
use super::constants::PRIVATE_FILE_MODE;
use super::constants::SIGNAL_END;
use super::constants::TAKEOVER_LIMIT;
use super::constants::WAITER_LOCK;
use super::mail;
use super::mail::Deadline;
use super::mail::StaffWatch;
use super::pages;
use super::pages::CleanRanges;
use super::unread::UnreadClock;
use crate::constants;
use crate::constants::FAILURE_STATUS;
use crate::constants::NEW;
use crate::constants::PRIVATE_FOLDER_MODE;
use crate::constants::PROGRAM;
use crate::identity::Family;
use crate::mailbox::MAILBOXES_FOLDER;
use crate::notice;
use crate::outcome;
use crate::outcome::Problem;

pub(super) struct Agent {
    pid:      Pid,
    pidfd:    OwnedFd,
    delivery: Delivery,
}

impl Agent {
    pub(super) fn alive(&self) -> bool { matches!(ended(&self.pidfd), Ok(false)) }

    pub(super) const fn family(&self) -> Family {
        match self.delivery {
            Delivery::Claude => Family::Claude,
            Delivery::Codex { .. } => Family::Codex,
        }
    }
}

enum Delivery {
    Claude,
    Codex {
        limit:       Duration,
        retry_delay: Duration,
    },
}

enum Acquisition {
    Acquired,
    Exit,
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
    let args = args
        .map(OsString::into_string)
        .collect::<Result<Vec<_>, _>>();
    match args
        .map_err(|_| Problem::refuse("invalid UTF-8 argument"))
        .and_then(|args| start(&args))
    {
        Ok(status) => status,
        Err(error) => {
            report(format_args!("{PROGRAM} wait: {error}"));
            ExitCode::from(FAILURE_STATUS)
        },
    }
}

fn start(args: &[String]) -> Result<ExitCode, Problem> {
    let id = args
        .get(1)
        .ok_or_else(|| Problem::refuse("missing mailbox ID"))?;
    if matches!(id.as_str(), "" | "." | "..") || id.contains('/') {
        return Err(Problem::refuse("invalid mailbox ID"));
    }
    match args {
        [kind, _, pid] if kind == "claude" => follow(pid, id, Delivery::Claude),
        [kind, _, pid, limit, retry] if kind == "codex" => {
            let delivery = Delivery::Codex {
                limit:       milliseconds("command limit", limit)?,
                retry_delay: milliseconds("retry delay", retry)?,
            };
            follow(pid, id, delivery)
        },
        _ => Err(Problem::refuse(
            "expected claude <mailbox> <pid> or codex <mailbox> <pid> <limit milliseconds> <retry milliseconds>",
        )),
    }
}

fn milliseconds(name: &str, text: &str) -> Result<Duration, Problem> {
    let value = text
        .parse::<NonZeroU64>()
        .map_err(|error| Problem::Refused(format!("invalid {name} in milliseconds: {error}")))?;
    Ok(Duration::from_millis(value.get()))
}

fn follow(number: &str, id: &str, delivery: Delivery) -> Result<ExitCode, Problem> {
    let raw = number
        .parse::<i32>()
        .map_err(|error| Problem::Refused(format!("invalid process ID: {error}")))?;
    if raw <= 0 {
        return Err(Problem::refuse("expected a positive process ID"));
    }
    let pid = Pid::from_raw(raw).ok_or_else(|| Problem::refuse("invalid process ID"))?;
    let pidfd = match process::pidfd_open(pid, PidfdFlags::empty()) {
        Err(Errno::SRCH) => return Ok(ExitCode::SUCCESS),
        result => result.map_err(|error| outcome::failed("watch agent process", error))?,
    };
    if ended(&pidfd)? {
        return Ok(ExitCode::SUCCESS);
    }
    let agent = Agent {
        pid,
        pidfd,
        delivery,
    };
    listen(&agent, id)
}

fn ended(pidfd: &OwnedFd) -> Result<bool, Problem> {
    let mut owner = [PollFd::new(pidfd, PollFlags::IN)];
    Ok(poll(&mut owner, Deadline::At(Duration::ZERO))? != 0)
}

fn acquire(lock: &File, path: &Path, agent: &Agent) -> Result<Acquisition, Problem> {
    let start = Instant::now();
    loop {
        match fs::fcntl_lock(lock, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => return Ok(Acquisition::Acquired),
            Err(Errno::AGAIN | Errno::ACCESS) => {},
            Err(error) => outcome::at("lock mailbox waiter", path, Err(error.into()))?,
        }
        let Delivery::Codex { .. } = &agent.delivery else {
            return Ok(Acquisition::Exit);
        };
        let query = Flock::from(FlockType::WriteLock);
        let holder = process::fcntl_getlk(lock, &query);
        let holder = outcome::at("find mailbox waiter for", path, holder.map_err(Into::into))?;
        if let Some(pid) = holder.and_then(|held| held.pid)
            && matches!(codex::coverage(agent.pid, pid)?, Coverage::SameProcess)
        {
            return Ok(Acquisition::Exit);
        }
        let remaining = TAKEOVER_LIMIT.saturating_sub(start.elapsed());
        if remaining.is_zero() {
            return Ok(Acquisition::Exit);
        }
        let mut owner = [PollFd::new(&agent.pidfd, PollFlags::IN)];
        let deadline = Deadline::At(mail::now() + LOCK_RETRY.min(remaining));
        if poll(&mut owner, deadline)? != 0 {
            return Ok(Acquisition::Exit);
        }
    }
}

fn listen(agent: &Agent, id: &str) -> Result<ExitCode, Problem> {
    let root = constants::state_root().map_err(Problem::refuse)?;
    let folder = root.join(MAILBOXES_FOLDER).join(id);
    let new = folder.join(NEW);
    let created = DirBuilder::new()
        .recursive(true)
        .mode(PRIVATE_FOLDER_MODE)
        .create(&new);
    outcome::at("create mailbox", &new, created)?;
    // Keep one descriptor open until exit. Closing any descriptor for this file releases the lock.
    let path = folder.join(WAITER_LOCK);
    let lock = lock_file(&path)?;
    if matches!(acquire(&lock, &path, agent)?, Acquisition::Exit) {
        return Ok(ExitCode::SUCCESS);
    }
    drop(path);

    let events = inotify::init(CreateFlags::CLOEXEC)
        .map_err(|error| outcome::failed("start inotify", error))?;
    watch(&events, &new)?;
    watch(&events, &folder)?;
    let mut staff = StaffWatch::Inactive;
    let mut clock = UnreadClock::default();
    loop {
        if ended(&agent.pidfd)? {
            return Ok(ExitCode::SUCCESS);
        }
        let scan = |staff: &mut StaffWatch| match mail::scan(&folder, id, &events, staff) {
            Err(Problem::Failed(error)) => {
                outcome::at("scan mailbox", &folder, Err(error)).map_err(Into::into)
            },
            Err(Problem::Refused(reason)) => {
                Err(Problem::Refused(format!("cannot scan mailbox: {reason}")))
            },
            batch => batch,
        };
        let batch = scan(&mut staff)?;
        if batch.count == 0 {
            let deadline = clock.deadline(agent, &folder, id, &batch, &events, &mut staff);
            drop(batch);
            wait_for_mail(&events, &agent.pidfd, deadline)?;
            continue;
        }
        let Delivery::Codex {
            limit,
            retry_delay: delay,
        } = agent.delivery
        else {
            if ended(&agent.pidfd)? {
                return Ok(ExitCode::SUCCESS);
            }
            batch.record(&folder)?;
            report(format_args!("{}", message(batch.count)));
            return Ok(ExitCode::from(MAIL_DUE));
        };
        drop(batch);
        let lock = codex::lock(&root)?;
        if ended(&agent.pidfd)? {
            return Ok(ExitCode::SUCCESS);
        }
        // Check the pause after the account lookup in case a paused row just returned.
        let target = codex::current_target(id, &events, &mut staff)?;
        let due = scan(&mut staff)?;
        if due.count == 0 {
            continue;
        }
        let SignalTarget::Ready { home, thread, name } = &target else {
            drop(due);
            drop(lock);
            wait_for_mail(&events, &agent.pidfd, Deadline::OnChange)?;
            continue;
        };
        if ended(&agent.pidfd)? {
            return Ok(ExitCode::SUCCESS);
        }
        let result = codex::signal(home, thread, due.count, limit);
        let record = match result {
            QueueResult::Queued | QueueResult::TimedOut(_) => due.record(&folder),
            QueueResult::Failed(_) => Ok(()),
        };
        drop(lock);
        drop(due);
        let retry = matches!(result, QueueResult::Failed(_));
        report_signal(&folder, id, name, result);
        record?;
        if retry {
            drop(target);
            retry_delay(&agent.pidfd, delay)?;
        }
    }
}

fn report_signal(folder: &Path, id: &str, name: &str, result: QueueResult) {
    let (error, next) = match result {
        QueueResult::Queued => {
            notice::clear_signal(folder);
            return;
        },
        QueueResult::Failed(error) => (error, "The waiter will try again."),
        QueueResult::TimedOut(error) => (error, "The waiter will not try again."),
    };
    report(format_args!("{PROGRAM} wait: codex queue: {error}"));
    let detail = format!("{error}. {next}");
    if let Err(error) = notice::signal(folder, id, name, &detail) {
        let line = outcome::one_line(&format!("cannot store the signal notice: {error}"));
        report(format_args!("{line}"));
    }
}

/// Only agent exit can interrupt the retry delay.
/// The next scan covers all renames. The normal mail wait drains the events.
fn retry_delay(pidfd: &OwnedFd, delay: Duration) -> Result<(), Problem> {
    let deadline = Deadline::At(mail::now() + delay);
    let mut owner = [PollFd::new(pidfd, PollFlags::IN)];
    poll_with_release(&mut owner, deadline, pages::clean_ranges())?;
    Ok(())
}

pub(super) fn lock_file(path: &Path) -> Result<File, Problem> {
    let file = File::options()
        .append(true)
        .create(true)
        .mode(PRIVATE_FILE_MODE)
        .open(path);
    outcome::at("open lock file", path, file).map_err(Into::into)
}

pub(super) fn watch(events: &OwnedFd, path: &Path) -> Result<i32, Problem> {
    let watch = inotify::add_watch(events, path, WatchFlags::MOVED_TO);
    outcome::at("watch folder for renames", path, watch.map_err(Into::into)).map_err(Into::into)
}

pub(super) fn poll(fds: &mut [PollFd<'_>], deadline: Deadline) -> Result<usize, Problem> {
    poll_with_release(fds, deadline, CleanRanges::default())
}

fn poll_with_release(
    fds: &mut [PollFd<'_>],
    deadline: Deadline,
    mut ranges: CleanRanges,
) -> Result<usize, Problem> {
    loop {
        let timeout = match deadline {
            Deadline::At(due) => Some(
                Timespec::try_from(
                    due.saturating_sub(mail::now())
                        .min(Duration::from_secs(i64::MAX.unsigned_abs())),
                )
                .map_err(|error| {
                    outcome::failed("convert poll timeout", io::Error::other(error))
                })?,
            ),
            Deadline::OnChange => None,
        };
        ranges.release();
        match event::poll(fds, timeout.as_ref()) {
            Err(Errno::INTR) => {},
            Err(error) => return Err(outcome::failed("poll descriptors", error).into()),
            Ok(count) => return Ok(count),
        }
    }
}

fn wait_for_mail(events: &OwnedFd, pidfd: &OwnedFd, deadline: Deadline) -> Result<(), Problem> {
    let mut fds = [
        PollFd::new(events, PollFlags::IN),
        PollFd::new(pidfd, PollFlags::IN),
    ];
    poll_with_release(&mut fds, deadline, pages::clean_ranges())?;
    if let Some(fd) = fds.first()
        && fd.revents().contains(PollFlags::IN)
    {
        match rustix::io::read(events, &mut [0_u8; EVENT_BYTES][..]) {
            // A new scan also covers an interrupted read.
            Ok(_) | Err(Errno::INTR) => {},
            Err(error) => return Err(outcome::failed("read rename events", error).into()),
        }
    }
    Ok(())
}
