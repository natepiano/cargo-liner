//! Tests the Linux fanotify watch through the cargo-tonnage process.
#![cfg(target_os = "linux")]
#![allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::fs::File;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::fd::OwnedFd;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use rustix::event;
use rustix::event::PollFd;
use rustix::event::PollFlags;
use rustix::event::Timespec;
use rustix::fs::inotify;
use rustix::io::Errno;
use rustix::mount;
use serde_json::Value;

use self::support::ServicePaths;
use self::support::TRACKED_DEPTH;
use self::support::TonnageProcess;

#[path = "follow/index.rs"]
mod index;
#[path = "follow/measure.rs"]
mod measure;
#[path = "support/namespace_test.rs"]
mod namespace_test;
mod support;

const UPDATE_LIMIT: Duration = Duration::from_secs(5);
const SAMPLE_INTERVAL: Duration = Duration::from_millis(10);
const FILE_DATA: [u8; 8192] = [1; 8192];
const NAMESPACE_CHILD: &str = "CARGO_TONNAGE_FOLLOW_NAMESPACE";
const EXT4_DIR: &str = "CARGO_TONNAGE_EXT4_DIR";

#[test]
fn a_refused_filesystem_mark_reports_an_error_and_retries_on_rewalk() {
    if !support::can_unshare("the watch permission test") {
        return;
    }
    let paths = ServicePaths::new();
    let trace = paths.directory.path().join("mark.trace");
    File::create(&trace).expect("create the mark trace");
    let trace_changes = inotify::init(inotify::CreateFlags::CLOEXEC).expect("start inotify");
    inotify::add_watch(&trace_changes, &trace, inotify::WatchFlags::MODIFY)
        .expect("watch the mark trace");
    let command = support::traced(
        &paths.command(&["serve"]),
        &trace,
        &["-Z", "-e", "trace=fanotify_mark"],
    );
    let mut service = TonnageProcess::start(&mut support::user_mount_namespace(&command));
    let report = paths.first_sizes(&mut service);
    let error = mark_error(support::single_drive(&report, &paths.drive));
    let attempts = || {
        fs::read_to_string(&trace)
            .expect("read the mark trace")
            .lines()
            .filter(|line| line.contains("FAN_MARK_FILESYSTEM") && line.contains(" = -1 EPERM"))
            .count()
    };
    assert_eq!(attempts(), 1);

    rewalk(&paths);
    let deadline = Instant::now() + UPDATE_LIMIT;
    while attempts() < 2 {
        assert!(
            file_event(&trace_changes, deadline) || attempts() == 2,
            "timed out waiting to retry the filesystem mark"
        );
    }
    assert_eq!(attempts(), 2);
    assert!(service.exited().is_none(), "the service still runs");
    let next = paths.read_sizes().expect("read the current sizes");
    assert_eq!(
        mark_error(support::single_drive(&next, &paths.drive)),
        error
    );
}

/// Wait for a change on the watched file or directory.
fn file_event(notifications: &OwnedFd, deadline: Instant) -> bool {
    let mut events = [PollFd::new(notifications, PollFlags::IN)];
    loop {
        let timeout = Timespec::try_from(deadline.saturating_duration_since(Instant::now()))
            .expect("set the file event deadline");
        let ready = match event::poll(&mut events, Some(&timeout)) {
            Err(Errno::INTR) if Instant::now() < deadline => continue,
            Err(Errno::INTR) => return false,
            result => result.expect("wait for a file notification"),
        };
        if ready == 0 {
            return false;
        }
        rustix::io::read(notifications, &mut [0; 4096]).expect("consume the file notification");
        return true;
    }
}

fn mark_error(record: &Value) -> &str {
    assert_eq!(record["state"], "error", "{record}");
    assert!(record["walked_at"].is_null(), "{record}");
    let error = record["error"].as_str().expect("get the mark error");
    assert!(support::mark_permission_error(error), "{error}");
    assert!(!error.contains(['\n', '\r']), "{error}");
    error
}

fn rewalk(paths: &ServicePaths) {
    let (status, stderr) =
        support::exit_output(paths.command(&["rewalk"]).arg("--root").arg(&paths.drive));
    assert!(status.success(), "{stderr}");
}

