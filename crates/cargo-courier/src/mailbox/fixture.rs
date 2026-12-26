//! A mailbox in a temporary folder and the messages of the scenarios.

use std::cell::Cell;
use std::cell::RefCell;
use std::fs;
use std::fs::File;
use std::fs::Permissions;
use std::io;
use std::num::NonZeroU64;
use std::os::unix::fs as unix_fs;
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::process;
use std::time::Duration;
use std::time::UNIX_EPOCH;

use serde_json::Value;
use serde_json::json;
use tempfile::TempDir;

use super::Mailbox;
use super::MailboxError;
use super::constants::DAMAGED_FOLDER;
use super::constants::DELIVERY_FOLDER;
use super::constants::LOCK_FILE;
use super::constants::MAILBOXES_FOLDER;
use super::constants::PENDING_FOLDER;
use super::constants::SCHEDULE_FILE;
use super::index::IndexEntry;
use super::lock::MailboxLock;
use super::pending;
use super::receipts;
use super::schedule::Notice;
use super::schedule::Reservation;
use super::schedule::Schedule;
use crate::bounded::fixture;
use crate::budget::Budget;
use crate::config::Settings;
use crate::constants::PRIVATE_FOLDER_MODE;
use crate::identity::MachineName;
use crate::identity::MailboxId;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::process::Pid;
use crate::process::ProcessIdentity;
use crate::process::process_start;
use crate::wake::constants::SYSTEMCTL;
use crate::wake::constants::SYSTEMD_RUN;
use crate::wake::timer::Timers;

/// The bytes that the reads of one scenario can use.
const READ_BYTES: u64 = 64 * 1_024 * 1_024;
pub(super) const WAIT: Duration = Duration::from_secs(10);

/// The folder with one file for each unit that the service manager does not know.
const ABSENT_UNITS: &str = "absent";
const CALLS_FILE: &str = "calls";
/// The mailbox of most scenarios.
pub(crate) const MAILBOX: &str = "staff-s0a1b2c3d4e5";
/// The other mailbox of the scenarios with two recipients.
pub(crate) const SECOND_MAILBOX: &str = "staff-s0a1b2c3d4e6";
/// The end of a `systemd-run` that starts no timer.
pub(crate) const FAILS: &str = "echo no manager >&2; exit 1";
/// The end of a `systemd-run` that starts each timer.
pub(crate) const STARTS: &str = "exit 0";

/// A script in the place of the programs of the service manager. It records each call, and it knows
/// each unit that `forget_unit` did not name.
///
/// The two programs are one file with two names. macOS examines each new file at its first start,
/// and the test waits for that.
pub(crate) fn write_programs(folder: &Path, systemd_run: &str) {
    let path = folder.join(SYSTEMD_RUN);
    let calls = folder.join(CALLS_FILE);
    let script = format!(
        "#!/bin/sh\nname=${{0##*/}}\necho \"$name $*\" >> '{}'\n\
         if [ \"$name\" = {SYSTEMCTL} ]; then\n\
         case \"$*\" in *' show '*)\n\
         for word; do case \"$word\" in *.service|*.timer)\n\
         state=loaded\n\
         if [ -e '{}'/\"$word\" ]; then state=not-found; fi\n\
         echo \"Id=$word\"; echo LoadState=$state; echo;;\n\
         esac; done;;\nesac\n{STARTS}\nfi\n{systemd_run}\n",
        calls.display(),
        folder.join(ABSENT_UNITS).display()
    );
    fs::write(&path, script).unwrap();
    fs::set_permissions(&path, Permissions::from_mode(0o700)).unwrap();
    let other_path = folder.join(SYSTEMCTL);
    if !other_path.exists() {
        unix_fs::symlink(SYSTEMD_RUN, other_path).unwrap();
    }
}

/// The timers of a `systemd-run` that ends with the lines `end`, and the folder of the programs.
pub(crate) fn scripted(end: &str) -> (Timers, TempDir) {
    let programs = folder();
    write_programs(programs.path(), end);
    let timers = Timers::in_folders(programs.path().as_os_str()).unwrap();
    (timers, programs)
}

