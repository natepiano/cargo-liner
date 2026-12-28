//! Checks index updates against du on a live filesystem.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::fs::File;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc;
use std::sync::mpsc::RecvTimeoutError;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use rustix::fs::inotify;
use serde_json::Value;

use super::HANG_LIMIT;
use super::file_event;
use super::namespace_test;
use super::support;
use super::support::ServicePaths;
use super::support::TonnageProcess;
use crate::fixture;

const SETTLE: Duration = Duration::from_millis(25);
const SHRINK_TEST: &str =
    "index::an_indexed_shrink_replaces_a_nested_measure_charge_at_publication";
const SHRINK_TRACE: &str = "CARGO_TONNAGE_SHRINK_TRACE";
const SHRUNK_LENGTH: u64 = 4096;

#[test]
fn index_updates_publish_du_sizes_under_steady_changes() {
    support::in_namespace(
        "index::index_updates_publish_du_sizes_under_steady_changes",
        updates,
    );
}

fn updates() {
    let paths = ServicePaths::new();
    let _mount = namespace_test::Tmpfs::mount(&paths.drive);
    let root = paths.drive.join("index");
    let [left, right, outside] = make_folders(&paths, &root);
    let (changes, mut service, ready) = start(&paths, &root);
    let walked_at = &ready["walked_at"];

    let file = left.join("file");
    let moved = right.join("moved");
    let nested = left.join("nested");
    let moved_folder = right.join("nested");
    let out_folder = outside.join("nested");
    let linked = right.join("linked");
    let write = |path: &Path, bytes| fs::write(path, vec![1; bytes]).expect("write a file");

    let mut apply = |label: &str, change: &mut dyn FnMut(), absent: &[&Path], tracked: &[&Path]| {
        change();
        let expected = du(std::iter::once(root.as_path()));
        let child_bytes = du(tracked.iter().copied());
        let report = published(&mut service, &paths, &changes, label, |report| {
            report["state"] == "ready"
                && report["walked_at"] == *walked_at
                && bytes(report, &root) == expected
                && tracked.iter().map(|path| bytes(report, path)).sum::<u64>() == child_bytes
                && absent.iter().all(|path| sample(report, path).is_null())
        });
        assert_eq!(report["walked_at"], *walked_at);
        assert_eq!(report["attempt_id"], ready["attempt_id"], "{label}");
    };
    apply(
        "create a file",
        &mut || write(&file, 8192),
        &[],
        &[&left, &right],
    );
    for bytes in [12_288, 24_576, 36_864] {
        apply(
            "grow a file",
            &mut || write(&file, bytes),
            &[],
            &[&left, &right],
        );
    }
    apply(
        "move a file",
        &mut || fs::rename(&file, &moved).expect("move the file"),
        &[],
        &[&right],
    );
    // Keep the unlinked inode alive until the index reports the deletion.
    let opened = File::open(&moved).expect("open the file before deletion");
    apply(
        "delete a file",
        &mut || fs::remove_file(&moved).expect("delete the file"),
        &[],
        &[&left, &right],
    );
    drop(opened);
    apply(
        "create a folder",
        &mut || {
            fs::create_dir(&nested).expect("create a tracked folder");
            write(&nested.join("data"), 8192);
        },
        &[],
        &[&nested],
    );
    apply(
        "move a folder",
        &mut || fs::rename(&nested, &moved_folder).expect("move the folder"),
        &[&nested],
        &[&moved_folder],
    );
    apply(
        "move a folder outside",
        &mut || fs::rename(&moved_folder, &out_folder).expect("move outside the index"),
        &[&moved_folder],
        &[&left, &right],
    );
    apply(
        "add a hard link",
        &mut || {
            write(&file, 4096);
            fs::hard_link(&file, &linked).expect("place a hard link in the other folder");
        },
        &[],
        &[&left, &right],
    );
    apply(
        "grow a hard-linked file",
        &mut || write(&linked, 49_152),
        &[],
        &[&left, &right],
    );
    apply(
        "remove one hard link and grow the file",
        &mut || {
            fs::remove_file(&file).expect("remove the first name");
            write(&linked, 61_440);
        },
        &[],
        &[&right],
    );
}

#[test]
fn an_indexed_shrink_replaces_a_nested_measure_charge_at_publication() {
    support::in_namespace(SHRINK_TEST, || {
        if let Some(trace) = env::var_os(SHRINK_TRACE) {
            mixed_shrink(Path::new(&trace));
            return;
        }
        let directory = tempfile::tempdir().expect("create the trace directory");
        let trace = directory.path().join("shrink.trace");
        let mut test = Command::new(env::current_exe().expect("locate the test binary"));
        test.args(["--exact", SHRINK_TEST, "--nocapture"]);
        let output = support::traced(
            &test,
            &trace,
            &[
                "--relative-timestamps=ns",
                "--syscall-times=ns",
                "-y",
                "-Y",
                "-qq",
                "-s",
                "8192",
                "-e",
                "signal=none",
                "-e",
                "trace=ftruncate,write,rename,renameat,renameat2,getdents64,open_by_handle_at",
            ],
        )
        .env(SHRINK_TRACE, trace)
        .output()
        .expect("trace the shrink and publication");
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    });
}

