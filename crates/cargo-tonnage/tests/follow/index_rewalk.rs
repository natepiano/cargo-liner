//! Tests what the index publisher reports during a parent read.
#![allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]

use std::env;
use std::ffi::CStr;
use std::fs;
use std::fs::File;
use std::io::ErrorKind;
use std::mem::offset_of;
use std::os::fd::AsFd;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::RwLock;
use std::sync::mpsc;
use std::sync::mpsc::Receiver;
use std::thread;
use std::thread::JoinHandle;
use std::time::Instant;

use libc::c_ulong;
use libc::seccomp_data;
use libc::sock_filter;
use libc::sock_fprog;
use rustix::event;
use rustix::event::PollFd;
use rustix::event::PollFlags;
use rustix::event::Timespec;
use rustix::fs::inotify;
use rustix::io::Errno;
use rustix::net;
use serde_json::Value;

use super::support;
use crate::config::Config;
use crate::constants::CONTROL_SOCKET_NAME;
use crate::constants::SIZES_FILE_NAME;
use crate::control;
use crate::control::RewalkTarget;
use crate::drive::Drive;
use crate::drive::index_root::IndexRoot;
use crate::drive::index_walk;
use crate::drive::index_walk::IndexWalk;
use crate::drive::index_walk::NameLookup;
use crate::drive::namespace_test::Tmpfs;
use crate::drive::worker;
use crate::drive::worker::Worker;
use crate::file_handle::FileHandle;
use crate::fixture;
use crate::fixture::HANG_LIMIT;
use crate::follow::DriveWatch;
use crate::follow::EventName;
use crate::follow::Operation;
use crate::follow::TargetChange;
use crate::follow::TargetKind;
use crate::follow::TestChange;
use crate::index::IndexLookup;
use crate::output::DriveIndex;
use crate::output::DriveReport;
use crate::output::DriveState;
use crate::output::FolderSizes;
use crate::output::Publisher;
use crate::output::ReportUpdate;
use crate::output::SizeSample;
use crate::output::UnixSeconds;
use crate::output::WalkHistory;
use crate::roots::Depth;
use crate::roots::FollowMode;
use crate::roots::RootLayout;
use crate::service;

static PAUSES: OnceLock<RewalkPauses> = OnceLock::new();

static AFTER_READ: OnceLock<ReadPause> = OnceLock::new();

struct ReadPause {
    path:    std::path::PathBuf,
    entered: mpsc::Sender<()>,
    resume:  Mutex<Option<Receiver<()>>>,
}

pub(in crate::drive) fn pause_after_read(path: &Path) {
    if let Some(pause) = AFTER_READ.get()
        && pause.path == path
        && let Some(resume) = pause.resume.lock().expect("lock the read pause").take()
    {
        pause.entered.send(()).expect("signal the completed read");
        let _ = resume.recv();
    }
}

pub(super) struct RewalkPauses {
    pub(super) before_root:       Mutex<Option<Receiver<()>>>,
    pub(super) after_root_report: Mutex<Option<Receiver<()>>>,
}

pub(super) fn pause(
    history: WalkHistory,
    point: impl FnOnce(&RewalkPauses) -> &Mutex<Option<Receiver<()>>>,
) {
    if let WalkHistory::LastCompleted(_) = history
        && let Some(pauses) = PAUSES.get()
    {
        let release = point(pauses).lock().expect("lock the pause").take();
        if let Some(release) = release {
            let _ = release.recv();
        }
    }
}

#[test]
fn a_parent_read_removes_a_deleted_folder_during_an_index_rewalk() {
    let name = concat!(
        module_path!(),
        "::a_parent_read_removes_a_deleted_folder_during_an_index_rewalk"
    );
    let (_, name) = name.split_once("::").expect("remove the crate name");
    support::in_namespace(name, deleted_during_index_rewalk);
}