/// The service manager of the programs in `folder` does not know `unit` after this.
pub(crate) fn forget_unit(folder: &Path, unit: &str) {
    let absent = folder.join(ABSENT_UNITS);
    fs::create_dir_all(&absent).unwrap();
    fs::write(absent.join(unit), "").unwrap();
}

/// The service manager of the programs in `folder` knows `unit` again after `forget_unit`.
pub(crate) fn remember_unit(folder: &Path, unit: &str) {
    fs::remove_file(folder.join(ABSENT_UNITS).join(unit)).unwrap();
}

/// The calls of the programs in `folder`.
pub(crate) fn calls(folder: &Path) -> Vec<String> {
    fs::read_to_string(folder.join(CALLS_FILE))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Takes all access to `file` from this user, so the system refuses each read of it.
pub(crate) fn make_unreadable(file: &Path) {
    fs::set_permissions(file, Permissions::from_mode(0o0)).unwrap();
}

/// Runs `work` while the system refuses each new, changed or removed name in `folder`.
pub(crate) fn with_fixed_names<T>(folder: &Path, work: impl FnOnce() -> T) -> T {
    fs::set_permissions(folder, Permissions::from_mode(0o500)).unwrap();
    let result = work();
    // The temporary folder of the test can then be removed.
    fs::set_permissions(folder, Permissions::from_mode(PRIVATE_FOLDER_MODE)).unwrap();
    result
}

/// Writes an empty file whose last change was at `at`.
pub(super) fn write_at(path: &Path, at: Timestamp) {
    fs::write(path, "").unwrap();
    let since_1970 = at.since(time("1970-01-01T00:00:00Z"));
    let file = File::options().write(true).open(path).unwrap();
    file.set_modified(UNIX_EPOCH + since_1970).unwrap();
}

/// A temporary folder in memory, where the system has one. A change of a folder on the disk waits
/// while another program flushes that disk.
pub(crate) fn folder() -> TempDir {
    if cfg!(target_os = "linux") {
        TempDir::new_in("/dev/shm").unwrap()
    } else {
        TempDir::new().unwrap()
    }
}

/// A mailbox in its own state folder.
pub(crate) struct Fixture {
    state:               TempDir,
    root:                PathBuf,
    pub(super) settings: Settings,
    pub(super) budget:   Budget,
}

impl Fixture {
    pub(crate) fn new() -> Self { Self::in_folder(folder()) }

    /// A mailbox on the disk, for a test that measures the disk.
    pub(super) fn on_disk() -> Self { Self::in_folder(TempDir::new().unwrap()) }

    fn in_folder(state: TempDir) -> Self {
        let root = state.path().join(MAILBOXES_FOLDER);
        fs::create_dir(&root).unwrap();
        Self {
            settings: settings(&root),
            budget: budget(),
            state,
            root,
        }
    }

    pub(super) fn open(&mut self) -> Result<Mailbox, MailboxError> {
        open_at(&self.root, &self.settings, &mut self.budget)
    }

    /// The folder that has the mailbox.
    pub(crate) fn root(&self) -> &Path { &self.root }

    /// The state folder, which also has the log.
    pub(super) fn state_root(&self) -> &Path { self.state.path() }
}

/// The schedule of the mailbox in `folder`.
pub(crate) fn schedule_file(folder: &Path) -> PathBuf { folder.join(SCHEDULE_FILE) }

/// The lock file of the mailbox in `folder`.
pub(crate) fn lock_file(folder: &Path) -> PathBuf { folder.join(LOCK_FILE) }

/// The folders of the claims and of the messages of the mailbox in `folder`.
pub(crate) fn mail_folders(folder: &Path) -> [PathBuf; 2] {
    [DELIVERY_FOLDER, PENDING_FOLDER].map(|name| folder.join(name))
}

/// The folder of the kept damaged items of the mailbox in `folder`.
pub(crate) fn damaged_folder(folder: &Path) -> PathBuf { folder.join(DAMAGED_FOLDER) }

/// The approved defaults on the machine that has the timers.
pub(super) fn settings(root: &Path) -> Settings {
    // The folder has no settings file.
    let mut settings = Settings::load(root);
    let timer_machine = MachineName::try_from(settings.machines.timer.as_str()).unwrap();
    settings.machines.this = Some(timer_machine);
    settings
}

pub(crate) fn open_at(
    root: &Path,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<Mailbox, MailboxError> {
    open_mailbox(root, MAILBOX, settings, budget)
}

pub(super) fn open_mailbox(
    root: &Path,
    name: &str,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<Mailbox, MailboxError> {
    let id = MailboxId::try_from(name).unwrap();
    Mailbox::open_in(root, &id, settings, budget)
}

pub(super) fn budget() -> Budget { fixture::budget(READ_BYTES) }

/// The receipt pages of a mailbox that opens with `settings`.
pub(super) fn receipt_pages(settings: &Settings) -> NonZeroU64 {
    NonZeroU64::new(settings.receipts.pages).unwrap()
}

/// The schedule of a new mailbox with one receipt page.
pub(super) fn first_schedule() -> Schedule { Schedule::first(1, NonZeroU64::MIN) }

/// Marks `notice` as sent. One that shows what a sender knows is always sent.
pub(super) fn mark_sent(notice: &mut Notice) {
    if let Notice::Requested(notice) = notice {
        notice.mark_sent();
    }
}

/// The reservation of this process for a routine message.
pub(super) fn reservation(id: MessageId, bytes: u64, settings: &Settings) -> Reservation {
    let pid = Pid::from(process::id());
    Reservation {
        id,
        priority: Priority::Routine,
        bytes,
        receipt_page: receipts::page_of(id, receipt_pages(settings)),
        expires: time("2026-02-28T10:15:00Z"),
        writer: ProcessIdentity {
            pid,
            start: process_start(pid, &mut budget()).unwrap(),
        },
    }
}

pub(crate) fn time(text: &str) -> Timestamp { Timestamp::try_from(text).unwrap() }

pub(crate) fn message(body: &str) -> StoredMessage { message_from("session:a", body) }

/// A message of the conversation `sender`.
pub(super) fn message_from(sender: &str, body: &str) -> StoredMessage {
    serde_json::from_value(json!({
        "id": MessageId::new(),
        "from": { "name": "builder", "identity": { "kind": "session", "native_id": sender } },
        "sender_family": "claude",
        "to": "director",
        "address_type": "name",
        "recipient": { "kind": "staff", "staff_id": "s0a1b2c3d4e5" },
        "reply_route": { "address": "session:a", "machine": "laptop" },
        "sent_at": "2026-02-28T10:00:00Z",
        "priority": "routine",
        "body": body,
    }))
    .unwrap()
}

/// The index entry of a pending message, with a size that no scenario reads.
pub(super) fn index_entry(message: &StoredMessage) -> IndexEntry {
    IndexEntry::pending(message, 500)
}

/// The index entries of `count` messages that have only another ID.
pub(super) fn index_entries(count: usize) -> Vec<IndexEntry> {
    let entry = index_entry(&message("body"));
    (0..count)
        .map(|_| IndexEntry {
            id: MessageId::new(),
            ..entry.clone()
        })
        .collect()
}

/// Publishes `message` and gives its index entry.
pub(super) fn publish(
    lock: &MailboxLock,
    message: &StoredMessage,
    priority: Priority,
) -> IndexEntry {
    let bytes = pending::to_bytes(message).unwrap();
    pending::write_temporary(lock.folder(), message.id, &bytes)
        .unwrap()
        .publish(lock)
        .unwrap();
    IndexEntry {
        priority,
        ..IndexEntry::pending(message, bytes.len() as u64)
    }
}

/// Writes the final file of `message` with no temporary file and no flush, and gives its index
/// entry. It makes the files of a full mailbox in a short time.
pub(super) fn write_published(lock: &MailboxLock, message: &StoredMessage) -> IndexEntry {
    let bytes = pending::to_bytes(message).unwrap();
    fs::write(pending::path(lock.folder(), message.id), &bytes).unwrap();
    IndexEntry::pending(message, bytes.len() as u64)
}

/// What a flush does in this thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FlushMode {
    /// It is only counted. A real flush waits for a disk that can be busy.
    Counted,
    Real,
    /// It first copies `state` to the folder `copies`, under the number of the flush. The copy is
    /// what a writer leaves that stops at this flush.
    Copied {
        state:  PathBuf,
        copies: PathBuf,
    },
}

/// Work that waits for the read of one file.
type WorkAtRead = (PathBuf, Box<dyn FnOnce()>);

/// The device and the number of a file or a folder.
type FileId = (u64, u64);

thread_local! {
    static FLUSHED: RefCell<Vec<FileId>> = const { RefCell::new(Vec::new()) };
    static FLUSHES: Cell<u32> = const { Cell::new(0) };
    static ON_READ: RefCell<Option<WorkAtRead>> = const { RefCell::new(None) };
    static ON_FLUSH: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
    static FLUSH_MODE: RefCell<FlushMode> = const { RefCell::new(FlushMode::Counted) };
}

/// Runs `work` one time, at the next flush of this thread. It gives a test a point inside a change.
pub(super) fn at_next_flush(work: impl FnOnce() + 'static) { ON_FLUSH.set(Some(Box::new(work))); }

/// Runs `work` one time, before the next read of `file` in this thread.
pub(crate) fn at_read_of(file: PathBuf, work: impl FnOnce() + 'static) {
    ON_READ.set(Some((file, Box::new(work))));
}

/// Each read of a record in the unit tests begins here.
pub(super) fn before_read(path: &Path) {
    let waiting = ON_READ.with_borrow_mut(|waiting| waiting.take_if(|(file, _)| file == path));
    if let Some((_, work)) = waiting {
        work();
    }
}

/// The flush of the unit tests.
pub(super) fn flush(file: &File) -> io::Result<()> {
    if let Some(work) = ON_FLUSH.take() {
        work();
    }
    let number = FLUSHES.get() + 1;
    FLUSHES.set(number);
    let metadata = file.metadata()?;
    FLUSHED.with_borrow_mut(|flushed| flushed.push((metadata.dev(), metadata.ino())));
    match FLUSH_MODE.with_borrow(FlushMode::clone) {
        FlushMode::Counted => Ok(()),
        FlushMode::Real => file.sync_all(),
        FlushMode::Copied { state, copies } => {
            copy_folder(&state, &copies.join(number.to_string()))
        },
    }
}

fn copy_folder(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let from = entry?.path();
        let to = to.join(from.file_name().unwrap());
        if from.is_dir() {
            copy_folder(&from, &to)?;
        } else {
            fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

/// Runs `work` with flushes of `mode`, and gives the number of its flushes too.
pub(crate) fn with_flushes<T>(mode: FlushMode, work: impl FnOnce() -> T) -> (T, u32) {
    let before = FLUSH_MODE.replace(mode);
    FLUSHES.set(0);
    FLUSHED.take();
    let result = work();
    FLUSH_MODE.set(before);
    (result, FLUSHES.get())
}

/// The files and folders of the flushes of the last `with_flushes`, in their order.
pub(super) fn flushed() -> Vec<FileId> { FLUSHED.with_borrow(Vec::clone) }

pub(super) fn file_id(path: &Path) -> FileId {
    let metadata = fs::metadata(path).unwrap();
    (metadata.dev(), metadata.ino())
}

pub(super) fn stored(folder: &Path, file: &str) -> Value {
    serde_json::from_slice(&fs::read(folder.join(file)).unwrap()).unwrap()
}