fn mixed_shrink(trace: &Path) {
    let paths = ServicePaths::new();
    let _mounted = namespace_test::Tmpfs::mount(&paths.drive);
    let outer = paths.drive.join("outer");
    let inner = outer.join("measure");
    fs::create_dir_all(&inner).expect("create the roots");
    let file = outer.join("file");
    fs::write(&file, [1; 16_384]).expect("write the shared file");
    fs::hard_link(&file, inner.join("link")).expect("link the file into the measure root");

    let mut settings = paths.settings(1);
    settings[0].1 = format!(
        r#"[{{path = {}, depth = 1, follow = "index"}}, {{path = {}, depth = 0, follow = "measure"}}]"#,
        serde_json::to_string(&outer).expect("quote the index path"),
        serde_json::to_string(&inner).expect("quote the measure path")
    );
    settings[3].1 = SETTLE.as_secs_f64().to_string();
    paths.write_settings(&settings);
    let changes = watch_publications(&paths);
    let mut service = TonnageProcess::start(&mut paths.command(&["serve"]));
    let initial = publication(
        &mut service,
        &paths,
        &changes,
        Instant::now() + HANG_LIMIT,
        "first walk",
        |report| report["roots"][0]["state"] == "ready" && report["roots"][1]["state"] == "ready",
    );
    let measure_before = &initial["roots"][1];
    let initial_bytes = bytes(&initial["roots"][0], &outer);
    assert_eq!(initial_bytes, du([outer.as_path()]));
    let trace_changes = inotify::init(inotify::CreateFlags::CLOEXEC).expect("start inotify");
    inotify::add_watch(&trace_changes, trace, inotify::WatchFlags::MODIFY)
        .expect("watch the shrink trace");

    fs::File::options()
        .write(true)
        .open(&file)
        .expect("open the shared file")
        .set_len(SHRUNK_LENGTH)
        .expect("shrink the shared file");
    let expected = du([outer.as_path()]);
    assert_ne!(initial_bytes, expected);
    let limit = SETTLE + SETTLE + Duration::from_secs(1);
    let deadline = Instant::now() + HANG_LIMIT;
    loop {
        let log = fs::read_to_string(trace).expect("read the shrink trace");
        if let Some(elapsed) = shrink_publication(&log, &file, |report| {
            report["roots"][0]["state"] == "ready"
                && bytes(&report["roots"][0], &outer) == expected
                && report["roots"][1] == *measure_before
        }) {
            assert!(
                elapsed <= limit,
                "the matching shrink rename took {elapsed:?}, above {limit:?}"
            );
            break;
        }
        assert!(
            file_event(&mut service, &trace_changes, deadline, "publish the shrink"),
            "no rename published the new outer total and the unchanged nested sample: {:?}",
            paths.read_sizes(),
        );
    }
}

fn shrink_publication(
    log: &str,
    file: &Path,
    matches: impl Fn(&Value) -> bool,
) -> Option<Duration> {
    let truncate = format!("<{}>, {SHRUNK_LENGTH})", file.display());
    let mut began = None;
    let mut report_text = String::new();
    let mut calls = Vec::new();
    for (at, process, call) in trace_calls(log) {
        let (operation, result) = call.rsplit_once(" = ")?;
        let successful = !result.starts_with('-');
        if successful && operation.starts_with("ftruncate(") && operation.contains(&truncate) {
            began = Some(at);
        }
        if began.is_some() && !process.ends_with("<du>") {
            calls.push(operation.split_once('(')?.0.to_owned());
        }
        if successful
            && operation.starts_with("write(")
            && let Some((_, payload)) = operation.split_once("/sizes.json.new>, ")
        {
            let (quoted, _) = payload.rsplit_once(", ")?;
            let text: String = serde_json::from_str(quoted).expect("decode the traced sizes write");
            report_text.push_str(&text);
        }
        if operation.starts_with("rename") && operation.contains("/sizes.json\"") {
            let text = std::mem::take(&mut report_text);
            let Some(began) = began else { continue };
            if !successful {
                continue;
            }
            let report: Value = serde_json::from_str(&text).expect("read the renamed report");
            if matches(&report) {
                assert!(calls.iter().any(|call| call == "open_by_handle_at"));
                assert!(!calls.iter().any(|call| call == "getdents64"), "{calls:?}");
                let (_, duration) = result.rsplit_once(" <")?;
                return (at + trace_duration(duration.trim_end_matches('>'))).checked_sub(began);
            }
        }
    }
    None
}

