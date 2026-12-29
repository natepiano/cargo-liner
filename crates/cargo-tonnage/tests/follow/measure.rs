//! Tests the measure mode on namespace-owned tmpfs.

use std::env;
use std::fs;
use std::fs::File;
use std::fs::OpenOptions;
use std::io;
use std::io::Write;
use std::os::unix::fs::FileExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use rustix::mount;
use serde_json::Value;

use super::index;
use super::namespace_test::Tmpfs;
use super::support;
use super::support::ServicePaths;
use super::support::TonnageProcess;
use crate::fixture;

fn complete_trace_lines(trace: &Path) -> io::Result<String> {
    let mut text = fs::read_to_string(trace)?;
    let end = text.rfind('\n').map_or(0, |newline| newline + 1);
    text.truncate(end);
    Ok(text)
}

#[test]
fn a_trace_offset_keeps_the_partial_call_for_the_next_read() {
    let folder = tempfile::tempdir().expect("create the trace directory");
    let trace = folder.path().join("partial.trace");
    fs::write(
        &trace,
        "42 0.000000000 close(3) = 0\n42 0.000000001 getdents64(4, [], ",
    )
    .expect("write the partial trace");
    let offset = complete_trace_lines(&trace)
        .expect("read the partial trace")
        .len();
    OpenOptions::new()
        .append(true)
        .open(&trace)
        .expect("open the trace")
        .write_all(b"32768) = 0\n42 0.000000002 close(4) = 0\n")
        .expect("finish the trace");

    let text = complete_trace_lines(&trace).expect("read the complete trace");
    let calls: Vec<_> = index::trace_calls(&text[offset..])
        .map(|(_, _, call)| call)
        .collect();
    assert_eq!(calls, ["getdents64(4, [], 32768) = 0", "close(4) = 0"]);
}

#[test]
fn a_change_reads_only_the_deepest_tracked_subtree() {
    support::in_namespace(
        "measure::a_change_reads_only_the_deepest_tracked_subtree",
        deepest_tracked_subtree,
    );
}

fn create_measure_tree(root: &Path) {
    for branch in [
        "left/busy/one",
        "left/busy/two",
        "left/quiet",
        "right/a",
        "right/b",
    ] {
        fs::create_dir_all(root.join(branch)).expect("create the measure tree");
    }
}

fn trace_measure_tree(paths: &ServicePaths, root: &Path, trace: &Path) -> TonnageProcess {
    settings(
        paths,
        format!(
            r#"[{{path = {}, depth = 2, follow = "measure"}}]"#,
            serde_json::to_string(root).expect("quote the measure root"),
        ),
    );
    TonnageProcess::start(&mut support::traced(
        &paths.command(&["serve"]),
        trace,
        &["-y", "-e", "trace=getdents64"],
    ))
}

fn deepest_tracked_subtree() {
    let paths = ServicePaths::new();
    let _mounted = namespace_filesystem(&paths);
    let parent = paths.drive.join("left");
    let changed = parent.join("busy");
    create_measure_tree(&paths.drive);
    let shared = changed.join("two/shared");
    write(&shared, 8192);
    fs::hard_link(&shared, parent.join("quiet/link")).expect("link across tracked folders");
    let file = File::create(changed.join("one/growing")).expect("create the changing file");
    let trace = paths.directory.path().join("subtree.trace");
    let mut service = trace_measure_tree(&paths, &paths.drive, &trace);
    let first = wait_for(&paths, &mut service, |report| {
        drive(report, 0)["state"] == "ready"
    });
    let mut offset = complete_trace_lines(&trace)
        .expect("read the first walk trace")
        .len();
    let subtree = ["left/busy", "left/busy/one", "left/busy/two"];
    for change in 1..=3 {
        // Each change adds six blocks. The sizes in expected identify the report after the last
        // write.
        for block in 0..6 {
            let position = ((change - 1) * 6 + block) * 8192;
            file.write_all_at(&[1], position)
                .expect("grow the busy file");
            thread::sleep(Duration::from_millis(2));
        }
        let expected = [&changed, &parent, &paths.drive].map(|path| (path, du(path)));
        wait_for(&paths, &mut service, |report| {
            let root = drive(report, 0);
            assert_eq!(root["state"], "ready", "{report}");
            assert_eq!(root["walked_at"], drive(&first, 0)["walked_at"]);
            expected
                .iter()
                .all(|(path, size)| bytes(root, path) == *size)
        });
        let (end, reads) = paths.wait_for_progress(&mut service, "finish the last measure", || {
            // Read the whole file, so a call that strace has not finished keeps the wait open.
            let text = fs::read_to_string(&trace).expect("read the measure trace");
            let batch = &text[offset..];
            if !batch.ends_with(" = 0\n") {
                return None;
            }
            let reads = folder_reads(batch);
            let complete = reads.len().is_multiple_of(subtree.len());
            let outside = reads
                .iter()
                .any(|path| !subtree.iter().any(|folder| path.ends_with(folder)));
            (complete || outside).then_some((text.len(), reads))
        });
        offset = end;
        let measures = reads.len() / subtree.len();
        eprintln!(
            "change {change}: {measures} measures, {} folder reads {reads:?}",
            reads.len()
        );
        assert!(measures > 0, "{reads:?}");
        assert_eq!(reads.len(), measures * subtree.len(), "{reads:?}");
        for folder in subtree {
            let count = reads.iter().filter(|path| path.ends_with(folder)).count();
            assert_eq!(count, measures, "{reads:?}");
        }
    }
}

#[test]
fn a_measure_root_counts_a_new_hard_link_once_across_tracked_folders() {
    support::in_namespace(
        "measure::a_measure_root_counts_a_new_hard_link_once_across_tracked_folders",
        link_across_tracked_folders,
    );
}

