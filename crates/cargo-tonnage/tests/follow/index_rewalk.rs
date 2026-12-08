//! Tests what the index publisher reports during a parent read.
#![allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]

use std::fs;
use std::io::ErrorKind;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::mpsc;
use std::sync::mpsc::Receiver;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use rustix::event;
use rustix::event::PollFd;
use rustix::event::PollFlags;
use rustix::event::Timespec;
use rustix::fs::inotify;
use serde_json::Value;

use super::namespace_test;
use super::namespace_test::Tmpfs;
use crate::constants::SIZES_FILE_NAME;
use crate::control;
use crate::control::RewalkTarget;
use crate::drive::worker;
use crate::output::WalkHistory;
use crate::service;

static PAUSES: OnceLock<RewalkPauses> = OnceLock::new();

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
    namespace_test::in_namespace(name, deleted_during_index_rewalk);
}

fn deleted_during_index_rewalk() {
    let directory = tempfile::tempdir().expect("create the test directory");
    let root = directory.path().join("index");
    let runtime = directory.path().join("run");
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
    // The namespace test process stops the service when it exits.
    let service_config = config.clone();
    drop(thread::spawn(move || {
        service::serve(&service_config).expect("run the service");
    }));
    let before = published(&sizes, &publications, |report| report["state"] == "ready");
    assert_eq!(
        sample(&before, &deleted)["bytes"],
        worker::du_bytes(&deleted)
    );

    control::rewalk(&config, &RewalkTarget::OneRoot(root.clone())).expect("request the rewalk");
    let walking = published(&sizes, &publications, |report| report["state"] == "walking");
    assert_eq!(sample(&walking, &deleted), sample(&before, &deleted));

    fs::remove_dir_all(&deleted).expect("delete the published folder");
    fs::create_dir(&added).expect("create a folder to identify the new parent read");
    read_root.send(()).expect("release the root read");
    let progress = published(&sizes, &publications, |report| {
        report["state"] == "walking" && !sample(report, &added).is_null()
    });
    assert!(sample(&progress, &deleted).is_null(), "{progress}");
    assert_eq!(
        sample(&progress, &sibling),
        sample(&before, &sibling),
        "{progress}"
    );

    read_sibling.send(()).expect("release the next read");
    let after = published(&sizes, &publications, |report| {
        assert!(sample(report, &deleted).is_null(), "{report}");
        report["state"] == "ready"
    });
    assert_eq!(sample(&after, &root)["bytes"], worker::du_bytes(&root));
}

fn sample<'a>(root: &'a Value, path: &Path) -> &'a Value {
    &root["folders"][path.to_str().expect("read the test path")]
}

fn published(path: &Path, publications: &OwnedFd, accept: impl Fn(&Value) -> bool) -> Value {
    let start = Instant::now();
    loop {
        match fs::read(path) {
            Ok(bytes) => {
                let mut report: Value =
                    serde_json::from_slice(&bytes).expect("read a complete report");
                if accept(&report["roots"][0]) {
                    return report["roots"][0].take();
                }
            },
            Err(error) => assert_eq!(error.kind(), ErrorKind::NotFound, "{error}"),
        }

        let remaining = Duration::from_millis(800).saturating_sub(start.elapsed());
        let timeout = Timespec::try_from(remaining).expect("set the publication deadline");
        let mut events = [PollFd::new(publications, PollFlags::IN)];
        let ready = event::poll(&mut events, Some(&timeout)).expect("wait for a sizes file rename");
        assert!(ready > 0, "timed out waiting for the sizes file");
        rustix::io::read(publications, &mut [0; 4096]).expect("read the rename events");
    }
}
