//! Tests the command line, control socket and sizes file of cargo-tonnage.
#![cfg(target_os = "linux")]
#![allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]

use std::fs;
use std::fs::File;
use std::io;
use std::io::BufRead;
use std::io::BufReader;
use std::io::Read;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::ExitStatus;
use std::sync::Barrier;
use std::thread;
use std::time::SystemTime;

use serde_json::Value;

use self::support::BINARY;
use self::support::RESPONSE_LIMIT;
use self::support::ServicePaths;
use self::support::TRACKED_DEPTH;
use self::support::TonnageProcess;
use self::support::exit_output;
use self::support::parse_sizes;
use self::support::within_response_limit;

mod support;

impl ServicePaths {
    fn socket_path(&self) -> PathBuf { self.runtime.join("control.sock") }

    fn connect(&self) -> UnixStream {
        let socket = UnixStream::connect(self.socket_path()).expect("connect to the service");
        socket
            .set_read_timeout(Some(RESPONSE_LIMIT))
            .expect("set the socket read timeout");
        socket
    }
}

fn one_error_line(status: ExitStatus, stderr: &str) {
    assert_eq!(status.code(), Some(1), "{stderr}");
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    assert_ne!(stderr.trim(), "");
}

fn ordered_fields(object: &Value) -> Vec<&str> {
    object
        .as_object()
        .expect("the record is an object")
        .keys()
        .map(String::as_str)
        .collect()
}

fn drive_record<'a>(sizes: &'a Value, paths: &ServicePaths, depth: u8) -> &'a Value {
    assert_eq!(
        ordered_fields(sizes),
        ["version", "host", "updated_at", "roots"]
    );
    assert_eq!(sizes["version"], 2);
    let hostname =
        fs::read_to_string("/proc/sys/kernel/hostname").expect("read the kernel hostname");
    assert_eq!(sizes["host"], hostname.trim_end_matches('\n'));
    let now = SystemTime::UNIX_EPOCH.elapsed().expect("get the Unix time");
    let updated_at = sizes["updated_at"].as_u64().expect("get the update time");
    assert!((now.as_secs().saturating_sub(2)..=now.as_secs()).contains(&updated_at));
    let drive = support::single_drive(sizes, &paths.drive);
    assert_eq!(
        ordered_fields(drive),
        [
            "path",
            "depth",
            "follow",
            "state",
            "walked_at",
            "error",
            "folders",
            "folder_samples",
            "refusals",
            "attempt_id",
        ]
    );
    let mount = paths.drive.to_str().expect("get the UTF-8 drive path");
    assert_eq!(drive["depth"], depth);
    assert_eq!(drive["follow"], "index");
    assert_eq!(
        ordered_fields(&drive["folders"][mount]),
        ["bytes", "measured_at"]
    );
    assert!(drive["folders"][mount]["bytes"].is_u64(), "{drive}");
    assert!(drive["refusals"].as_array().is_some_and(Vec::is_empty));
    drive
}

#[test]
fn invalid_settings_name_the_key_for_each_command() {
    let paths = ServicePaths::new();
    let settings = paths.settings(TRACKED_DEPTH);
    let mut cases = Vec::new();
    for (key, _) in &settings {
        let mut missing = settings.to_vec();
        missing.retain(|(candidate, _)| candidate != key);
        cases.push((*key, missing));
    }

    let mut unknown = settings.to_vec();
    unknown.push(("unexpected_key", "1".to_owned()));
    cases.push(("unexpected_key", unknown));
    let mut legacy = settings.to_vec();
    legacy.push(("measure_interval_seconds", "10".to_owned()));
    cases.push(("unknown field `measure_interval_seconds`", legacy));
    for (key, value) in [
        ("roots", "[]"),
        (
            "roots",
            r#"[{path = "relative", depth = 1, follow = "measure"}]"#,
        ),
        ("settle_seconds", "0"),
        ("refresh_seconds", "0"),
    ] {
        let mut changed = settings.to_vec();
        let (_, setting) = changed
            .iter_mut()
            .find(|(candidate, _)| *candidate == key)
            .expect("find the setting");
        *setting = value.to_owned();
        cases.push((key, changed));
    }

    for (key, settings) in cases {
        paths.write_settings(&settings);
        for command in ["serve", "rewalk"] {
            let (status, stderr) = exit_output(&mut paths.command(&[command]));
            assert_eq!(status.code(), Some(1), "{command}: {stderr}");
            assert!(stderr.contains(key), "{command}: expected {key}: {stderr}");
        }
    }
}

#[test]
fn rewalk_without_a_service_exits_with_one_line() {
    let paths = ServicePaths::new();
    let (status, stderr) = exit_output(&mut paths.command(&["rewalk"]));
    one_error_line(status, &stderr);
    assert!(stderr.contains("does not run"), "{stderr}");
}