fn link_across_tracked_folders() {
    let paths = ServicePaths::new();
    let _mounted = namespace_filesystem(&paths);
    let root = paths.drive.join("measured");
    create_measure_tree(&root);
    let parent = root.join("left");
    let quiet = parent.join("quiet");
    let busy = parent.join("busy");
    let first = quiet.join("original");
    let second = busy.join("one/link");
    write(&first, 8192);

    let trace = paths.directory.path().join("links.trace");
    let mut service = trace_measure_tree(&paths, &root, &trace);
    let initial = wait_for(&paths, &mut service, |report| {
        drive(report, 0)["state"] == "ready"
    });
    let check_sizes = |service: &mut TonnageProcess| {
        // Include quiet and busy in expected because the parent and root totals can stay the same.
        let expected = [&quiet, &busy, &parent, &root].map(|path| (path, du(path)));
        wait_for(&paths, service, |report| {
            let current = drive(report, 0);
            assert_eq!(current["state"], "ready", "{report}");
            assert_eq!(current["attempt_id"], drive(&initial, 0)["attempt_id"]);
            expected
                .iter()
                .all(|(path, size)| bytes(current, path) == *size)
        });
    };
    check_sizes(&mut service);
    fs::hard_link(&first, &second).expect("link the quiet file into the busy folder");
    check_sizes(&mut service);
    fs::remove_file(&second).expect("remove the second name");
    check_sizes(&mut service);
    fs::hard_link(&first, &second).expect("restore the second name");
    check_sizes(&mut service);
    fs::remove_file(&first).expect("keep only the second name");
    check_sizes(&mut service);
    fs::rename(&second, &first).expect("move the single name back to the quiet folder");
    check_sizes(&mut service);

    let offset = complete_trace_lines(&trace)
        .expect("read the trace before the external link")
        .len();
    fs::hard_link(&first, paths.drive.join("outside")).expect("link outside the measured root");
    // Grow the file in quiet so check_sizes requires a new sample.
    write(&first, 16_384);
    check_sizes(&mut service);
    let text = complete_trace_lines(&trace).expect("read the external link trace");
    let reads = folder_reads(&text[offset..]);
    assert!(!reads.is_empty(), "{reads:?}");
    assert!(
        reads.iter().all(|path| path.ends_with("left/quiet")),
        "{reads:?}"
    );
}

#[test]
fn a_measure_root_counts_a_new_hard_link_once_across_nested_roots() {
    support::in_namespace(
        "measure::a_measure_root_counts_a_new_hard_link_once_across_nested_roots",
        link_across_nested_roots,
    );
}

fn link_across_nested_roots() {
    let paths = ServicePaths::new();
    let _mounted = namespace_filesystem(&paths);
    let outer = &paths.drive;
    create_measure_tree(outer);
    let quiet = outer.join("left/quiet");
    let nested = outer.join("right");
    let outer_file = quiet.join("original");
    let inner_file = nested.join("original");
    write(&outer_file, 8192);
    write(&inner_file, 16_384);
    settings(
        &paths,
        format!(
            r#"[{{path = {}, depth = 2, follow = "measure"}}, {{path = {}, depth = 0, follow = "measure"}}]"#,
            serde_json::to_string(outer).expect("quote the outer root"),
            serde_json::to_string(&nested).expect("quote the nested root"),
        ),
    );
    let mut service = TonnageProcess::start(&mut paths.command(&["serve"]));
    observe(&paths, &mut service, |report| {
        drive(report, 0)["state"] == "ready" && drive(report, 1)["state"] == "ready"
    });
    let check_sizes = |service: &mut TonnageProcess| {
        let report = sizes(&paths, service, outer, &quiet, &nested);
        for slot in 0..2 {
            assert_eq!(drive(&report, slot)["state"], "ready", "{report}");
        }
    };
    check_sizes(&mut service);
    let inner_link = nested.join("link");
    fs::hard_link(&outer_file, &inner_link).expect("link the quiet file into the nested root");
    check_sizes(&mut service);
    fs::remove_file(&inner_link).expect("remove the link in the nested root");
    check_sizes(&mut service);
    fs::hard_link(&inner_file, quiet.join("link"))
        .expect("link the nested file into the quiet folder");
    check_sizes(&mut service);
    fs::remove_file(&inner_file).expect("keep only the name in the quiet folder");
    check_sizes(&mut service);
}

fn folder_reads(trace: &str) -> Vec<PathBuf> {
    // Each small folder fits in one getdents64 buffer. The next call returns zero at EOF.
    trace
        .lines()
        .filter_map(|line| {
            let (_, call) = line.split_once("getdents64(")?;
            let (_, result) = call.rsplit_once(" = ").expect("read the getdents64 result");
            if result == "0" {
                return None;
            }
            let (_, descriptor) = call.split_once('<').expect("read the directory descriptor");
            let (path, _) = descriptor
                .split_once('>')
                .expect("read the descriptor path");
            Some(PathBuf::from(path))
        })
        .collect()
}

#[test]
fn measure_roots_follow_changes_on_one_filesystem() {
    support::in_namespace(
        "measure::measure_roots_follow_changes_on_one_filesystem",
        measure_roots,
    );
}

#[test]
fn rewalk_opens_a_new_or_replaced_root() {
    support::in_namespace("measure::rewalk_opens_a_new_or_replaced_root", rewalk_roots);
}

#[test]
fn an_ownership_change_keeps_published_samples_during_rewalk() {
    support::in_namespace(
        "measure::an_ownership_change_keeps_published_samples_during_rewalk",
        rewalk_ownership,
    );
}

#[test]
fn an_unsupported_root_leaves_another_filesystem_available() {
    support::in_namespace(
        "measure::an_unsupported_root_leaves_another_filesystem_available",
        unsupported_root,
    );
}

#[test]
fn a_rewalk_completes_while_writes_continue_during_the_first_walk() {
    support::in_namespace(
        "measure::a_rewalk_completes_while_writes_continue_during_the_first_walk",
        rewalk_during_first_walk,
    );
}

#[test]
fn a_measure_root_becomes_ready_and_stays_ready_under_steady_writes() {
    support::in_namespace(
        "measure::a_measure_root_becomes_ready_and_stays_ready_under_steady_writes",
        ready_under_steady_writes,
    );
}

