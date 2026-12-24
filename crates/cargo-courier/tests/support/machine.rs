//! One machine on this host. It has its own folder for settings, staff record, programs and state.

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::path::PathBuf;
use std::process::Output;

use tempfile::TempDir;

use super::support;

/// The alias of the machine that starts the requests.
pub(crate) const HERE: &str = "laptop";
/// The alias of the machine of each staff member.
pub(crate) const THERE: &str = "server";

pub(crate) const SYSTEMCTL: &str = "systemctl";
pub(crate) const SYSTEMD_RUN: &str = "systemd-run";

/// The staff record that both machines have. Two members have the name twin.
const RECORD: &str = r#"{ "schema": 2, "rows": [
    { "id": "s00000000001", "kind": "unit", "name": "builder",
      "current_session": "00000000-0000-4000-8000-000000000001", "home": "/home/a/.claude",
      "worktree": { "machine": "server", "path": "/w" }, "duties": [] },
    { "id": "s00000000002", "kind": "session", "name": "twin",
      "current_session": "00000000-0000-4000-8000-000000000002", "home": "/home/a/.claude",
      "worktree": { "machine": "server", "path": "/w" }, "duties": [] },
    { "id": "s00000000003", "kind": "session", "name": "twin",
      "current_session": "00000000-0000-4000-8000-000000000003", "home": "/home/a/.claude",
      "worktree": { "machine": "server", "path": "/w" }, "duties": [] }
] }"#;

pub(crate) struct Machine {
    folder: TempDir,
}

impl Machine {
    pub(crate) fn new(alias: &str) -> io::Result<Self> {
        let machine = Self { folder: folder()? };
        let host = rustix::system::uname()
            .nodename()
            .to_string_lossy()
            .into_owned();
        let hosts = |name| {
            if name == alias {
                host.as_str()
            } else {
                "other"
            }
        };
        fs::create_dir(machine.settings())?;
        fs::write(
            machine.settings().join("machines.conf"),
            format!(
                "aliases={HERE} {THERE}\n\
                 {HERE}.platform=linux\n{HERE}.hosts={}\n\
                 {THERE}.platform=linux\n{THERE}.hosts={}\n",
                hosts(HERE),
                hosts(THERE)
            ),
        )?;
        fs::write(
            machine.settings().join("send.conf"),
            format!("courier.timer.machine={alias}\n"),
        )?;
        fs::write(machine.staff_file(), RECORD)?;
        fs::create_dir(machine.programs())?;
        symlink(
            env!("CARGO_BIN_EXE_cargo-courier"),
            machine.programs().join("cargo-courier"),
        )?;
        for program in [SYSTEMCTL, SYSTEMD_RUN] {
            machine.add_program(program, "")?;
        }
        Ok(machine)
    }

    fn add_program(&self, name: &str, script: &str) -> io::Result<()> {
        let path = self.programs().join(name);
        fs::write(&path, format!("#!/bin/sh\n{script}"))?;
        fs::set_permissions(path, PermissionsExt::from_mode(0o700))
    }

    /// Puts a program in the place of `name` that records its words and then runs `script`.
    pub(crate) fn add_recorder(&self, name: &str, script: &str) -> io::Result<()> {
        let log = self.log(name);
        self.add_program(
            name,
            &format!("printf '%s\\n' \"$*\" >> '{}'\n{script}", log.display()),
        )
    }

    /// The file with the words of each call of the recorder `name`.
    pub(crate) fn log(&self, name: &str) -> PathBuf { self.path(&format!("{name}.log")) }

    /// The words of each call of the recorder `name`, with one line for each call.
    pub(crate) fn calls(&self, name: &str) -> io::Result<String> {
        match fs::read_to_string(self.log(name)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
            calls => calls,
        }
    }

    /// The folder with each file of the machine.
    pub(crate) fn root(&self) -> &Path { self.folder.path() }

    fn path(&self, name: &str) -> PathBuf { self.root().join(name) }

    fn programs(&self) -> PathBuf { self.path("bin") }

    fn settings(&self) -> PathBuf { self.path("config") }

    /// The folder of the state. It does not exist before the first message.
    pub(crate) fn state(&self) -> PathBuf { self.path("state") }

    pub(crate) fn staff_file(&self) -> PathBuf { self.path("staff.json") }

    pub(crate) fn variables(&self) -> [(&'static str, PathBuf); 4] {
        [
            ("PATH", self.programs()),
            ("CONF_DIR", self.settings()),
            ("STAFF_FILE", self.staff_file()),
            ("XDG_STATE_HOME", self.state()),
        ]
    }

    /// Runs the program on this machine to its end.
    pub(crate) fn run(&self, words: &[&str], input: &[u8]) -> io::Result<Output> {
        let variables = self.variables();
        support::courier_with(
            words,
            input,
            &variables
                .each_ref()
                .map(|(name, path)| (*name, path.as_path())),
        )
    }

    /// The folder of the mailbox `name`.
    pub(crate) fn mailbox(&self, name: &str) -> PathBuf {
        self.state().join("cargo-courier/mailboxes").join(name)
    }

    /// The names of the message files in the mailbox `mailbox`.
    pub(crate) fn pending(&self, mailbox: &str) -> io::Result<Vec<PathBuf>> {
        match fs::read_dir(self.mailbox(mailbox).join("pending")) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            entries => entries?.map(|entry| Ok(entry?.path())).collect(),
        }
    }
}

/// A temporary folder in memory, where the system has one. A change of a folder on the disk waits
/// while another program flushes that disk.
fn folder() -> io::Result<TempDir> {
    if cfg!(target_os = "linux") {
        TempDir::new_in("/dev/shm")
    } else {
        TempDir::new()
    }
}