pub(super) fn trace_calls(log: &str) -> impl Iterator<Item = (Duration, &str, Cow<'_, str>)> {
    // Keep every delta in the shared monotonic clock, including failed calls.
    let mut at = Duration::ZERO;
    let mut unfinished = BTreeMap::new();
    log.split_inclusive('\n').filter_map(move |line| {
        let line = line.strip_suffix('\n')?;
        let end_of_pid = line.find(['<', ' '])?;
        let pid = &line[..end_of_pid];
        let end_of_process = if line.as_bytes().get(end_of_pid) == Some(&b'<') {
            line.find("> ")? + 1
        } else {
            end_of_pid
        };
        let (process, entry) = line.split_at(end_of_process);
        let (delta, call) = entry.trim_start().split_once(' ')?;
        at += trace_duration(delta);
        if let Some(prefix) = call.strip_suffix(" <unfinished ...>") {
            unfinished.insert(pid, (at, prefix));
            return None;
        }
        if call.starts_with("<... ") {
            let (_, suffix) = call.split_once(" resumed>")?;
            let (entered, prefix) = unfinished.remove(pid)?;
            return Some((entered, process, Cow::Owned(format!("{prefix}{suffix}"))));
        }
        Some((at, process, Cow::Borrowed(call)))
    })
}

fn trace_duration(value: &str) -> Duration {
    let (seconds, nanos) = value.split_once('.').expect("split the strace time");
    let seconds = seconds.parse().expect("read seconds");
    let nanos = nanos.parse().expect("read nanoseconds");
    Duration::new(seconds, nanos)
}

#[test]
fn steady_index_changes_meet_the_publication_bound_with_a_scaled_settle() {
    support::in_namespace(
        "index::steady_index_changes_meet_the_publication_bound_with_a_scaled_settle",
        scaled_publication,
    );
}

fn scaled_publication() {
    // Scale the deployment times by 1/20.
    const DEPLOYMENT_SETTLE: Duration = Duration::from_millis(150);

    let paths = ServicePaths::new();
    let measure = paths.directory.path().join("measure");
    fs::create_dir(&measure).expect("create the measure mount");
    let _indexed = namespace_test::Tmpfs::mount(&paths.drive);
    let _measured = namespace_test::Tmpfs::mount(&measure);
    let probe = paths.drive.join("probe");
    let traffic = paths.drive.join("traffic");
    fs::create_dir(&probe).expect("create the tracked test folder");
    fs::create_dir(&traffic).expect("create the traffic folder");
    let mut settings = paths.settings(1);
    settings[0].1 = format!(
        r#"[{{path = {}, depth = 1, follow = "index"}}, {{path = {}, depth = 0, follow = "measure"}}]"#,
        serde_json::to_string(&paths.drive).expect("quote the index path"),
        serde_json::to_string(&measure).expect("quote the measure path")
    );
    "0.0005".clone_into(&mut settings[1].1);
    "1".clone_into(&mut settings[2].1);
    settings[3].1 = DEPLOYMENT_SETTLE.as_secs_f64().to_string();
    paths.write_settings(&settings);
    let notifications = watch_publications(&paths);
    let mut service = TonnageProcess::start(&mut paths.command(&["serve"]));
    let publication =
        |service: &mut TonnageProcess, label: &str, matches: &dyn Fn(&Value) -> bool| {
            matching_publication(
                service,
                &paths,
                &notifications,
                Instant::now() + HANG_LIMIT,
                label,
                matches,
            )
            .1
        };
    let initial = publication(&mut service, "first walk", &|report| {
        report["roots"][0]["state"] == "ready" && report["roots"][1]["state"] == "ready"
    });

    let measured_file = measure.join("file");
    fs::write(&measured_file, [1; 8192]).expect("start the earlier measure batch");
    let measured_bytes = du([measure.as_path()]);
    // `publication` returns `measured` before the write to `probe` so the index rename cannot
    // replace the measure report first.
    let measured = publication(&mut service, "measure change", &|report| {
        bytes(&report["roots"][1], &measure) == measured_bytes
    });
    assert_ne!(
        measured["roots"][1]["folders"],
        initial["roots"][1]["folders"]
    );
    assert_eq!(
        bytes(&measured["roots"][0], &probe),
        bytes(&initial["roots"][0], &probe)
    );

    thread::scope(|scope| {
        let (stop, done) = mpsc::channel::<()>();
        let (started, ready) = mpsc::channel();
        scope.spawn(move || {
            let busy_file = traffic.join("file");
            let mut size = 4096;
            let mut write_pair = || {
                fs::write(&busy_file, vec![1; size]).expect("continue the index changes");
                fs::write(&measured_file, vec![1; size]).expect("continue the measure changes");
                size = 16_384 - size;
            };
            write_pair();
            started.send(()).expect("signal the first pair of writes");
            while done.recv_timeout(Duration::from_millis(4)) == Err(RecvTimeoutError::Timeout) {
                write_pair();
            }
        });
        fixture::progress(
            "start both traffic writes",
            || paths.read_sizes(),
            |retry| {
                service.check_running("start both traffic writes");
                match ready.recv_timeout(retry) {
                    Err(RecvTimeoutError::Timeout) => None,
                    result => Some(result),
                }
            },
        )
        .expect("the traffic writer must send the first signal");
        fs::write(probe.join("file"), [1; 16_384]).expect("start the index batch");
        let expected = du([probe.as_path()]);
        let updated = publication(&mut service, "index size under steady changes", &|report| {
            bytes(&report["roots"][0], &probe) == expected
        });
        assert_eq!(
            updated["roots"][0]["walked_at"],
            initial["roots"][0]["walked_at"]
        );
        drop(stop);
    });
}