fn ready_under_steady_writes() {
    let paths = ServicePaths::new();
    let _mounted = namespace_filesystem(&paths);
    let tracked = paths.drive.join("busy");
    fs::create_dir(&tracked).expect("create the tracked folder");
    let file = File::create(tracked.join("changing")).expect("create the busy file");
    file.write_all_at(&[1], 0)
        .expect("allocate the first block");
    let initial = du(&tracked);
    settings(
        &paths,
        paths.settings(1)[0].1.replace(r#""index""#, r#""measure""#),
    );

    thread::scope(|scope| {
        let (stop, done) = mpsc::channel::<()>();
        let (started, first_write) = mpsc::channel();
        let busy_file = &file;
        scope.spawn(move || {
            let mut byte = 0_u8;
            busy_file
                .write_all_at(&[byte], 0)
                .expect("start steady writes");
            started.send(()).expect("signal the first write");
            while done.recv_timeout(Duration::from_millis(2))
                == Err(mpsc::RecvTimeoutError::Timeout)
            {
                byte ^= 1;
                busy_file
                    .write_all_at(&[byte], 0)
                    .expect("keep the folder busy");
            }
        });
        first_write
            .recv_timeout(fixture::HANG_LIMIT)
            .expect("start steady writes before the first report");

        // The 8 ms delay at each getdents64 exit lets the writer thread run during
        // each completion read.
        let trace = paths.directory.path().join("busy.trace");
        let mut service = TonnageProcess::start(&mut support::traced(
            &paths.command(&["serve"]),
            &trace,
            &[
                "-e",
                "trace=getdents64",
                "-e",
                "inject=getdents64:delay_exit=8ms",
            ],
        ));
        let first =
            paths.wait_for_progress(&mut service, "reach ready under steady writes", || {
                let report = paths.read_sizes()?;
                let root = drive(&report, 0);
                assert_ne!(root["state"], "error", "{report}");
                (root["state"] == "ready").then_some(report)
            });
        let ready = drive(&first, 0);
        assert_eq!(bytes(ready, &tracked), initial);
        assert!(ready["walked_at"].is_u64(), "{first}");

        file.write_all_at(&[1], initial)
            .expect("allocate another block");
        let grown = du(&tracked);
        assert!(grown > initial);
        paths.wait_for_progress(&mut service, "publish the growth while still ready", || {
            let report = paths.read_sizes()?;
            let root = drive(&report, 0);
            assert_eq!(root["state"], "ready", "{report}");
            assert_eq!(root["walked_at"], ready["walked_at"]);
            (bytes(root, &tracked) == grown).then_some(())
        });
        drop(stop);
    });
}

#[test]
fn a_failed_containment_probe_reports_an_error() {
    support::in_namespace(
        "measure::a_failed_containment_probe_reports_an_error",
        failed_containment_probe,
    );
}

#[test]
fn a_failed_rewalk_probe_keeps_the_healthy_report() {
    support::in_namespace(
        "measure::a_failed_rewalk_probe_keeps_the_healthy_report",
        failed_rewalk_probe,
    );
}

#[test]
fn the_measure_worker_waits_for_both_limits() {
    const TEST: &str = "measure::the_measure_worker_waits_for_both_limits";
    const TRACE: &str = "CARGO_TONNAGE_LIMITS_TRACE";
    support::in_namespace(TEST, || {
        if let Some(trace) = env::var_os(TRACE) {
            worker_limits(Path::new(&trace));
            return;
        }
        let folder = tempfile::tempdir().expect("create the trace directory");
        let trace = folder.path().join("limits.trace");
        let mut test = Command::new(env::current_exe().expect("locate the test binary"));
        test.args(["--exact", TEST, "--nocapture"]);
        let output = support::traced(
            &test,
            &trace,
            &[
                "--relative-timestamps=ns",
                "-y",
                "-qq",
                "-e",
                "signal=none",
                "-e",
                "trace=write,openat2,open_by_handle_at",
            ],
        )
        .env(TRACE, &trace)
        .output()
        .expect("trace the write and the root reads");
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    });
}

#[test]
fn the_first_ready_measure_includes_a_change_during_the_walk() {
    support::in_namespace(
        "measure::the_first_ready_measure_includes_a_change_during_the_walk",
        first_ready_includes_change,
    );
}

fn namespace_filesystem(paths: &ServicePaths) -> Tmpfs<'_> { Tmpfs::mount(&paths.drive) }

fn measure_roots() {
    let paths = ServicePaths::new();
    let mounted = namespace_filesystem(&paths);
    let outer = paths.drive.join("outer");
    let real_inner = outer.join("nested");
    let inner = paths.drive.join("inner-bind");
    let left = outer.join("left");
    let right = outer.join("right");
    let deep = left.join("below-tracked-depth");
    for path in [&real_inner, &right, &deep, &inner] {
        fs::create_dir_all(path).expect("create a tracked folder");
    }
    mount::mount_bind(&real_inner, &inner).expect("bind the nested folder");
    let bound = Tmpfs(&inner);
    write(&inner.join("file"), 4096);
    write(&inner.join("shared"), 8192);
    fs::hard_link(real_inner.join("shared"), left.join("shared"))
        .expect("link an inode across roots");
    write(&deep.join("file"), 4096);

    let trace = paths.directory.path().join("marks.trace");
    let mut service = start_mixed_roots(&paths, &outer, &inner, &trace);
    let before = observe(&paths, &mut service, |report| {
        drive(report, 0)["state"] == "ready" && drive(report, 1)["state"] == "ready"
    });
    let initial = drive(&before, 0);
    assert_eq!(bytes(initial, &outer), du(&outer));
    assert_eq!(bytes(initial, &left), du(&left));
    assert_eq!(bytes(drive(&before, 1), &inner), du(&inner));
    assert!(sample(initial, &real_inner).is_null());
    assert!(sample(initial, &deep).is_null());
    let initial_trace = complete_trace_lines(&trace).expect("read the mark trace");
    assert_eq!(initial_trace.matches("FAN_MARK_FILESYSTEM").count(), 1);
    assert_eq!(reads_of(&initial_trace, "nested"), 0);

    write(&deep.join("file"), 16_384);
    let changed = sizes(&paths, &mut service, &outer, &left, &inner);
    let after_change = complete_trace_lines(&trace).expect("read the measure trace");
    let reads = &after_change[initial_trace.len()..];
    assert_eq!(reads_of(reads, "left"), 1, "{reads}");
    assert_eq!(reads_of(reads, "right"), 0, "{reads}");
    assert_eq!(reads_of(reads, "nested"), 0, "{reads}");
    assert_eq!(sample(drive(&changed, 0), &right), sample(initial, &right));
    assert_eq!(
        sample(drive(&changed, 1), &inner),
        sample(drive(&before, 1), &inner)
    );

    let outer_worker = reading_worker(&initial_trace, "right");
    // outer_worker reads "." for discovery and again for its own part after each folder change.
    let wait_for_outer_reads = |service: &mut TonnageProcess, offset: usize| {
        paths.wait_for_progress(service, "read the outer root twice", || {
            let text =
                complete_trace_lines(&trace).expect("read the trace after the folder change");
            (worker_reads(&text[offset..], outer_worker, ".") >= 2).then_some(text.len())
        })
    };
    let new = outer.join("new");
    let before_creation = after_change.len();
    fs::create_dir(&new).expect("create a tracked folder");
    write(&new.join("file"), 8192);
    let added = sizes(&paths, &mut service, &outer, &new, &inner);
    assert_eq!(bytes(drive(&added, 0), &new), du(&new));

    let before_rename = wait_for_outer_reads(&mut service, before_creation);
    fs::rename(&new, paths.drive.join("outside")).expect("move the tracked folder out of the root");
    let outer_bytes = du(&outer);
    observe(&paths, &mut service, |report| {
        sample(drive(report, 0), &new).is_null() && bytes(drive(report, 0), &outer) == outer_bytes
    });

    let before_nested = wait_for_outer_reads(&mut service, before_rename);
    fs::create_dir(paths.drive.join("unrelated")).expect("create a folder outside both roots");
    write(&inner.join("file"), 32_768);
    let nested = sizes(&paths, &mut service, &outer, &left, &inner);
    let after_nested = complete_trace_lines(&trace).expect("read the handle trace");
    assert!(after_nested.contains("open_by_handle_at("));
    let nested_reads = &after_nested[before_nested..];
    assert_eq!(reads_of(nested_reads, "nested"), 0);
    assert_eq!(
        worker_reads(nested_reads, outer_worker, "."),
        0,
        "{nested_reads}"
    );
    assert_eq!(drive(&nested, 0)["walked_at"], initial["walked_at"]);
    assert_eq!(
        drive(&nested, 1)["walked_at"],
        drive(&before, 1)["walked_at"]
    );
    assert_eq!(
        sample(drive(&nested, 0), &left),
        sample(drive(&changed, 0), &left)
    );
    // An outer-root publication ensures its worker has processed the earlier event.
    write(&outer.join("barrier"), 4096);
    sizes(&paths, &mut service, &outer, &left, &inner);
    let after_barrier =
        complete_trace_lines(&trace).expect("read the trace after the outer update");
    let outer_reads = &after_barrier[before_nested..];
    assert_eq!(
        worker_reads(outer_reads, outer_worker, "."),
        1,
        "{outer_reads}"
    );
    drop(service);
    drop(bound);
    drop(mounted);
}

fn start_mixed_roots(
    paths: &ServicePaths,
    outer: &Path,
    inner: &Path,
    trace: &Path,
) -> TonnageProcess {
    settings(
        paths,
        format!(
            r#"[{{path = {}, depth = 1, follow = "measure"}}, {{path = {}, depth = 0, follow = "index"}}]"#,
            serde_json::to_string(outer).expect("quote the outer path"),
            serde_json::to_string(inner).expect("quote the inner path"),
        ),
    );
    TonnageProcess::start(&mut support::traced(
        &paths.command(&["serve"]),
        trace,
        &["-e", "trace=fanotify_mark,open_by_handle_at,openat2"],
    ))
}

fn rewalk_roots() {
    for mode in ["measure", "index"] {
        rewalk_root(mode);
    }
}

fn rewalk_root(mode: &str) {
    let paths = ServicePaths::new();
    let _mounted = namespace_filesystem(&paths);
    let outer = paths.drive.join("outer");
    let inner = outer.join("new-root");
    let symlinked = paths.drive.join("symlink");
    fs::create_dir(&outer).expect("create the outer root");
    symlink(&outer, &symlinked).expect("create a symbolic link");
    settings(
        &paths,
        format!(
            r#"[{{path = {}, depth = 1, follow = "measure"}}, {{path = {}, depth = 0, follow = "{mode}"}}, {{path = {}, depth = 0, follow = "measure"}}]"#,
            serde_json::to_string(&outer).expect("quote the outer root"),
            serde_json::to_string(&inner).expect("quote the inner root"),
            serde_json::to_string(&symlinked).expect("quote the symbolic link"),
        ),
    );
    let mut service = TonnageProcess::start(&mut paths.command(&["serve"]));
    let initial = wait_for(&paths, &mut service, |report| {
        drive(report, 0)["state"] == "ready"
            && drive(report, 1)["state"] == "error"
            && drive(report, 2)["state"] == "error"
    });
    assert!(
        drive(&initial, 1)["error"]
            .as_str()
            .expect("read the open error")
            .contains("No such file")
    );
    assert!(
        drive(&initial, 2)["error"]
            .as_str()
            .expect("read the open error")
            .contains("symbolic link")
    );

    let missing_root = drive(&initial, 1);
    assert_eq!(missing_root["attempt_id"], 1);
    for attempt in [2, 3] {
        request_rewalk(&paths, &inner);
        let refused = wait_for(&paths, &mut service, |report| {
            drive(report, 1)["attempt_id"] == attempt
        });
        let root = drive(&refused, 1);
        assert_eq!(root["state"], "error");
        assert_eq!(root["error"], missing_root["error"]);
        assert_eq!(
            drive(&refused, 0)["attempt_id"],
            drive(&initial, 0)["attempt_id"]
        );
        assert_eq!(
            drive(&refused, 2)["attempt_id"],
            drive(&initial, 2)["attempt_id"]
        );
    }

    for (file_size, attempt) in [(4096, 4), (16_384, 5)] {
        fs::create_dir(&inner).expect("create the configured root");
        write(&inner.join("file"), file_size);
        request_rewalk(&paths, &inner);
        let settled = wait_for(&paths, &mut service, |report| {
            drive(report, 0)["state"] == "ready"
                && drive(report, 1)["state"] == "ready"
                && bytes(drive(report, 1), &inner) == file_size as u64
        });
        assert_eq!(drive(&settled, 1)["attempt_id"], attempt);
        assert_eq!(bytes(drive(&settled, 0), &outer), du(&outer));
        assert!(sample(drive(&settled, 0), &inner).is_null());
        if file_size == 4096 {
            fs::rename(&inner, paths.drive.join("old-root")).expect("move the old root away");
        }
    }
}

fn request_rewalk(paths: &ServicePaths, root: &Path) {
    let rewalk = paths
        .command(&[
            "rewalk",
            "--root",
            root.to_str().expect("read the configured path"),
        ])
        .output()
        .expect("request a rewalk");
    assert!(rewalk.status.success(), "{rewalk:?}");
}

fn rewalk_ownership() {
    for mode in ["measure", "index"] {
        rewalk_ownership_in_mode(mode);
    }
}

fn rewalk_ownership_in_mode(mode: &str) {
    let paths = ServicePaths::new();
    let _mounted = namespace_filesystem(&paths);
    let boundary = paths.drive.join("boundary");
    fs::create_dir(&boundary).expect("create the parent of the nested root");
    let inner = boundary.join("inner");
    let sibling = paths.drive.join("sibling");
    let descendant = sibling.join("descendant");
    fs::create_dir_all(&descendant).expect("create the sibling and its descendant");
    write(&sibling.join("original"), 4096);
    write(&descendant.join("allocated"), 16_384);
    let depth = if mode == "index" { 2 } else { 1 };
    let mut config = paths.settings(1);
    config[0].1 = format!(
        r#"[{{path = {}, depth = {depth}, follow = "{mode}"}}, {{path = {}, depth = 0, follow = "measure"}}]"#,
        serde_json::to_string(&paths.drive).expect("quote the outer root"),
        serde_json::to_string(&inner).expect("quote the inner root"),
    );
    "0.25".clone_into(&mut config[1].1);
    "1.0".clone_into(&mut config[2].1);
    "0.01".clone_into(&mut config[3].1);
    paths.write_settings(&config);
    let command = paths.command(&["serve"]);
    let trace = paths.directory.path().join("ownership.trace");
    let mut options = vec![
        "--relative-timestamps=ns",
        "-y",
        "-qq",
        "-s",
        "65535",
        "-e",
        "signal=none",
        "-e",
        "trace=openat2,getdents64,write,rename,renameat,renameat2",
    ];
    if mode == "index" {
        options.extend(["-e", "inject=getdents64:delay_enter=22ms"]);
    }
    let mut service = TonnageProcess::start(&mut support::traced(&command, &trace, &options));
    let initial = wait_for(&paths, &mut service, |report| {
        drive(report, 0)["state"] == "ready" && drive(report, 1)["state"] == "error"
    });
    assert_eq!(bytes(drive(&initial, 0), &paths.drive), du(&paths.drive));
    assert_eq!(bytes(drive(&initial, 0), &sibling), du(&sibling));

    fs::create_dir(&inner).expect("create the nested root");
    write(&inner.join("file"), 8192);
    let baseline = complete_trace_lines(&trace)
        .expect("read the first walk trace")
        .len();
    request_rewalk(&paths, &inner);
    let fresh = sibling.join("fresh");
    if mode == "index" {
        paths.wait_for_progress(&mut service, "start the sibling read on rewalk", || {
            let text = complete_trace_lines(&trace).expect("read the rewalk trace");
            (reads_of(&text[baseline..], "sibling") > 0).then_some(())
        });
        fs::create_dir(&fresh).expect("create a tracked child during the sibling read");
    }
    // The real service can replace sizes.json before the test reads a walking report.
    // Read each publication from the trace in the order of successful renames.
    paths.wait_for_progress(
        &mut service,
        "publish the pending child and retained root",
        || {
            let text = complete_trace_lines(&trace).expect("read the ownership trace");
            let mut saw_child_pending = mode == "measure";
            let mut saw_root_held = false;
            for report in ownership_reports(&text[baseline..]) {
                let outer = drive(&report, 0);
                assert_eq!(
                    sample(outer, &sibling),
                    sample(drive(&initial, 0), &sibling),
                    "{report}"
                );
                if outer["state"] == "walking" && !sample(outer, &fresh).is_null() {
                    assert!(sample(outer, &fresh)["measured_at"].is_null(), "{report}");
                    saw_child_pending = true;
                }
                if outer["state"] == "walking" && drive(&report, 1)["state"] == "ready" {
                    assert_eq!(
                        sample(outer, &paths.drive),
                        sample(drive(&initial, 0), &paths.drive),
                        "{report}"
                    );
                    saw_root_held = true;
                }
                if saw_child_pending && saw_root_held {
                    return Some(());
                }
            }
            None
        },
    );
    let current = wait_for(&paths, &mut service, |report| {
        drive(report, 0)["state"] == "ready"
    });
    assert_eq!(bytes(drive(&current, 0), &paths.drive), du(&paths.drive));
    assert_eq!(bytes(drive(&current, 0), &sibling), du(&sibling));
    assert!(sample(drive(&current, 0), &inner).is_null());
}

fn ownership_reports(trace: &str) -> impl Iterator<Item = Value> + '_ {
    let mut contents = String::new();
    index::trace_calls(trace).filter_map(move |(_, _, call)| {
        let (operation, result) = call.rsplit_once(" = ")?;
        if result.starts_with('-') {
            return None;
        }
        if operation.starts_with("write(")
            && let Some((_, payload)) = operation.split_once("/sizes.json.new>, ")
        {
            let (quoted, _) = payload.rsplit_once(", ")?;
            let chunk: String =
                serde_json::from_str(quoted).expect("decode the traced report write");
            contents.push_str(&chunk);
        }
        if operation.starts_with("rename")
            && operation.contains("/sizes.json\"")
            && !contents.is_empty()
        {
            let report = serde_json::from_str(&contents).expect("read the published report");
            contents.clear();
            return Some(report);
        }
        None
    })
}