fn deleted_during_index_rewalk() {
    let directory = tempfile::tempdir().expect("create the test directory");
    let root = directory.path().join("index");
    let parent = File::open(directory.path()).expect("open the test folder");
    let runtime = fixture::runtime_path(&parent);
    fs::create_dir(&root).expect("create the mount point");
    fs::create_dir(&runtime).expect("create the runtime directory");
    let _mounted = Tmpfs::mount(&root);
    let deleted = root.join("deleted");
    let sibling = root.join("sibling");
    let added = root.join("added");
    fs::create_dir(&deleted).expect("create the folder to delete");
    fs::create_dir_all(sibling.join("descendant")).expect("create the subtree to rescan");
    fs::write(deleted.join("old"), [1; 8192]).expect("write the old file");
    fs::write(sibling.join("descendant/data"), [1; 16_384]).expect("write the sibling file");

    let config = directory.path().join("tonnage.toml");
    fs::write(
        &config,
        format!(
            "roots = [{{path = {}, depth = 1, follow = \"index\"}}]\n\
             runtime_directory = {}\n\
             settle_seconds = 0.000000001\n\
             refresh_seconds = 60\n\
             [measure]\n\
             interval_seconds = 10\n\
             processor_share = 0.05\n",
            serde_json::to_string(&root).expect("quote the root path"),
            serde_json::to_string(&runtime).expect("quote the runtime path"),
        ),
    )
    .expect("write the settings");
    let publications = inotify::init(inotify::CreateFlags::CLOEXEC).expect("start inotify");
    inotify::add_watch(&publications, &runtime, inotify::WatchFlags::MOVED_TO)
        .expect("watch for sizes file renames");
    let sizes = runtime.join(SIZES_FILE_NAME);
    let service;
    let (read_root, before_root) = mpsc::channel();
    let (read_sibling, after_root_report) = mpsc::channel();
    assert!(
        PAUSES
            .set(RewalkPauses {
                before_root:       Mutex::new(Some(before_root)),
                after_root_report: Mutex::new(Some(after_root_report)),
            })
            .is_ok(),
        "set the rewalk pauses once"
    );
    service = TestService::start(config.clone());
    let before = published(
        "publish the initial index",
        &sizes,
        &publications,
        || service.finished(),
        |report| report["state"] == "ready",
    );
    assert_eq!(
        sample(&before, &deleted)["bytes"],
        worker::du_bytes(&deleted)
    );

    control::rewalk(&config, &RewalkTarget::OneRoot(root.clone())).expect("request the rewalk");
    let walking = published(
        "publish the walking state",
        &sizes,
        &publications,
        || service.finished(),
        |report| report["state"] == "walking",
    );
    assert_eq!(sample(&walking, &deleted), sample(&before, &deleted));

    fs::remove_dir_all(&deleted).expect("delete the published folder");
    fs::create_dir(&added).expect("create a folder to identify the new parent read");
    read_root.send(()).expect("release the root read");
    let progress = published(
        "publish the new child during the walk",
        &sizes,
        &publications,
        || service.finished(),
        |report| report["state"] == "walking" && !sample(report, &added).is_null(),
    );
    assert!(sample(&progress, &deleted).is_null(), "{progress}");
    assert_eq!(
        sample(&progress, &sibling),
        sample(&before, &sibling),
        "{progress}"
    );

    fs::remove_dir(&added).expect("remove the folder listed by the parent read");
    fs::create_dir(&added).expect("replace the folder before its read");
    fs::write(added.join("current"), [1; 4096]).expect("write to the replacement folder");
    read_sibling.send(()).expect("release the next read");
    let after = published(
        "publish the completed rewalk",
        &sizes,
        &publications,
        || service.finished(),
        |report| {
            assert!(sample(report, &deleted).is_null(), "{report}");
            report["state"] == "ready"
        },
    );
    assert_eq!(sample(&after, &root)["bytes"], worker::du_bytes(&root));
    assert_eq!(sample(&after, &added)["bytes"], worker::du_bytes(&added));
}

#[test]
fn the_first_ready_index_includes_a_write_through_the_new_nested_root() {
    let name = concat!(
        module_path!(),
        "::the_first_ready_index_includes_a_write_through_the_new_nested_root"
    );
    let (_, name) = name.split_once("::").expect("remove the crate name");
    support::in_namespace(name, hard_link_during_ownership_rewalk);
}