#[test]
fn rewalk_accepts_all_drives_or_a_known_mount() {
    let paths = ServicePaths::new();
    let mut service = TonnageProcess::start(&mut paths.command(&["tonnage", "serve"]));
    paths.first_sizes(&mut service);

    let (status, stderr) = exit_output(&mut paths.command(&["rewalk"]));
    assert!(status.success(), "{stderr}");
    let (status, stderr) = exit_output(
        paths
            .command(&["tonnage", "rewalk"])
            .arg("--root")
            .arg(&paths.drive),
    );
    assert!(status.success(), "{stderr}");
    let (status, stderr) = exit_output(paths.command(&["rewalk"]).args(["--root", "/unknown"]));
    one_error_line(status, &stderr);
    assert!(stderr.contains("unknown root /unknown"), "{stderr}");
}

#[test]
fn concurrent_starts_leave_one_reachable_service() {
    let paths = ServicePaths::new();
    let barrier = Barrier::new(2);
    let (mut first, mut second) = thread::scope(|scope| {
        let start = || {
            let mut command = paths.command(&["serve"]);
            barrier.wait();
            TonnageProcess::start(&mut command)
        };
        let first = scope.spawn(start);
        let second = start();
        (first.join().expect("start the other service"), second)
    });
    let (loser, status) = within_response_limit("reject one of the services", || {
        first
            .exited()
            .map(|status| (0, status))
            .or_else(|| second.exited().map(|status| (1, status)))
    });
    let (loser, winner) = if loser == 0 {
        (&mut first, &mut second)
    } else {
        (&mut second, &mut first)
    };
    let stderr = loser.stderr();
    one_error_line(status, &stderr);
    assert!(stderr.contains("another cargo-tonnage serves"), "{stderr}");

    paths.first_sizes(winner);
    let (status, stderr) = exit_output(&mut paths.command(&["rewalk"]));
    assert!(status.success(), "{stderr}");
}

#[test]
fn a_partial_line_does_not_block_the_next_request() {
    let paths = ServicePaths::new();
    let mut service = TonnageProcess::start(&mut paths.command(&["serve"]));
    paths.first_sizes(&mut service);
    let mut partial = paths.connect();
    partial.write_all(b"rewalk").expect("send a partial line");

    let mut next = paths.connect();
    next.write_all(b"rewalk\n").expect("send a complete line");
    let assert_ok = |socket| {
        let mut reply = String::new();
        BufReader::new(socket)
            .read_line(&mut reply)
            .expect("read the request reply");
        assert_eq!(reply, "ok\n");
    };
    assert_ok(next);
    partial.write_all(b"\n").expect("finish the first line");
    assert_ok(partial);
}

#[test]
fn restart_replaces_the_stale_socket_and_publishes_a_whole_file() {
    const REPLACEMENT_DEPTH: u8 = 1;

    let paths = ServicePaths::new();
    let mut service = TonnageProcess::start(&mut paths.command(&["serve"]));
    let previous = paths.first_sizes(&mut service);
    let file = paths.sizes_path();
    let mut previous_reader = File::open(&file).expect("open the old sizes file");
    drop(service);
    let refused =
        UnixStream::connect(paths.socket_path()).expect_err("the old socket has no listener");
    assert_eq!(refused.kind(), io::ErrorKind::ConnectionRefused);

    paths.write_settings(&paths.settings(REPLACEMENT_DEPTH));
    let mut replacement = TonnageProcess::start(&mut paths.command(&["serve"]));
    let next = within_response_limit("read the replacement sizes file", || {
        let bytes = fs::read(&file).expect("the path stays readable during replacement");
        let sizes = parse_sizes(&bytes);
        (sizes != previous).then_some(sizes)
    });
    drive_record(&next, &paths, REPLACEMENT_DEPTH);

    let mut old_bytes = Vec::new();
    previous_reader
        .read_to_end(&mut old_bytes)
        .expect("read the old file after replacement");
    assert_eq!(parse_sizes(&old_bytes), previous);

    let (status, stderr) = exit_output(&mut paths.command(&["rewalk"]));
    assert!(status.success(), "{stderr}");
    assert!(
        replacement.exited().is_none(),
        "the replacement still serves"
    );
}

#[test]
fn a_regular_file_at_the_socket_path_survives_a_refused_start() {
    let paths = ServicePaths::new();
    fs::create_dir(&paths.runtime).expect("create the runtime directory");
    let socket = paths.socket_path();
    let contents = b"keep this file";
    fs::write(&socket, contents).expect("write a file at the socket path");

    let (status, stderr) = exit_output(&mut paths.command(&["serve"]));
    one_error_line(status, &stderr);
    assert_eq!(fs::read(socket).expect("read the preserved file"), contents);
}