fn unsupported_root() {
    let paths = ServicePaths::new();
    let _healthy = namespace_filesystem(&paths);
    let unsupported = paths.directory.path().join("unsupported");
    fs::create_dir(&unsupported).expect("create the ramfs mount point");
    mount::mount(
        "ramfs",
        &unsupported,
        "ramfs",
        mount::MountFlags::empty(),
        None,
    )
    .expect("mount the filesystem without directory handles");
    let _unsupported = Tmpfs(&unsupported);
    settings(
        &paths,
        format!(
            r#"[{{path = {}, depth = 0, follow = "index"}}, {{path = {}, depth = 0, follow = "index"}}]"#,
            serde_json::to_string(&unsupported).expect("quote the unsupported root"),
            serde_json::to_string(&paths.drive).expect("quote the healthy root"),
        ),
    );
    let mut service = TonnageProcess::start(&mut paths.command(&["serve"]));
    let ready = wait_for(&paths, &mut service, |report| {
        drive(report, 0)["state"] == "error" && drive(report, 1)["state"] == "ready"
    });
    assert_eq!(bytes(drive(&ready, 1), &paths.drive), du(&paths.drive));
    let error = drive(&ready, 0)["error"]
        .as_str()
        .expect("read the handle error");
    assert!(error.contains("Operation not supported"), "{error}");

    write(&paths.drive.join("file"), 8192);
    request_rewalk(&paths, &paths.drive);
    request_rewalk(&paths, &unsupported);
    let expected = du(&paths.drive);
    let updated = wait_for(&paths, &mut service, |report| {
        drive(report, 1)["state"] == "ready" && bytes(drive(report, 1), &paths.drive) == expected
    });
    assert_eq!(drive(&updated, 0)["error"], error);
}