#[test]
#[ignore = "needs Linux 6.16 or later with user namespaces, or CAP_SYS_ADMIN and an ext4 test folder"]
fn a_filesystem_watch_keeps_live_sizes_equal_to_du() {
    if let Some(ext4) = env::var_os(EXT4_DIR) {
        let directory = tempfile::tempdir_in(ext4).expect("create an ext4 test directory");
        let filesystem = Command::new("findmnt")
            .args(["-n", "-o", "FSTYPE", "-T"])
            .arg(directory.path())
            .output()
            .expect("identify the test filesystem");
        assert!(filesystem.status.success(), "{filesystem:?}");
        assert_eq!(filesystem.stdout, b"ext4\n");
        follow_changes(directory.path(), attribute_blocks);
    } else if env::var_os(NAMESPACE_CHILD).is_some() {
        let directory = tempfile::tempdir().expect("create the mount point");
        let _mount = Tmpfs::mount(directory.path());
        follow_changes(directory.path(), |_| {});
    } else {
        let mut command = Command::new(env::current_exe().expect("locate the test binary"));
        command.args([
            "--ignored",
            "--exact",
            "a_filesystem_watch_keeps_live_sizes_equal_to_du",
            "--nocapture",
        ]);
        let result = support::user_mount_namespace(&command)
            .env(NAMESPACE_CHILD, "1")
            .output()
            .expect("start the test in a user and mount namespace");
        let kernel_note = if support::kernel_predates_namespace_tmpfs_marks() {
            "The tmpfs watch requires Linux 6.16 or later.\n"
        } else {
            ""
        };
        assert!(
            result.status.success(),
            "{kernel_note}{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }
}

struct Tmpfs<'a>(&'a Path);

impl<'a> Tmpfs<'a> {
    fn mount(path: &'a Path) -> Self {
        mount::mount("tmpfs", path, "tmpfs", mount::MountFlags::empty(), None)
            .expect("mount a namespace-owned tmpfs");
        Self(path)
    }
}

impl Drop for Tmpfs<'_> {
    fn drop(&mut self) { let _ = mount::unmount(self.0, mount::UnmountFlags::DETACH); }
}

type FolderSizes = BTreeMap<PathBuf, u64>;

struct LiveDrive {
    // Stop and reap the service before removing its paths.
    service: TonnageProcess,
    paths:   ServicePaths,
}

impl LiveDrive {
    fn start(paths: ServicePaths, trace: &Path) -> Self {
        // Slow folder reads so the test can change the tree during a rewalk.
        let mut command = support::traced(
            &paths.command(&["serve"]),
            trace,
            &[
                "-yy",
                "-e",
                "trace=getdents64",
                "-e",
                "inject=getdents64:delay_enter=25ms",
            ],
        );
        let service = TonnageProcess::start(&mut command);
        Self { service, paths }
    }

    fn root(&self) -> &Path { &self.paths.drive }

    fn observe(
        &mut self,
        started: Instant,
        reason: &str,
        mut accepts: impl FnMut(&Value) -> bool,
    ) -> Value {
        loop {
            assert!(
                self.service.exited().is_none(),
                "service exited: {}",
                self.service.stderr()
            );
            let latest = self.paths.read_sizes();
            if let Some(report) = &latest {
                let drive = support::single_drive(report, self.root());
                assert_ne!(drive["state"], "error", "{drive}");
                if accepts(drive) {
                    assert!(started.elapsed() <= UPDATE_LIMIT, "{reason}: {drive}");
                    return drive.clone();
                }
            }
            assert!(
                started.elapsed() < UPDATE_LIMIT,
                "timed out waiting for {reason}. Latest report: {latest:?}"
            );
            thread::sleep(SAMPLE_INTERVAL);
        }
    }

    fn expect_du(
        &mut self,
        started: Instant,
        history: &Value,
        shared_charge: &[&str],
        reason: &str,
    ) {
        let root = self.root().to_path_buf();
        let mut expected = du(&root);
        combine(&root, &mut expected, shared_charge);
        self.observe(started, reason, |drive| {
            if drive["state"] != "ready" {
                return false;
            }
            assert_eq!(&drive["walked_at"], history, "unexpected rewalk: {drive}");
            let mut actual = reported_sizes(drive);
            combine(&root, &mut actual, shared_charge);
            actual == expected
        });
    }
}

fn du(root: &Path) -> FolderSizes {
    let output = Command::new("du")
        .args(["-x", "-B1", "--"])
        .arg(root)
        .output()
        .expect("run du");
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout)
        .expect("read the du output")
        .lines()
        .map(|line| {
            let (bytes, path) = line.split_once('\t').expect("split the du record");
            (
                PathBuf::from(path),
                bytes.parse::<u64>().expect("read the du size"),
            )
        })
        .filter(|(path, _)| {
            path.strip_prefix(root)
                .expect("get the relative path")
                .components()
                .count()
                <= usize::from(TRACKED_DEPTH)
        })
        .collect()
}