fn write_hard_link_settings(config: &Path, root: &Path, nested: &Path, runtime: &Path) {
    fs::write(
        config,
        format!(
            "roots = [{{path = {}, depth = 1, follow = \"index\"}}, {{path = {}, depth = 0, follow = \"measure\"}}]\n\
             runtime_directory = {}\n\
             settle_seconds = 0.01\n\
             refresh_seconds = 60\n\
             [measure]\n\
             interval_seconds = 0.02\n\
             processor_share = 1.0\n",
            serde_json::to_string(root).expect("quote the root path"),
            serde_json::to_string(nested).expect("quote the nested path"),
            serde_json::to_string(runtime).expect("quote the runtime path"),
        ),
    ).expect("write the settings");
}

fn hard_link_during_ownership_rewalk() {
    let directory = tempfile::tempdir().expect("create the test directory");
    let root = directory.path().join("index");
    let parent = File::open(directory.path()).expect("open the test folder");
    let runtime = fixture::runtime_path(&parent);
    fs::create_dir(&root).expect("create a mount point");
    fs::create_dir(&runtime).expect("create the runtime folder");
    let _mounted = Tmpfs::mount(&root);
    let owned = root.join("owned");
    let nested = root.join("nested");
    fs::create_dir(&owned).expect("create the tracked holder");
    let original = owned.join("file");
    fs::write(&original, [1; 4096]).expect("write the original file");
    let config = directory.path().join("tonnage.toml");
    write_hard_link_settings(&config, &root, &nested, &runtime);
    let publications = inotify::init(inotify::CreateFlags::CLOEXEC).expect("start inotify");
    inotify::add_watch(&publications, &runtime, inotify::WatchFlags::MOVED_TO)
        .expect("watch for sizes file renames");
    let sizes = runtime.join(SIZES_FILE_NAME);
    let service = TestService::start(config.clone());
    let before = published(
        "publish the initial ownership",
        &sizes,
        &publications,
        || service.finished(),
        |report| report["state"] == "ready",
    );
    let (entered, read) = mpsc::channel();
    let (release, resume) = mpsc::channel();
    assert!(
        AFTER_READ
            .set(ReadPause {
                path: "owned".into(),
                entered,
                resume: Mutex::new(Some(resume)),
            })
            .is_ok()
    );

    fs::create_dir(&nested).expect("create the nested root");
    let link = nested.join("link");
    fs::hard_link(&original, &link).expect("link into the nested root");
    control::rewalk(&config, &RewalkTarget::OneRoot(nested)).expect("request the ownership rewalk");
    fixture::progress(
        "receive the old size read",
        || fs::read_to_string(&sizes),
        |retry| {
            assert!(
                !service.finished(),
                "service stopped before the old size read"
            );
            match read.recv_timeout(retry) {
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                result => Some(result),
            }
        },
    )
    .expect("the read pause must signal the old size");
    let walking = published(
        "publish the retained ownership during the walk",
        &sizes,
        &publications,
        || service.finished(),
        |report| report["state"] == "walking",
    );
    assert_eq!(sample(&walking, &owned), sample(&before, &owned));

    fs::write(&link, vec![1; 32_768]).expect("write through the excluded name");
    let expected = worker::du_bytes(&owned);
    assert_ne!(sample(&before, &owned)["bytes"], expected);
    release.send(()).expect("release the ownership rewalk");
    let ready = published(
        "publish the new ownership",
        &sizes,
        &publications,
        || service.finished(),
        |report| report["state"] == "ready",
    );
    assert_eq!(sample(&ready, &owned)["bytes"], expected, "{ready}");
    assert_eq!(sample(&ready, &root)["bytes"], worker::du_bytes(&root));
    assert!(runtime.join(CONTROL_SOCKET_NAME).exists());
    drop(service);
    assert!(!runtime.join(CONTROL_SOCKET_NAME).exists());
    assert!(directory.path().is_dir());
    let folder = File::open(&root).expect("open the mounted root after the service stops");
    assert_eq!(
        rustix::fs::fstatfs(&folder)
            .expect("read the filesystem type")
            .f_type,
        libc::TMPFS_MAGIC
    );
}

#[test]
fn a_name_lookup_distinguishes_a_moved_parent_from_a_deleted_parent() {
    let name = concat!(
        module_path!(),
        "::a_name_lookup_distinguishes_a_moved_parent_from_a_deleted_parent"
    );
    let (_, name) = name.split_once("::").expect("remove the crate name");
    support::in_namespace(name, check_name_lookup);
}