fn rewalk_during_first_walk() {
    let paths = ServicePaths::new();
    let _mounted = namespace_filesystem(&paths);
    let inner = paths.drive.join("inner");
    fs::create_dir(paths.drive.join("last")).expect("create a folder to slow the first walk");
    settings(
        &paths,
        format!(
            r#"[{{path = {}, depth = 1, follow = "measure"}}, {{path = {}, depth = 0, follow = "index"}}]"#,
            serde_json::to_string(&paths.drive).expect("quote the outer root"),
            serde_json::to_string(&inner).expect("quote the inner root"),
        ),
    );
    let trace = paths.directory.path().join("sustained-writes.trace");
    let mut service = TonnageProcess::start(&mut support::traced(
        &paths.command(&["serve"]),
        &trace,
        &[
            "-e",
            "trace=openat2,getdents64",
            "-e",
            "inject=getdents64:delay_exit=20ms",
        ],
    ));
    let before_creation = paths.wait_for_progress(&mut service, "start reading the child", || {
        let text = complete_trace_lines(&trace).ok()?;
        (reads_of(&text, "last") > 0).then_some(text.len())
    });
    fs::create_dir(&inner).expect("create the nested root during the first walk");
    write(&inner.join("changing"), 8192);
    let file = OpenOptions::new()
        .write(true)
        .open(inner.join("changing"))
        .expect("open the file");
    thread::scope(|scope| {
        let (finish, running) = mpsc::channel::<()>();
        let writer = scope.spawn(move || {
            let mut byte = 0_u8;
            while matches!(
                running.recv_timeout(Duration::from_millis(3)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ) {
                byte ^= 1;
                assert_eq!(
                    file.write_at(&[byte], 0)
                        .expect("write during the first walk"),
                    1
                );
            }
        });
        // After before_creation, reads_of counts one root read for discovery and one for the
        // completion pass.
        paths.wait_for_progress(&mut service, "start a first-walk completion read", || {
            let text = complete_trace_lines(&trace).ok()?;
            (reads_of(&text[before_creation..], ".") >= 2).then_some(())
        });
        request_rewalk(&paths, &inner);
        let settled = wait_for(&paths, &mut service, |report| {
            drive(report, 0)["state"] == "ready" && drive(report, 1)["state"] == "ready"
        });
        assert!(!writer.is_finished(), "the writer must still be active");
        assert!(sample(drive(&settled, 0), &inner).is_null());
        assert_eq!(bytes(drive(&settled, 0), &paths.drive), du(&paths.drive));
        drop(finish);
    });
}

fn failed_containment_probe() {
    let paths = ServicePaths::new();
    let _mounted = namespace_filesystem(&paths);
    let outer = paths.drive.join("outer");
    let physical = outer.join("nested");
    let alias = paths.drive.join("alias");
    fs::create_dir_all(&physical).expect("create the nested root");
    fs::create_dir(&alias).expect("create the bind point");
    mount::mount_bind(&physical, &alias).expect("bind the nested root");
    let _bound = Tmpfs(&alias);
    settings(
        &paths,
        format!(
            r#"[{{path = {}, depth = 1, follow = "measure"}}, {{path = {}, depth = 0, follow = "index"}}]"#,
            serde_json::to_string(&outer).expect("quote the outer root"),
            serde_json::to_string(&alias).expect("quote the bind mount"),
        ),
    );
    let trace = paths.directory.path().join("placement.trace");
    let (status, error) = support::exit_output(&mut support::traced(
        &paths.command(&["serve"]),
        &trace,
        &[
            "-e",
            "trace=open_by_handle_at",
            "-e",
            "inject=open_by_handle_at:error=EIO:when=1",
        ],
    ));
    assert_eq!(status.code(), Some(1), "{error}");
    assert!(error.contains("cannot determine if"), "{error}");
    assert!(error.contains(&outer.display().to_string()), "{error}");
    assert!(error.contains(&alias.display().to_string()), "{error}");
    assert!(error.contains("Input/output error"), "{error}");
    assert!(!paths.sizes_path().exists());
}

fn failed_rewalk_probe() {
    let paths = ServicePaths::new();
    let _mounted = namespace_filesystem(&paths);
    let outer = paths.drive.join("outer");
    let physical = outer.join("nested");
    let alias = paths.drive.join("alias");
    fs::create_dir_all(&physical).expect("create the nested root");
    fs::write(physical.join("data"), [1; 4096]).expect("allocate blocks in the nested root");
    fs::create_dir(&alias).expect("create the bind point");
    mount::mount_bind(&physical, &alias).expect("bind the nested root");
    let _bound = Tmpfs(&alias);
    let mut config = paths.settings(1);
    config[0].1 = format!(
        r#"[{{path = {}, depth = 1, follow = "measure"}}, {{path = {}, depth = 0, follow = "index"}}]"#,
        serde_json::to_string(&outer).expect("quote the outer root"),
        serde_json::to_string(&alias).expect("quote the bind mount"),
    );
    "0.04".clone_into(&mut config[1].1);
    "1.0".clone_into(&mut config[2].1);
    "0.04".clone_into(&mut config[3].1);
    "0.04".clone_into(&mut config[4].1);
    paths.write_settings(&config);
    let mut service = TonnageProcess::start(&mut paths.command(&["serve"]));
    let healthy = observe(&paths, &mut service, |report| {
        drive(report, 0)["state"] == "ready" && drive(report, 1)["state"] == "ready"
    });
    assert_eq!(bytes(drive(&healthy, 0), &outer), du(&outer));
    assert!(sample(drive(&healthy, 0), &physical).is_null());

    // The bind alias still names the folder below the new mount.
    let cover = Tmpfs::mount(&physical);
    let (status, error) =
        support::exit_output(paths.command(&["rewalk"]).arg("--root").arg(&outer));
    assert_eq!(status.code(), Some(1), "{error}");
    assert_eq!(error.lines().count(), 1, "{error}");
    assert!(error.contains("cannot determine if"), "{error}");
    assert!(error.contains(&outer.display().to_string()), "{error}");
    assert!(error.contains(&alias.display().to_string()), "{error}");
    assert!(error.contains("Invalid cross-device link"), "{error}");
    let report = paths.read_sizes().expect("read the report after refusal");
    assert_eq!(report["roots"], healthy["roots"]);
    assert!(service.exited().is_none());
    let old = File::open(paths.sizes_path()).expect("open the report after refusal");
    let inode = old.metadata().expect("read the report inode").ino();
    let later: Value =
        paths.wait_for_progress(&mut service, "publish again after the refusal", || {
            let current = File::open(paths.sizes_path()).ok()?;
            if current.metadata().ok()?.ino() == inode {
                return None;
            }
            Some(serde_json::from_reader(current).expect("read the later report"))
        });
    assert_eq!(later["roots"], healthy["roots"]);

    drop(cover);
    let moved = outer.join("moved");
    fs::rename(&physical, &moved).expect("move the folder that the alias names");
    fs::create_dir(&physical).expect("create a folder at the old path");
    fs::write(physical.join("new"), [2; 8192]).expect("allocate blocks in the new folder");
    let wanted = du(&physical);
    request_rewalk(&paths, &outer);
    let restored = observe(&paths, &mut service, |report| {
        drive(report, 0)["state"] == "ready"
            && bytes(drive(report, 0), &physical) == wanted
            && sample(drive(report, 0), &moved).is_null()
            && drive(report, 1)["state"] == "ready"
    });
    assert!(sample(drive(&restored, 0), &moved).is_null());
    assert_eq!(bytes(drive(&restored, 0), &outer), du(&outer));
    assert_eq!(bytes(drive(&restored, 1), &alias), du(&moved));
}

fn worker_limits(trace: &Path) {
    for (interval, share, quiet, wakes) in [
        ("0.16", "1.0", Duration::from_millis(70), true),
        (
            "0.000000001",
            "0.000000001",
            Duration::from_millis(120),
            false,
        ),
    ] {
        let paths = ServicePaths::new();
        let _mounted = namespace_filesystem(&paths);
        let mut config = paths.settings(0);
        config[0].1 = config[0].1.replace(r#""index""#, r#""measure""#);
        interval.clone_into(&mut config[1].1);
        share.clone_into(&mut config[2].1);
        "0.01".clone_into(&mut config[3].1);
        paths.write_settings(&config);
        let mut service = TonnageProcess::start(&mut paths.command(&["serve"]));
        let initial = wait_for(&paths, &mut service, |report| {
            drive(report, 0)["state"] == "ready"
        });
        assert_eq!(bytes(drive(&initial, 0), &paths.drive), du(&paths.drive));
        let baseline = complete_trace_lines(trace)
            .expect("read the initial trace")
            .len();
        let file = paths.drive.join("file");
        let descriptor = format!("<{}>", file.display());
        write(&file, 8192);
        let changed = Instant::now();
        let wanted = du(&paths.drive);
        paths.wait_for_progress(
            &mut service,
            "process the change without measuring early",
            || {
                let text = complete_trace_lines(trace).expect("read the trace after the change");
                let added = &text[baseline..];
                let (written, _, _) = index::trace_calls(added).find(|(_, _, call)| {
                    call.starts_with("write(") && call.contains(&descriptor)
                })?;
                // Compare quiet with the traced operations even if the observer resumes late.
                let early = index::trace_calls(added)
                    .filter(|(at, _, call)| *at < written + quiet && reads_of(call, ".") != 0)
                    .count();
                assert_eq!(early, 0, "{interval} {share}: {added}");
                (changed.elapsed() >= quiet && added.contains("open_by_handle_at(")).then_some(())
            },
        );
        if wakes {
            wait_for(&paths, &mut service, |report| {
                bytes(drive(report, 0), &paths.drive) == wanted
            });
            let text =
                complete_trace_lines(trace).expect("read the trace after the scheduled measure");
            assert_eq!(reads_of(&text[baseline..], "."), 1, "{text}");
        }
    }
}

fn first_ready_includes_change() {
    let paths = ServicePaths::new();
    let _mounted = namespace_filesystem(&paths);
    fs::create_dir(paths.drive.join("last")).expect("create the last folder");
    let mut settings = paths.settings(1);
    settings[0].1 = settings[0].1.replace(r#""index""#, r#""measure""#);
    "2".clone_into(&mut settings[1].1);
    "1.0".clone_into(&mut settings[2].1);
    "0.02".clone_into(&mut settings[3].1);
    paths.write_settings(&settings);
    let trace = paths.directory.path().join("first-walk.trace");
    let mut service = TonnageProcess::start(&mut support::traced(
        &paths.command(&["serve"]),
        &trace,
        &[
            "-e",
            "trace=openat2,getdents64",
            "-e",
            "inject=getdents64:delay_exit=120ms:when=6+2",
        ],
    ));
    // strace prints the zero result before delay_exit releases the worker.
    // Call 6 ends the child read. Call 8 ends the first completion read of the root.
    let before_change = paths.wait_for_progress(&mut service, "start reading the child", || {
        let text = complete_trace_lines(&trace).ok()?;
        (reads_of(&text, "last") > 0).then_some(text.len())
    });
    write(&paths.drive.join("during-walk"), 8192);
    paths.wait_for_progress(
        &mut service,
        "read the root again during the completion pass",
        || {
            let text = complete_trace_lines(&trace).ok()?;
            let worker = reading_worker(&text, "last");
            text[before_change..]
                .lines()
                .filter(|line| line.split_ascii_whitespace().next() == Some(worker))
                .skip_while(|line| reads_of(line, ".") == 0)
                .any(|line| line.contains("getdents64(") && line.contains(" = 0 (DELAYED)"))
                .then_some(())
        },
    );
    write(&paths.drive.join("during-catch-up"), 16_384);
    let wanted = du(&paths.drive);
    wait_for(&paths, &mut service, |report| {
        let root = drive(report, 0);
        assert_ne!(root["state"], "error", "{report}");
        if root["state"] == "ready" {
            assert_eq!(bytes(root, &paths.drive), wanted, "{report}");
            return true;
        }
        false
    });
}

fn settings(paths: &ServicePaths, roots: String) {
    let mut settings = paths.settings(1);
    settings[0].1 = roots;
    "0.04".clone_into(&mut settings[1].1);
    "1.0".clone_into(&mut settings[2].1);
    "0.02".clone_into(&mut settings[3].1);
    paths.write_settings(&settings);
}

fn reads_of(trace: &str, relative: &str) -> usize {
    let named = format!(r#", "{relative}", "#);
    trace
        .lines()
        .filter(|line| {
            line.contains("openat2(") && line.contains(&named) && !line.contains("O_PATH")
        })
        .count()
}

fn reading_worker<'a>(trace: &'a str, relative: &str) -> &'a str {
    trace
        .lines()
        .find(|line| reads_of(line, relative) != 0)
        .and_then(|line| line.split_ascii_whitespace().next())
        .expect("find the thread that read the folder")
}

fn worker_reads(trace: &str, worker: &str, relative: &str) -> usize {
    trace
        .lines()
        .filter(|line| line.split_ascii_whitespace().next() == Some(worker))
        .map(|line| reads_of(line, relative))
        .sum()
}

fn drive(report: &Value, slot: usize) -> &Value { &report["roots"][slot] }

fn sample<'a>(drive: &'a Value, path: &Path) -> &'a Value {
    &drive["folders"][path.to_str().expect("read the test path")]
}