fn make_folders(paths: &ServicePaths, root: &Path) -> [PathBuf; 3] {
    let folders = [
        root.join("left"),
        root.join("right"),
        paths.drive.join("outside"),
    ];
    for path in &folders {
        fs::create_dir_all(path).expect("create a test folder");
    }
    folders
}

fn start(paths: &ServicePaths, root: &Path) -> (OwnedFd, TonnageProcess, Value) {
    let mut settings = paths.settings(2);
    settings[0].1 = format!(
        r#"[{{path = {}, depth = 2, follow = "index"}}]"#,
        serde_json::to_string(&root).expect("quote the root")
    );
    settings[3].1 = SETTLE.as_secs_f64().to_string();
    paths.write_settings(&settings);
    let changes = watch_publications(paths);
    let mut service = TonnageProcess::start(&mut paths.command(&["serve"]));
    let ready = published(&mut service, paths, &changes, "first walk", |root| {
        root["state"] == "ready"
    });
    (changes, service, ready)
}

fn watch_publications(paths: &ServicePaths) -> OwnedFd {
    fs::create_dir_all(paths.runtime()).expect("create the runtime folder");
    let changes = inotify::init(inotify::CreateFlags::CLOEXEC).expect("start inotify");
    inotify::add_watch(&changes, paths.runtime(), inotify::WatchFlags::MOVED_TO)
        .expect("watch for sizes file renames");
    changes
}

fn du<'a>(paths: impl IntoIterator<Item = &'a Path>) -> u64 {
    let output = Command::new("du")
        .args(["-sx", "-B1", "--"])
        .args(paths)
        .output()
        .expect("run du");
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout)
        .expect("read du")
        .lines()
        .map(|line| {
            line.split_once('\t')
                .expect("read a du record")
                .0
                .parse::<u64>()
                .expect("read bytes")
        })
        .sum()
}

fn sample<'a>(report: &'a Value, path: &Path) -> &'a Value {
    &report["folders"][path.to_str().expect("read the test path")]
}

fn bytes(report: &Value, path: &Path) -> u64 {
    sample(report, path)["bytes"].as_u64().unwrap_or_default()
}

fn published(
    service: &mut TonnageProcess,
    paths: &ServicePaths,
    notifications: &OwnedFd,
    label: &str,
    matches: impl Fn(&Value) -> bool,
) -> Value {
    // Give ordinary du checks time to read the report.
    let deadline = Instant::now() + HANG_LIMIT;
    let mut report = publication(service, paths, notifications, deadline, label, |report| {
        matches(&report["roots"][0])
    });
    report["roots"][0].take()
}

fn publication(
    service: &mut TonnageProcess,
    paths: &ServicePaths,
    notifications: &OwnedFd,
    deadline: Instant,
    label: &str,
    mut matches: impl FnMut(&Value) -> bool,
) -> Value {
    let (at, report) =
        matching_publication(service, paths, notifications, deadline, label, &mut matches);
    assert!(
        at <= deadline,
        "the rename after {label} missed its deadline. Last report: {report}"
    );
    report
}

fn matching_publication(
    service: &mut TonnageProcess,
    paths: &ServicePaths,
    notifications: &OwnedFd,
    deadline: Instant,
    label: &str,
    mut matches: impl FnMut(&Value) -> bool,
) -> (Instant, Value) {
    loop {
        assert!(
            file_event(service, notifications, deadline, label),
            "timed out after {label}: {:?}",
            paths.read_sizes()
        );
        let at = Instant::now();
        if let Some(report) = paths.read_sizes() {
            assert_ne!(
                report["roots"][0]["state"], "error",
                "{}",
                report["roots"][0]
            );
            if matches(&report) {
                return (at, report);
            }
        }
    }
}
