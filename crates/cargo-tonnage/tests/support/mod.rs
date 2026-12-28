//! Shares the cargo-tonnage process fixture and runtime paths.

mod namespace;
mod wrapped_command;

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

use serde_json::Value;
use tempfile::TempDir;

pub(super) use self::namespace::in_namespace;
pub(super) use self::wrapped_command::wrap;
use crate::fixture;

pub(super) const BINARY: &str = env!("CARGO_BIN_EXE_cargo-tonnage");
pub(super) const TRACKED_DEPTH: u8 = 2;

pub(super) struct ServicePaths {
    pub(super) directory: TempDir,
    pub(super) drive:     PathBuf,
    runtime_parent:       File,
}

impl ServicePaths {
    pub(super) fn new() -> Self {
        let directory = tempfile::tempdir().expect("create the test directory");
        let drive = directory.path().join("drive folder");
        let runtime_parent = File::open(directory.path()).expect("open the test folder");
        fs::create_dir(&drive).expect("create the drive folder");
        let paths = Self {
            directory,
            drive,
            runtime_parent,
        };
        paths.write_settings(&paths.settings(TRACKED_DEPTH));
        paths
    }

    pub(super) fn settings(&self, depth: u8) -> [(&'static str, String); 6] {
        let quote_path = |path: &Path| serde_json::to_string(path).expect("quote a UTF-8 path");
        [
            (
                "roots",
                format!(
                    r#"[{{path = {}, depth = {depth}, follow = "index"}}]"#,
                    quote_path(&self.drive)
                ),
            ),
            ("measure.interval_seconds", "10".to_owned()),
            ("measure.processor_share", "0.05".to_owned()),
            // Use the publication times from the README configuration sample.
            ("settle_seconds", "2".to_owned()),
            ("refresh_seconds", "60".to_owned()),
            // Each child uses the test folder as its working folder.
            (
                "runtime_directory",
                quote_path(Path::new("/proc/self/cwd/run")),
            ),
        ]
    }

    pub(super) fn config_path(&self) -> PathBuf { self.directory.path().join("tonnage.toml") }

    pub(super) fn runtime(&self) -> PathBuf { fixture::runtime_path(&self.runtime_parent) }

    pub(super) fn sizes_path(&self) -> PathBuf { self.runtime().join("sizes.json") }

    pub(super) fn write_settings(&self, settings: &[(&str, String)]) {
        let mut config = File::create(self.config_path()).expect("create the settings file");
        for (key, value) in settings {
            writeln!(config, "{key} = {value}").expect("write a setting");
        }
    }

    pub(super) fn command(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(BINARY);
        command
            .current_dir(self.directory.path())
            .args(arguments)
            .arg("--config")
            .arg(self.config_path());
        command
    }

    pub(super) fn first_sizes(&self, service: &mut TonnageProcess) -> Value {
        self.wait_for_progress(service, "publish the first sizes file", || {
            self.read_sizes()
        })
    }

    pub(super) fn wait_for_progress<T>(
        &self,
        service: &mut TonnageProcess,
        operation: &str,
        mut observe: impl FnMut() -> Option<T>,
    ) -> T {
        wait_for_progress(
            operation,
            || self.read_sizes(),
            || {
                service.check_running(operation);
                observe()
            },
        )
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

    pub(super) fn check_running(&mut self, operation: &str) {
        let status = self.exited();
        assert!(
            status.is_none(),
            "service exited with {status:?} while waiting to {operation}: {}",
            self.stderr()
        );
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

pub(super) fn wait_for_progress<T>(
    operation: &str,
    last_report: impl Fn() -> Option<Value>,
    mut observe: impl FnMut() -> Option<T>,
) -> T {
    fixture::progress(operation, last_report, |retry| {
        let result = observe();
        if result.is_none() {
            thread::sleep(retry);
        }
        result
    })
}

pub(super) fn exit_output(command: &mut Command) -> (ExitStatus, String) {
    let mut process = TonnageProcess::start(command);
    let status = wait_for_progress("exit", || None, || process.exited());
    (status, process.stderr())
}

pub(super) fn parse_sizes(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).expect("the sizes file contains a complete JSON document")
}

pub(super) fn single_drive<'a>(report: &'a Value, root: &Path) -> &'a Value {
    let drives = report["roots"].as_array().expect("get the drive list");
    assert_eq!(drives.len(), 1, "{report}");
    let drive = &drives[0];
    assert_eq!(
        drive["path"],
        root.to_str().expect("get the UTF-8 drive path")
    );
    drive
}

pub(super) fn traced(command: &Command, trace_path: &Path, options: &[&str]) -> Command {
    let mut trace = Command::new("strace");
    trace
        .args(["-D", "-f", "-o"])
        .arg(trace_path)
        .args(options)
        .arg("--");
    wrap(trace, command)
}