fn bytes(drive: &Value, path: &Path) -> u64 {
    sample(drive, path)["bytes"].as_u64().unwrap_or(u64::MAX)
}

fn sizes(
    paths: &ServicePaths,
    service: &mut TonnageProcess,
    outer: &Path,
    tracked: &Path,
    inner: &Path,
) -> Value {
    let (outer_bytes, tracked_bytes, inner_bytes) = (du(outer), du(tracked), du(inner));
    observe(paths, service, |report| {
        bytes(drive(report, 0), outer) == outer_bytes
            && bytes(drive(report, 0), tracked) == tracked_bytes
            && bytes(drive(report, 1), inner) == inner_bytes
    })
}

fn observe(
    paths: &ServicePaths,
    service: &mut TonnageProcess,
    matches: impl Fn(&Value) -> bool,
) -> Value {
    wait_for(paths, service, |report| {
        for slot in 0..2 {
            assert_ne!(drive(report, slot)["state"], "error", "{report}");
        }
        matches(report)
    })
}

fn wait_for(
    paths: &ServicePaths,
    service: &mut TonnageProcess,
    accept: impl Fn(&Value) -> bool,
) -> Value {
    paths.wait_for_progress(service, "publish the measured sizes", || {
        let report = paths.read_sizes()?;
        accept(&report).then_some(report)
    })
}

fn write(path: &Path, bytes: usize) {
    fs::write(path, vec![1; bytes]).expect("write the test file");
}

fn du(path: &Path) -> u64 {
    let result = Command::new("du")
        .args(["-s", "-x", "-B1", "--"])
        .arg(path)
        .output()
        .expect("run du");
    assert!(result.status.success(), "{result:?}");
    String::from_utf8(result.stdout)
        .expect("read du output")
        .split_ascii_whitespace()
        .next()
        .expect("read the du size")
        .parse()
        .expect("parse the du size")
}