fn check_name_lookup() {
    let folder = tempfile::tempdir().expect("create the test directory");
    let _mount = Tmpfs::mount(folder.path());
    let root = folder.path().join("index");
    let holder = root.join("holder");
    let outside = folder.path().join("outside");
    fs::create_dir_all(&holder).expect("create the indexed holder");
    let file = holder.join("file");
    fs::write(&file, [1; 4096]).expect("write the indexed file");
    let inode = worker::handle(&file)
        .inode()
        .expect("read the file identity");
    let drive = Drive::open_root(&root, Vec::new()).expect("open the indexed root");
    let handle = drive.root_handle().expect("read the root handle");
    let mut index = IndexRoot::new(handle, Depth::Children).expect("create the index");
    let mut walk = IndexWalk::start(&mut index, handle).expect("start the walk");
    walk.finish(&mut index, &drive);
    walk.result(&drive).expect("complete the walk");
    let parent = match index.files.lookup_directory(worker::handle(&holder)) {
        IndexLookup::Found(parent) => Some(parent),
        IndexLookup::Outside | IndexLookup::Stale => None,
    }
    .expect("find the indexed holder");
    let lookup = || index_walk::find_name(&drive, &index, parent, inode).expect("find the name");
    assert!(
        matches!(lookup(), NameLookup::Found(entry) if entry.handle.inode().ok() == Some(inode))
    );
    fs::remove_file(&file).expect("remove the file name");
    assert!(matches!(lookup(), NameLookup::NotPresent));
    fs::rename(&holder, &outside).expect("move the holder outside the root");
    assert!(matches!(lookup(), NameLookup::OutsideParent));
    fs::remove_dir(&outside).expect("delete the holder");
    assert!(matches!(lookup(), NameLookup::StaleParent));
}

#[test]
fn a_refused_unnamed_update_rewalks_to_find_the_moved_file() {
    let name = concat!(
        module_path!(),
        "::a_refused_unnamed_update_rewalks_to_find_the_moved_file"
    );
    let (_, name) = name.split_once("::").expect("remove the crate name");
    support::in_namespace(name, || check_handle_recovery(RecoveryEvent::UnnamedUpdate));
}

#[test]
fn a_refused_hard_link_delete_rewalks_to_find_the_moved_link() {
    let name = concat!(
        module_path!(),
        "::a_refused_hard_link_delete_rewalks_to_find_the_moved_link"
    );
    let (_, name) = name.split_once("::").expect("remove the crate name");
    support::in_namespace(name, || {
        check_handle_recovery(RecoveryEvent::HardLinkDelete);
    });
}

#[test]
fn a_refused_create_and_delete_batch_rewalks_to_find_the_new_link() {
    let name = concat!(
        module_path!(),
        "::a_refused_create_and_delete_batch_rewalks_to_find_the_new_link"
    );
    let (_, name) = name.split_once("::").expect("remove the crate name");
    support::in_namespace(name, || {
        check_handle_recovery(RecoveryEvent::CreateAndDelete);
    });
}

#[test]
fn a_refused_delete_with_an_unnamed_update_needs_no_rewalk() {
    let name = concat!(
        module_path!(),
        "::a_refused_delete_with_an_unnamed_update_needs_no_rewalk"
    );
    let (_, name) = name.split_once("::").expect("remove the crate name");
    support::in_namespace(name, || {
        check_handle_recovery(RecoveryEvent::DeleteWithUnnamedUpdate);
    });
}

#[test]
fn a_refused_delete_of_the_last_link_needs_no_rewalk() {
    let name = concat!(
        module_path!(),
        "::a_refused_delete_of_the_last_link_needs_no_rewalk"
    );
    let (_, name) = name.split_once("::").expect("remove the crate name");
    support::in_namespace(name, || {
        check_handle_recovery(RecoveryEvent::LastLinkDelete);
    });
}

