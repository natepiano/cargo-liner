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
use std::process::Child;
use std::process::Command;
use std::process::ExitStatus;
use std::process::Stdio;
use std::sync::Barrier;
use std::thread;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;

use serde_json::Value;
use tempfile::TempDir;

const BINARY: &str = env!("CARGO_BIN_EXE_cargo-tonnage");
const KEEP_BYTES: u64 = 1;
const RESPONSE_LIMIT: Duration = Duration::from_millis(800);
const RETRY_INTERVAL: Duration = Duration::from_millis(2);

struct ServicePaths {
    directory: TempDir,
    drive:     PathBuf,
    runtime:   PathBuf,
}

impl ServicePaths {
    fn new() -> Self {
        let directory = tempfile::tempdir().expect("create the test directory");
        let drive = directory.path().join("drive folder");
        let runtime = directory.path().join("run");
        fs::create_dir(&drive).expect("create the drive folder");
        let paths = Self {
            directory,
            drive,
            runtime,
        };
        paths.write_settings(&paths.settings(KEEP_BYTES));
        paths
    }

    fn settings(&self, keep_bytes: u64) -> [(&'static str, String); 5] {
        let quote_path = |path: &Path| serde_json::to_string(path).expect("quote a UTF-8 path");
        [
            ("drives", format!("[{}]", quote_path(&self.drive))),
            ("keep_bytes", keep_bytes.to_string()),
            ("settle_seconds", "1".to_owned()),
            ("refresh_seconds", "60".to_owned()),
            ("runtime_directory", quote_path(&self.runtime)),
        ]
    }

    fn config_path(&self) -> PathBuf { self.directory.path().join("tonnage.toml") }

    fn socket_path(&self) -> PathBuf { self.runtime.join("control.sock") }

    fn sizes_path(&self) -> PathBuf { self.runtime.join("sizes.json") }

    fn write_settings(&self, settings: &[(&str, String)]) {
        let mut config = File::create(self.config_path()).expect("create the settings file");
        for (key, value) in settings {
            writeln!(config, "{key} = {value}").expect("write a setting");
        }
    }

    fn command(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(BINARY);
        command
            .args(arguments)
            .arg("--config")
            .arg(self.config_path());
        command
    }

    fn first_sizes(&self, service: &mut TonnageProcess) -> Value {
        within_response_limit("publish the first sizes file", || {
            assert!(
                service.exited().is_none(),
                "service exited: {}",
                service.stderr()
            );
            match fs::read(self.sizes_path()) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                bytes => Some(parse_sizes(&bytes.expect("read the sizes file"))),
            }
        })
    }

    fn connect(&self) -> UnixStream {
        let socket = UnixStream::connect(self.socket_path()).expect("connect to the service");
        socket
            .set_read_timeout(Some(RESPONSE_LIMIT))
            .expect("set the socket read timeout");
        socket
    }
}

/// Kills and reaps the subprocess when the test ends.
struct TonnageProcess(Child);

impl TonnageProcess {
    fn start(command: &mut Command) -> Self {
        Self(
            command
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .expect("start the subprocess"),
        )
    }

    fn exited(&mut self) -> Option<ExitStatus> { self.0.try_wait().expect("check the subprocess") }

    fn stderr(&mut self) -> String {
        let mut text = String::new();
        self.0
            .stderr
            .take()
            .expect("take the subprocess stderr")
            .read_to_string(&mut text)
            .expect("read the subprocess stderr");
        text
    }
}

impl Drop for TonnageProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn within_response_limit<T>(operation: &str, mut observe: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(result) = observe() {
            return result;
        }
        assert!(
            start.elapsed() < RESPONSE_LIMIT,
            "timed out waiting to {operation}"
        );
        thread::sleep(RETRY_INTERVAL);
    }
}

fn exit_output(command: &mut Command) -> (ExitStatus, String) {
    let mut process = TonnageProcess::start(command);
    let status = within_response_limit("exit", || process.exited());
    (status, process.stderr())
}

fn one_error_line(status: ExitStatus, stderr: &str) {
    assert_eq!(status.code(), Some(1), "{stderr}");
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    assert_ne!(stderr.trim(), "");
}

fn parse_sizes(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).expect("the sizes file contains a complete JSON document")
}

fn ordered_fields(object: &Value) -> Vec<&str> {
    object
        .as_object()
        .expect("the record is an object")
        .keys()
        .map(String::as_str)
        .collect()
}

fn drive_record<'a>(sizes: &'a Value, paths: &ServicePaths, keep_bytes: u64) -> &'a Value {
    assert_eq!(
        ordered_fields(sizes),
        ["version", "host", "updated_at", "keep_bytes", "drives"]
    );
    assert_eq!(sizes["version"], 1);
    let hostname =
        fs::read_to_string("/proc/sys/kernel/hostname").expect("read the kernel hostname");
    assert_eq!(sizes["host"], hostname.trim_end_matches('\n'));
    let now = SystemTime::UNIX_EPOCH.elapsed().expect("get the Unix time");
    let updated_at = sizes["updated_at"].as_u64().expect("get the update time");
    assert!((now.as_secs().saturating_sub(2)..=now.as_secs()).contains(&updated_at));
    assert_eq!(sizes["keep_bytes"], keep_bytes);
    let drives = sizes["drives"].as_array().expect("get the drive list");
    assert_eq!(drives.len(), 1);

    let drive = &drives[0];
    assert_eq!(
        ordered_fields(drive),
        ["mount", "state", "walked_at", "error", "folders"]
    );
    let mount = paths.drive.to_str().expect("get the UTF-8 drive path");
    assert_eq!(drive["mount"], mount);
    assert!(drive["folders"][mount].is_u64(), "{drive}");
    drive
}