fn reported_sizes(drive: &Value) -> FolderSizes {
    assert!(drive["error"].is_null(), "{drive}");
    assert!(drive["walked_at"].is_u64(), "{drive}");
    drive["folders"]
        .as_object()
        .expect("read the folder sizes")
        .iter()
        .map(|(path, size)| {
            (
                path.into(),
                size["bytes"].as_u64().expect("read a folder size"),
            )
        })
        .collect()
}

fn combine(root: &Path, sizes: &mut FolderSizes, folders: &[&str]) {
    if let Some((first, rest)) = folders.split_first() {
        let first = root.join(first);
        let total = rest
            .iter()
            .filter_map(|folder| sizes.remove(&root.join(folder)))
            .sum::<u64>();
        *sizes.entry(first).or_default() += total;
    }
}

fn follow_changes(parent: &Path, extra_check: impl FnOnce(&mut LiveDrive)) {
    let mut paths = ServicePaths::new();
    paths.drive = parent.join("measured");
    let staging = parent.join("staging");
    fs::create_dir(&staging).expect("create a folder outside the measured drive");
    paths.write_settings(&paths.settings(TRACKED_DEPTH));

    for lane in ["left", "right"] {
        let lane = paths.drive.join(lane);
        fs::create_dir_all(lane.join("payload")).expect("create the payload folder");
        write(&lane.join("payload/file"));
        for index in 0..12 {
            fs::create_dir(lane.join(format!("padding-{index}"))).expect("create a walk folder");
        }
    }
    fs::create_dir(paths.drive.join("left/transit")).expect("create a folder to move");
    write(&paths.drive.join("left/transit/file"));
    fs::create_dir(paths.drive.join("to-remove")).expect("create a folder to delete");
    write(&paths.drive.join("to-remove/file"));
    write(&paths.drive.join("left/original"));
    write(&paths.drive.join("left/steady"));
    File::create(paths.drive.join("right/mapped"))
        .and_then(|file| file.set_len(4 * FILE_DATA.len() as u64))
        .expect("make a sparse file for a mapped write");

    let trace = paths.directory.path().join("folders.trace");
    let mut drive = LiveDrive::start(paths, &trace);
    let first = drive.observe(Instant::now(), "the first ready report", |report| {
        report["state"] == "ready"
    });
    assert_eq!(reported_sizes(&first), du(drive.root()));
    let history = &first["walked_at"];

    load(&mut drive, history);
    move_across_batches(&mut drive, &staging, history);
    link_and_grow(&mut drive, history);
    delete_a_linked_folder(&mut drive, history);
    mapped_write(&mut drive, history);
    steady_traffic(&mut drive, history);
    move_during_rewalk(&mut drive, &trace, history);
    extra_check(&mut drive);
}

fn load(drive: &mut LiveDrive, history: &Value) {
    let left = drive.root().join("left");
    let right = drive.root().join("right");
    for index in 0..1_000 {
        let from = left.join("load");
        let to = right.join("load");
        let link = right.join("load-link");
        fs::create_dir(&from).expect("create a load folder");
        write(&from.join("file"));
        append(&from.join("file"));
        fs::hard_link(from.join("file"), &link).expect("link a load file");
        fs::rename(from.join("file"), from.join("renamed")).expect("rename a load file");
        fs::rename(from, &to).expect("move a load folder");
        fs::remove_file(to.join("renamed")).expect("remove a load file");
        fs::remove_dir(to).expect("remove a load folder");
        fs::remove_file(link).expect("remove a load link");
        write(&right.join(format!("survivor-{index}")));
    }
    drive.expect_du(
        Instant::now(),
        history,
        &[],
        "the sizes after 10,000 changes",
    );
}

fn move_across_batches(drive: &mut LiveDrive, staging: &Path, history: &Value) {
    let transit = staging.join("transit");
    fs::rename(drive.root().join("left/transit"), &transit).expect("move the folder out");
    drive.expect_du(
        Instant::now(),
        history,
        &[],
        "the batch that removes the folder",
    );

    append(&transit.join("file"));
    fs::rename(&transit, drive.root().join("right/transit")).expect("move the folder back");
    drive.expect_du(
        Instant::now(),
        history,
        &[],
        "the batch that restores the folder",
    );
}