// Root needs CAP_DAC_READ_SEARCH to resolve the parent directory on older kernels.
// Refuse only open_entry. The kernel must still accept open_directory.
#[allow(unsafe_code, reason = "prctl installs a filter on the test thread")]
fn refuse_file_handles() {
    let instruction = |code, jf, k| sock_filter {
        code: u16::try_from(code).expect("encode the filter instruction"),
        jt: 0,
        jf,
        k,
    };
    let load = libc::BPF_LD | libc::BPF_W | libc::BPF_ABS;
    let equal = libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K;
    let syscall = u32::try_from(libc::SYS_open_by_handle_at).expect("encode the syscall number");
    let flags = offset_of!(seccomp_data, args)
        + 2 * size_of::<u64>()
        + if cfg!(target_endian = "big") { 4 } else { 0 };
    let nofollow = u32::try_from(libc::O_NOFOLLOW).expect("encode the file flag");
    let denied = u32::try_from(libc::EPERM).expect("encode the refusal");
    // Both false branches go to ALLOW. Only file handles use O_NOFOLLOW.
    let mut filter = [
        instruction(load, 0, 0),
        instruction(equal, 3, syscall),
        instruction(load, 0, u32::try_from(flags).expect("locate the flags")),
        instruction(libc::BPF_JMP | libc::BPF_JSET | libc::BPF_K, 1, nofollow),
        instruction(
            libc::BPF_RET | libc::BPF_K,
            0,
            libc::SECCOMP_RET_ERRNO | denied,
        ),
        instruction(libc::BPF_RET | libc::BPF_K, 0, libc::SECCOMP_RET_ALLOW),
    ];
    let program = sock_fprog {
        len:    u16::try_from(filter.len()).expect("encode the filter length"),
        filter: filter.as_mut_ptr(),
    };
    let zero: c_ulong = 0;
    // SAFETY: The first call takes integers. The kernel copies the live filter before return.
    unsafe {
        assert_eq!(
            libc::prctl(
                libc::PR_SET_NO_NEW_PRIVS,
                c_ulong::from(1_u8),
                zero,
                zero,
                zero
            ),
            0
        );
        assert_eq!(
            libc::prctl(
                libc::PR_SET_SECCOMP,
                c_ulong::from(libc::SECCOMP_MODE_FILTER),
                &raw const program
            ),
            0
        );
    }
}

#[derive(Clone, Copy)]
enum RecoveryEvent {
    UnnamedUpdate,
    HardLinkDelete,
    CreateAndDelete,
    DeleteWithUnnamedUpdate,
    LastLinkDelete,
}

fn check_handle_recovery(event: RecoveryEvent) {
    let mount = tempfile::tempdir().expect("create the mount point");
    let _mounted = Tmpfs::mount(mount.path());
    let folder = tempfile::tempdir_in(mount.path()).expect("create the indexed root");
    let source = folder.path().join("source");
    let destination = folder.path().join("destination");
    fs::create_dir(&source).expect("create the source folder");
    fs::create_dir(&destination).expect("create the destination folder");
    let file = source.join("file");
    fs::write(&file, [1; 8192]).expect("write the indexed file");
    let _opened = File::open(&file).expect("keep the indexed file open");
    let handle = worker::handle(&file);
    let link = source.join("link");
    let links = if matches!(event, RecoveryEvent::HardLinkDelete) {
        fs::hard_link(&file, &link).expect("add an indexed link");
        2
    } else {
        1
    };
    let parent = worker::handle(&source);
    let named = |operation, name: &CStr| {
        TestChange::Target(
            handle,
            TargetChange {
                operation,
                parent,
                name: EventName::Named(name.to_owned()),
                kind: TargetKind::File,
            },
        )
    };
    let root = File::open(folder.path()).expect("open the indexed root");
    let mut worker = Worker::with_kernel_paths(folder);
    worker.first_walk();
    assert_eq!(worker.next_report().state, DriveState::FirstWalk);
    let first_ready = worker.next_report();
    let first_attempt = first_ready.attempt_id;
    let initial = worker.check_ready(first_ready);
    let inode = handle.inode().expect("read the indexed inode");
    assert_eq!(worker.opened().index.files.link_count(inode), links);

    let changes = match event {
        RecoveryEvent::UnnamedUpdate => {
            fs::rename(file, destination.join("file")).expect("move the indexed file");
            vec![TestChange::LinkedFile(handle, Operation::Change)]
        },
        RecoveryEvent::HardLinkDelete => {
            fs::rename(file, destination.join("file")).expect("move the indexed file");
            fs::remove_file(link).expect("delete the other indexed link");
            vec![named(Operation::Delete, c"link")]
        },
        RecoveryEvent::CreateAndDelete => {
            fs::hard_link(&file, &link).expect("create a link after the walk");
            fs::remove_file(file).expect("delete the indexed name");
            fs::rename(link, destination.join("file")).expect("move the new link");
            vec![
                named(Operation::Create, c"link"),
                named(Operation::Delete, c"file"),
            ]
        },
        RecoveryEvent::LastLinkDelete | RecoveryEvent::DeleteWithUnnamedUpdate => {
            fs::remove_file(file).expect("delete the last link");
            let mut changes = vec![named(Operation::Delete, c"file")];
            if matches!(event, RecoveryEvent::DeleteWithUnnamedUpdate) {
                changes.push(TestChange::LinkedFile(handle, Operation::Change));
                changes.push(named(Operation::Change, c"file"));
            }
            changes
        },
    };
    if env::var_os("CARGO_TONNAGE_SUDO").is_some() {
        refuse_file_handles();
        parent
            .open_directory(root.as_fd())
            .expect("open the parent by handle under sudo");
    }
    let refusal = handle
        .open_entry(root.as_fd())
        .expect_err("the namespace must refuse the file handle");
    assert_eq!(Errno::from_io_error(&refusal), Some(Errno::PERM));

    // Omit the move event. It can arrive in a later batch.
    let now = Instant::now();
    for change in changes {
        worker.watch().inject(change, now);
    }
    worker.check(now + worker::SETTLE);
    if matches!(
        event,
        RecoveryEvent::LastLinkDelete | RecoveryEvent::DeleteWithUnnamedUpdate
    ) {
        let ready = worker.next_report();
        assert_eq!(ready.attempt_id, first_attempt);
        assert_eq!(worker.check_ready(ready), initial);
        assert!(worker.diagnostics.try_recv().is_err());
        return;
    }
    worker.diagnostic(&refusal.to_string());
    let walking = worker.next_report();
    assert_eq!(walking.state, DriveState::Rewalking(initial));
    assert_eq!(walking.attempt_id, first_attempt + 1);
    let ready = worker.next_report();
    assert_eq!(ready.attempt_id, walking.attempt_id);
    worker.check_ready(ready);
}