#[test]
fn invalid_settings_name_the_key_for_each_command() {
    let paths = ServicePaths::new();
    let settings = paths.settings(KEEP_BYTES);
    let mut cases = Vec::new();
    for (key, _) in &settings {
        let mut missing = settings.to_vec();
        missing.retain(|(candidate, _)| candidate != key);
        cases.push((*key, missing));
    }

    let mut unknown = settings.to_vec();
    unknown.push(("unexpected_key", "1".to_owned()));
    cases.push(("unexpected_key", unknown));
    for (key, value) in [
        ("drives", "[]"),
        ("drives", r#"["relative"]"#),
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
            .arg("--drive")
            .arg(&paths.drive),
    );
    assert!(status.success(), "{stderr}");
    let (status, stderr) = exit_output(paths.command(&["rewalk"]).args(["--drive", "/unknown"]));
    one_error_line(status, &stderr);
    assert!(stderr.contains("unknown drive /unknown"), "{stderr}");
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
    const REPLACEMENT_KEEP_BYTES: u64 = 2;

    let paths = ServicePaths::new();
    let mut service = TonnageProcess::start(&mut paths.command(&["serve"]));
    let previous = paths.first_sizes(&mut service);
    let file = paths.sizes_path();
    let mut previous_reader = File::open(&file).expect("open the old sizes file");
    drop(service);
    let refused =
        UnixStream::connect(paths.socket_path()).expect_err("the old socket has no listener");
    assert_eq!(refused.kind(), io::ErrorKind::ConnectionRefused);

    paths.write_settings(&paths.settings(REPLACEMENT_KEEP_BYTES));
    let mut replacement = TonnageProcess::start(&mut paths.command(&["serve"]));
    let next = within_response_limit("read the replacement sizes file", || {
        let bytes = fs::read(&file).expect("the path stays readable during replacement");
        let sizes = parse_sizes(&bytes);
        (sizes != previous).then_some(sizes)
    });
    drive_record(&next, &paths, REPLACEMENT_KEEP_BYTES);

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

/// Trace a failed open because the second failure can leave the JSON unchanged.
fn trace_opens(command: &Command, trace_path: &Path) -> Command {
    let mut traced = Command::new("strace");
    traced
        .args(["-D", "-f", "-e", "trace=open_tree", "-o"])
        .arg(trace_path)
        .arg("--")
        .arg(command.get_program())
        .args(command.get_args());
    traced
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
    let mut command = service_without_admin(&paths);
    let trace_path = paths.directory.path().join("open-tree.trace");
    let probe = Command::new("strace")
        .args(["-D", "-o", "/dev/null", "--", "true"])
        .output();
    let trace_available = probe.as_ref().is_ok_and(|output| output.status.success());
    if trace_available {
        command = trace_opens(&command, &trace_path);
    } else {
        eprintln!("Skip the retry observation. strace cannot trace a child process.");
    }
    let mut service = TonnageProcess::start(&mut command);
    let sizes = paths.first_sizes(&mut service);
    let drive = drive_record(&sizes, &paths, KEEP_BYTES);
    assert_eq!(drive["state"], "error", "{sizes}");
    assert!(drive["walked_at"].is_null(), "{drive}");
    let error = drive["error"].as_str().expect("get the open error");
    assert!(error.starts_with("cannot open the drive"), "{error}");
    assert!(
        error.contains(&io::Error::from_raw_os_error(libc::EPERM).to_string()),
        "{error}"
    );
    assert!(!error.contains(['\n', '\r']), "{error}");
    let mount = paths.drive.to_str().expect("get the UTF-8 mount path");
    assert_eq!(drive["folders"][mount], 0);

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
    let (status, stderr) = exit_output(paths.command(&["rewalk"]).arg("--drive").arg(&paths.drive));
    assert!(status.success(), "{stderr}");
    if trace_available {
        within_response_limit("retry the failed drive open", || {
            (count_open_attempts(&trace_path) == 2).then_some(())
        });
    }
}

#[test]
fn a_first_walk_reports_its_mount_and_null_history() {
    let paths = ServicePaths::new();
    let probe = Command::new("unshare")
        .args(["-Urm", "--", "true"])
        .output();
    if !probe.as_ref().is_ok_and(|output| output.status.success()) {
        let reason = match probe {
            Ok(output) => String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            Err(error) => error.to_string(),
        };
        eprintln!("Skip the first walk. unshare -Urm failed. {reason}");
        return;
    }

    let mut command = Command::new("unshare");
    command
        .args([
            "-Urm",
            "--",
            "sh",
            "-c",
            r#"mount -t tmpfs tmpfs "$1" && exec "$2" serve --config "$3""#,
            "tonnage-test",
        ])
        .arg(&paths.drive)
        .arg(BINARY)
        .arg(paths.config_path());
    let mut service = TonnageProcess::start(&mut command);
    let sizes = paths.first_sizes(&mut service);
    let drive = drive_record(&sizes, &paths, KEEP_BYTES);
    assert_eq!(drive["state"], "walking", "{sizes}");
    assert!(drive["walked_at"].is_null(), "{drive}");
    assert!(drive["error"].is_null(), "{drive}");
}