fn service_without_admin(paths: &ServicePaths) -> Command {
    const CAP_SYS_ADMIN: u64 = 1 << 21;

    let status = fs::read_to_string("/proc/self/status").expect("read process capabilities");
    let capabilities = status
        .lines()
        .find_map(|line| line.strip_prefix("CapEff:\t"))
        .expect("get effective capabilities");
    let mask = u64::from_str_radix(capabilities, 16).expect("parse effective capabilities");
    if mask & CAP_SYS_ADMIN == 0 {
        return paths.command(&["serve"]);
    }

    let mut command = Command::new("setpriv");
    command
        .args([
            "--bounding-set=-sys_admin",
            "--no-new-privs",
            "--",
            BINARY,
            "serve",
            "--config",
        ])
        .arg(paths.config_path());
    command
}

fn count_open_attempts(trace_path: &Path) -> usize {
    fs::read_to_string(trace_path)
        .expect("read the system call trace")
        .matches("open_tree(")
        .count()
}

#[test]
fn a_drive_without_admin_rights_reports_an_error_and_retries_on_rewalk() {
    let paths = ServicePaths::new();
    let mut settings = paths.settings(TRACKED_DEPTH);
    "0.02".clone_into(&mut settings[3].1);
    paths.write_settings(&settings);
    let mut command = service_without_admin(&paths);
    let trace_path = paths.directory.path().join("open-tree.trace");
    let probe = Command::new("strace")
        .args(["-D", "-o", "/dev/null", "--", "true"])
        .output();
    let trace_available = probe.as_ref().is_ok_and(|output| output.status.success());
    if trace_available {
        command = support::traced(&command, &trace_path, &["-e", "trace=open_tree"]);
    } else {
        eprintln!("Skip the retry observation. strace cannot trace a child process.");
    }
    let mut service = TonnageProcess::start(&mut command);
    let sizes = paths.first_sizes(&mut service);
    let drive = drive_record(&sizes, &paths, TRACKED_DEPTH);
    assert_eq!(drive["state"], "error", "{sizes}");
    assert_eq!(drive["attempt_id"], 1);
    assert!(drive["walked_at"].is_null(), "{drive}");
    let error = drive["error"].as_str().expect("get the open error");
    assert!(error.starts_with("cannot open the drive"), "{error}");
    assert!(
        error.contains(&io::Error::from_raw_os_error(libc::EPERM).to_string()),
        "{error}"
    );
    assert!(!error.contains(['\n', '\r']), "{error}");
    let mount = paths.drive.to_str().expect("get the UTF-8 mount path");
    assert_eq!(drive["folders"][mount]["bytes"], 0);

    for (path, mode) in [
        (paths.runtime.clone(), 0o755),
        (paths.sizes_path(), 0o644),
        (paths.socket_path(), 0o600),
    ] {
        let metadata = fs::metadata(&path).expect("read the runtime file mode");
        assert_eq!(metadata.permissions().mode() & 0o7777, mode, "{path:?}");
    }

    if trace_available {
        assert_eq!(
            count_open_attempts(&trace_path),
            1,
            "expected one failed open at startup"
        );
    }
    let (status, stderr) = exit_output(paths.command(&["rewalk"]).arg("--root").arg(&paths.drive));
    assert!(status.success(), "{stderr}");
    if trace_available {
        within_response_limit("retry the failed drive open", || {
            (count_open_attempts(&trace_path) == 2).then_some(())
        });
    }
    let retried = within_response_limit("publish the failed rewalk", || {
        let sizes = paths.read_sizes()?;
        let root = support::single_drive(&sizes, &paths.drive);
        (root["attempt_id"] == 2).then_some(sizes)
    });
    let root = support::single_drive(&retried, &paths.drive);
    assert_eq!(root["state"], "error");
    assert_eq!(root["error"], error);
}

#[test]
fn a_first_walk_reports_its_mount_and_null_history() {
    let paths = ServicePaths::new();
    if !support::can_unshare("the first walk") {
        return;
    }

    let mut command = Command::new("sh");
    command
        .args([
            "-c",
            r#"mount -t tmpfs tmpfs "$1" && exec "$2" serve --config "$3""#,
            "tonnage-test",
        ])
        .arg(&paths.drive)
        .arg(BINARY)
        .arg(paths.config_path());
    let mut service = TonnageProcess::start(&mut support::user_mount_namespace(&command));
    let sizes = paths.first_sizes(&mut service);
    let drive = drive_record(&sizes, &paths, TRACKED_DEPTH);
    if drive["state"] == "error"
        && drive["error"]
            .as_str()
            .is_some_and(support::mark_permission_error)
        && support::kernel_predates_namespace_tmpfs_marks()
    {
        eprintln!(
            "Skip the first walk. The kernel refuses the filesystem mark on namespace-owned tmpfs."
        );
        return;
    }
    assert_eq!(drive["state"], "walking", "{sizes}");
    assert_eq!(drive["attempt_id"], 1);
    assert!(drive["walked_at"].is_null(), "{drive}");
    assert!(drive["error"].is_null(), "{drive}");
}