#[test]
fn a_failed_ownership_rewalk_keeps_the_du_total() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let runtime = directory.path();
    let root = tempfile::tempdir()?;
    let outer = root.path().to_path_buf();
    let nested = outer.join("nested");
    let config = ownership_settings(runtime, &outer, &nested)?;
    let layout = Arc::new(RwLock::new(RootLayout::read(config.roots())?));
    fs::create_dir(&nested)?;
    fs::write(nested.join("file"), [1; 8192])?;
    let nested_size = worker::du_bytes(&nested);
    let expected = worker::du_bytes(&outer);

    let invalid = FileHandle::from_event(1, &[1])?;
    let mut drains = 0;
    let mut worker = Worker::with_watch(
        root,
        DriveWatch::test_with_drain(move || {
            drains += 1;
            if drains == 2 {
                vec![TestChange::LinkedFile(invalid, Operation::Change)]
            } else {
                Vec::new()
            }
        }),
    );
    worker.rewalk();
    let _walking = worker.next_report();
    let complete = worker.next_report();
    assert!(matches!(complete.state, DriveState::Ready(_)));
    let at = UnixSeconds::now();
    let nested_report = |state, folders| DriveReport {
        attempt_id: 1,
        state,
        folders,
        depth: Depth::Root,
        follow: FollowMode::Measure,
    };
    let initial = vec![
        complete,
        nested_report(DriveState::FirstWalk, FolderSizes::unread(&nested)),
    ];
    let publisher = Publisher::new(&config, "test".to_owned(), initial, Arc::clone(&layout));
    let publications = inotify::init(inotify::CreateFlags::CLOEXEC)?;
    inotify::add_watch(&publications, runtime, inotify::WatchFlags::MOVED_TO)?;
    let sizes = runtime.join(SIZES_FILE_NAME);
    thread::scope(|scope| -> anyhow::Result<()> {
        let (send, receive) = mpsc::channel();
        let task = scope.spawn(move || publisher.run(&receive));
        let first = published(
            "publish the original total",
            &sizes,
            &publications,
            || task.is_finished(),
            |report| report["state"] == "ready",
        );
        assert_eq!(sample(&first, &outer)["bytes"], expected);

        let new_layout = RootLayout::read(config.roots())?;
        let excluded = new_layout.exclusions(0);
        assert_eq!(excluded, [PathBuf::from("nested")]);
        *layout.write().expect("write the layout") = new_layout;
        worker.rewalk_excluding(excluded);
        send.send(worker.reports.try_recv()?)?;
        let failed = worker.reports.try_recv()?;
        assert!(matches!(failed.report.state, DriveState::Error { .. }));
        let mut measured = FolderSizes::unread(&nested);
        measured.set(nested.clone(), SizeSample::indexed(nested_size, at));
        send.send(ReportUpdate {
            drive:    DriveIndex(1),
            excluded: Vec::new(),
            report:   nested_report(DriveState::Ready(at), measured),
        })?;
        send.send(failed)?;
        let report = published(
            "publish the failed ownership rewalk",
            &sizes,
            &publications,
            || task.is_finished(),
            |report| report["state"] == "error",
        );
        assert_eq!(sample(&report, &outer)["bytes"], expected, "{report}");
        assert!(sample(&report, &nested).is_null(), "{report}");
        assert_eq!(report["walked_at"], first["walked_at"]);
        Ok(())
    })
}

