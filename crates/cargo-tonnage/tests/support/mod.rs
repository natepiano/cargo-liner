//! Shares the cargo-tonnage process fixture and runtime paths.

use std::fs;
use std::fs::File;
use std::io;
use std::io::Read;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;
use std::process::Child;
use std::process::Command;
use std::process::ExitStatus;
use std::process::Stdio;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use serde_json::Value;
use tempfile::TempDir;

pub(super) const BINARY: &str = env!("CARGO_BIN_EXE_cargo-tonnage");
pub(super) const KEEP_BYTES: u64 = 1;
pub(super) const RESPONSE_LIMIT: Duration = Duration::from_millis(800);
const RETRY_INTERVAL: Duration = Duration::from_millis(2);

pub(super) struct ServicePaths {
    pub(super) directory: TempDir,
    pub(super) drive:     PathBuf,
    pub(super) runtime:   PathBuf,
}

impl ServicePaths {
    pub(super) fn new() -> Self {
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

    pub(super) fn settings(&self, keep_bytes: u64) -> [(&'static str, String); 5] {
        let quote_path = |path: &Path| serde_json::to_string(path).expect("quote a UTF-8 path");
        [
            ("drives", format!("[{}]", quote_path(&self.drive))),
            ("keep_bytes", keep_bytes.to_string()),
            // Use the publication times from the README configuration sample.
            ("settle_seconds", "2".to_owned()),
            ("refresh_seconds", "60".to_owned()),
            ("runtime_directory", quote_path(&self.runtime)),
        ]
    }

    pub(super) fn config_path(&self) -> PathBuf { self.directory.path().join("tonnage.toml") }

    pub(super) fn sizes_path(&self) -> PathBuf { self.runtime.join("sizes.json") }

    pub(super) fn write_settings(&self, settings: &[(&str, String)]) {
        let mut config = File::create(self.config_path()).expect("create the settings file");
        for (key, value) in settings {
            writeln!(config, "{key} = {value}").expect("write a setting");
        }
    }

    pub(super) fn command(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(BINARY);
        command
            .args(arguments)
            .arg("--config")
            .arg(self.config_path());
        command
    }

    pub(super) fn first_sizes(&self, service: &mut TonnageProcess) -> Value {
        within_response_limit("publish the first sizes file", || {
            assert!(
                service.exited().is_none(),
                "service exited: {}",
                service.stderr()
            );
            self.read_sizes()
        })
    }

    pub(super) fn read_sizes(&self) -> Option<Value> {
        match fs::read(self.sizes_path()) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            bytes => Some(parse_sizes(&bytes.expect("read the sizes file"))),
        }
    }
}

/// Kills and reaps the subprocess when the test ends.
pub(super) struct TonnageProcess(Child);

impl TonnageProcess {
    pub(super) fn start(command: &mut Command) -> Self {
        Self(
            command
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .expect("start the subprocess"),
        )
    }

    pub(super) fn exited(&mut self) -> Option<ExitStatus> {
        self.0.try_wait().expect("check the subprocess")
    }

    pub(super) fn stderr(&mut self) -> String {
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

pub(super) fn within_response_limit<T>(
    operation: &str,
    mut observe: impl FnMut() -> Option<T>,
) -> T {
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

pub(super) fn exit_output(command: &mut Command) -> (ExitStatus, String) {
    let mut process = TonnageProcess::start(command);
    let status = within_response_limit("exit", || process.exited());
    (status, process.stderr())
}

pub(super) fn parse_sizes(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).expect("the sizes file contains a complete JSON document")
}

pub(super) fn single_drive<'a>(report: &'a Value, root: &Path) -> &'a Value {
    let drives = report["drives"].as_array().expect("get the drive list");
    assert_eq!(drives.len(), 1, "{report}");
    let drive = &drives[0];
    assert_eq!(
        drive["mount"],
        root.to_str().expect("get the UTF-8 drive path")
    );
    drive
}

pub(super) fn user_mount_namespace(command: &Command) -> Command {
    let mut namespace = Command::new("unshare");
    namespace
        .args(["-Urm", "--"])
        .arg(command.get_program())
        .args(command.get_args());
    namespace
}

pub(super) fn can_unshare(test: &str) -> bool {
    let probe = user_mount_namespace(&Command::new("true")).output();
    if probe.as_ref().is_ok_and(|output| output.status.success()) {
        return true;
    }
    let reason = match probe {
        Ok(output) => String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        Err(error) => error.to_string(),
    };
    eprintln!("Skip {test}. unshare -Urm failed. {reason}");
    false
}

pub(super) fn traced(command: &Command, trace_path: &Path, options: &[&str]) -> Command {
    let mut trace = Command::new("strace");
    trace
        .args(["-D", "-f", "-o"])
        .arg(trace_path)
        .args(options)
        .arg("--")
        .arg(command.get_program())
        .args(command.get_args());
    trace
}

pub(super) fn mark_permission_error(error: &str) -> bool {
    error.starts_with("cannot mark the filesystem with fanotify:")
        && error.contains(&io::Error::from_raw_os_error(libc::EPERM).to_string())
}

pub(super) fn kernel_predates_namespace_tmpfs_marks() -> bool {
    let system = rustix::system::uname();
    let release = system.release().to_string_lossy();
    let mut components = release.split(['.', '-']);
    let major = components.next().and_then(|part| part.parse::<u32>().ok());
    let minor = components.next().and_then(|part| part.parse::<u32>().ok());
    matches!((major, minor), (Some(major), Some(minor)) if (major, minor) < (6, 16))
}