fn link_and_grow(drive: &mut LiveDrive, history: &Value) {
    let root = drive.root();
    let link = root.join("right/second-name");
    fs::hard_link(root.join("left/original"), &link).expect("add a second name");
    append(&link);
    drive.expect_du(
        Instant::now(),
        history,
        &["left", "right"],
        "the grown hard link",
    );
    fs::remove_file(link).expect("remove the second name");
    drive.expect_du(
        Instant::now(),
        history,
        &[],
        "the remaining single-name file",
    );
}

fn delete_a_linked_folder(drive: &mut LiveDrive, history: &Value) {
    let removed = drive.root().join("to-remove");
    let surviving = drive.root().join("left/surviving-link");
    fs::hard_link(removed.join("file"), &surviving)
        .expect("link the file outside the folder to delete");
    append(&surviving);
    drive.expect_du(
        Instant::now(),
        history,
        &["left", "to-remove"],
        "the link before folder removal",
    );

    fs::remove_dir_all(removed).expect("delete a linked file's folder");
    drive.expect_du(
        Instant::now(),
        history,
        &[],
        "the surviving hard-link charge",
    );
}

fn mapped_write(drive: &mut LiveDrive, history: &Value) {
    let status = Command::new("python3")
        .args([
            "-c",
            "import mmap, sys\nwith open(sys.argv[1], 'r+b') as file:\n    with mmap.mmap(file.fileno(), 0, access=mmap.ACCESS_WRITE) as mapping:\n        mapping[:] = b'x' * len(mapping)",
        ])
        .arg(drive.root().join("right/mapped"))
        .status()
        .expect("run the mapped writer");
    assert!(status.success(), "{status}");
    drive.expect_du(
        Instant::now(),
        history,
        &[],
        "the size after the mapped writer closes",
    );
}

fn steady_traffic(drive: &mut LiveDrive, history: &Value) {
    let steady = OpenOptions::new()
        .write(true)
        .open(drive.root().join("left/steady"))
        .expect("open the traffic file");
    append(&drive.root().join("right/mapped"));
    let started = Instant::now();
    let expected = du(drive.root());
    let mut byte = 0;
    drive.observe(started, "the size while other writes continue", |report| {
        byte ^= 1;
        assert_eq!(steady.write_at(&[byte], 0).expect("write traffic"), 1);
        report["state"] == "ready"
            && &report["walked_at"] == history
            && reported_sizes(report) == expected
    });
}

fn move_during_rewalk(drive: &mut LiveDrive, trace: &Path, history: &Value) {
    let offset = fs::metadata(trace)
        .expect("locate the current trace end")
        .len();
    let offset = usize::try_from(offset).expect("convert the trace offset");
    rewalk(&drive.paths);

    // Use the lane that the rewalk reads first as the destination.
    let (from, to) =
        support::within_response_limit("read the first lane during the rewalk", || {
            let log = fs::read_to_string(trace).expect("read the folder trace");
            log[offset..].lines().find_map(|line| {
                if !line.contains("getdents64(") || !line.contains(" = 0 ") {
                    return None;
                }
                if line.contains("/left>") {
                    Some(("right", "left"))
                } else {
                    line.contains("/right>").then_some(("left", "right"))
                }
            })
        });
    let destination = drive.root().join(to).join("relocated");
    fs::rename(drive.root().join(from).join("payload"), &destination)
        .expect("move a known folder into the lane already read");
    let started = Instant::now();
    let expected = du(drive.root());
    let first_ready = drive.observe(
        started,
        "the first ready report after the rewalk",
        |report| report["state"] == "ready" && &report["walked_at"] != history,
    );
    assert_eq!(reported_sizes(&first_ready), expected);
}

fn attribute_blocks(drive: &mut LiveDrive) {
    let folder = drive.root().join("left");
    let before = du(drive.root());
    let report = drive
        .paths
        .read_sizes()
        .expect("read the last ready report");
    let history = &support::single_drive(&report, drive.root())["walked_at"];
    let status = Command::new("python3")
        .args([
            "-c",
            "import os, sys; os.setxattr(sys.argv[1], b'user.tonnage', b'x' * 3072)",
        ])
        .arg(&folder)
        .status()
        .expect("write an ext4 extended attribute");
    assert!(status.success(), "{status}");
    let started = Instant::now();
    let after = du(drive.root());
    assert!(
        after[&folder] > before[&folder],
        "the attribute allocated no blocks"
    );
    drive.expect_du(started, history, &[], "the ext4 extended attribute blocks");
}

fn write(path: &Path) { fs::write(path, FILE_DATA).expect("write a test file"); }

fn append(path: &Path) {
    OpenOptions::new()
        .append(true)
        .open(path)
        .and_then(|mut file| file.write_all(&FILE_DATA))
        .expect("grow a test file");
}