fn ownership_settings(runtime: &Path, outer: &Path, nested: &Path) -> anyhow::Result<Config> {
    let path = runtime.join("tonnage.toml");
    fs::write(
        &path,
        format!(
            r#"roots = [{{path = {}, depth = 2, follow = "index"}}, {{path = {}, depth = 0, follow = "measure"}}]
runtime_directory = {}
settle_seconds = 0.01
refresh_seconds = 60
[measure]
interval_seconds = 0.02
processor_share = 1.0
"#,
            serde_json::to_string(outer)?,
            serde_json::to_string(nested)?,
            serde_json::to_string(runtime)?,
        ),
    )?;
    Ok(Config::read(&path)?)
}

struct TestService {
    listener: OwnedFd,
    thread:   Option<JoinHandle<anyhow::Result<()>>>,
}

impl TestService {
    fn finished(&self) -> bool { self.thread.as_ref().is_none_or(JoinHandle::is_finished) }

    fn start(config: PathBuf) -> Self {
        let (ready, started) = mpsc::channel();
        let thread = thread::spawn(move || {
            service::serve_with_control(&config, |control| {
                let handle = control.listener_handle()?;
                ready.send(handle).map_err(std::io::Error::other)
            })
        });
        let listener = started
            .recv_timeout(HANG_LIMIT)
            .expect("start the service listener before the first report");
        Self {
            listener,
            thread: Some(thread),
        }
    }
}

impl Drop for TestService {
    fn drop(&mut self) {
        let stop = net::shutdown(&self.listener, net::Shutdown::Read);
        let result = self.thread.take().map(JoinHandle::join);
        if !thread::panicking() {
            stop.expect("stop the service listener");
            result
                .expect("take the service thread")
                .expect("join the service thread")
                .expect("stop the service");
        }
    }
}

fn sample<'a>(root: &'a Value, path: &Path) -> &'a Value {
    &root["folders"][path.to_str().expect("read the test path")]
}

#[track_caller]
fn published(
    operation: &str,
    path: &Path,
    publications: &OwnedFd,
    finished: impl Fn() -> bool,
    accept: impl Fn(&Value) -> bool,
) -> Value {
    fixture::progress(
        operation,
        || fs::read_to_string(path),
        |retry| {
            assert!(
                !finished(),
                "service stopped while waiting to {operation}. Last report: {:?}",
                fs::read_to_string(path)
            );
            match fs::read(path) {
                Ok(bytes) => {
                    let mut report: Value =
                        serde_json::from_slice(&bytes).expect("read a complete report");
                    if accept(&report["roots"][0]) {
                        return Some(report["roots"][0].take());
                    }
                },
                Err(error) => assert_eq!(error.kind(), ErrorKind::NotFound, "{error}"),
            }

            let timeout = Timespec::try_from(retry).expect("set the publication deadline");
            let mut events = [PollFd::new(publications, PollFlags::IN)];
            let ready =
                event::poll(&mut events, Some(&timeout)).expect("wait for a sizes file rename");
            if ready > 0 {
                rustix::io::read(publications, &mut [0; 4096]).expect("read the rename events");
            }
            None
        },
    )
}
