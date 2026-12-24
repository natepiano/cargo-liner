//! Two machines on this host. Each one has its own folder for settings, staff record and state.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::path::PathBuf;
use std::process::Child;
use std::process::ChildStdin;
use std::process::ChildStdout;
use std::process::Command;
use std::process::Output;
use std::process::Stdio;
use std::time::SystemTime;

use tempfile::TempDir;

use super::support;

/// The alias of the machine that starts the requests.
pub(crate) const HERE: &str = "laptop";
/// The alias of the machine of each staff member.
pub(crate) const THERE: &str = "server";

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

/// What the fixture `ssh` does with the output of the command that it starts.
#[derive(Clone, Copy)]
pub(crate) enum Connection {
    Works,
    /// It gives the first line and loses the reply after it.
    LosesReply,
}

/// The content and the time of the last change of each file and folder below a folder. The content
/// of a folder is empty.
pub(crate) type Tree = BTreeMap<PathBuf, (Vec<u8>, SystemTime)>;

/// A running program. The drop ends it.
pub(crate) struct Running {
    process: Child,
}

impl Running {
    pub(crate) const fn input(&mut self) -> Option<ChildStdin> { self.process.stdin.take() }

    pub(crate) const fn output(&mut self) -> Option<ChildStdout> { self.process.stdout.take() }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

pub(crate) struct Machine {
    folder: TempDir,
}

impl Machine {
    fn new(alias: &str) -> io::Result<Self> {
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
        for program in ["systemctl", "systemd-run"] {
            machine.add_program(program, "")?;
        }
        Ok(machine)
    }

    fn add_program(&self, name: &str, script: &str) -> io::Result<()> {
        let path = self.programs().join(name);
        fs::write(&path, format!("#!/bin/sh\n{script}"))?;
        fs::set_permissions(path, PermissionsExt::from_mode(0o700))
    }

    fn path(&self, name: &str) -> PathBuf { self.folder.path().join(name) }

    fn programs(&self) -> PathBuf { self.path("bin") }

    fn settings(&self) -> PathBuf { self.path("config") }

    /// The folder of the state. It does not exist before the first message.
    pub(crate) fn state(&self) -> PathBuf { self.path("state") }

    pub(crate) fn staff_file(&self) -> PathBuf { self.path("staff.json") }

    /// The file with the words of each call of the fixture `ssh`.
    fn ssh_log(&self) -> PathBuf { self.path("ssh.log") }

    fn variables(&self) -> [(&'static str, PathBuf); 4] {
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

    /// Starts the program on this machine for a caller that holds its input open.
    pub(crate) fn start(&self, words: &[&str]) -> io::Result<Running> {
        let process = Command::new(env!("CARGO_BIN_EXE_cargo-courier"))
            .args(words)
            .env_clear()
            .env("HOME", self.folder.path())
            .envs(self.variables())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(Running { process })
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

    /// Each file and folder of the state, the settings and the staff record.
    pub(crate) fn tree(&self) -> io::Result<Tree> {
        let mut tree = Tree::new();
        add_entries(self.folder.path(), &mut tree)?;
        tree.remove(&self.ssh_log());
        Ok(tree)
    }
}

pub(crate) struct TwoMachines {
    pub(crate) here:  Machine,
    pub(crate) there: Machine,
}

impl TwoMachines {
    /// Both machines have the index of their staff record.
    pub(crate) fn new(connection: Connection) -> io::Result<Self> {
        let machines = Self::without_index(connection)?;
        for machine in [&machines.here, &machines.there] {
            let output = machine.run(&["staff-index", "build"], b"")?;
            assert!(output.status.success(), "{output:?}");
        }
        Ok(machines)
    }

    pub(crate) fn without_index(connection: Connection) -> io::Result<Self> {
        let machines = Self {
            here:  Machine::new(HERE)?,
            there: Machine::new(THERE)?,
        };
        machines
            .here
            .add_program("ssh", &ssh(&machines, connection))?;
        Ok(machines)
    }

    /// The words of each call of the fixture `ssh`.
    pub(crate) fn ssh_calls(&self) -> io::Result<String> {
        match fs::read_to_string(self.here.ssh_log()) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
            calls => calls,
        }
    }
}

/// A temporary folder in memory, where the system has one. A change of a folder on the disk waits
/// while another program flushes that disk.
fn folder() -> io::Result<TempDir> { TempDir::new_in("/dev/shm").or_else(|_| TempDir::new()) }

/// The script writes its words to a file and starts the command after `--` on the other machine.
fn ssh(machines: &TwoMachines, connection: Connection) -> String {
    let log = machines.here.ssh_log();
    let variables: Vec<_> = machines
        .there
        .variables()
        .iter()
        .map(|(name, path)| format!("export {name}='{}'\n", path.display()))
        .collect();
    let variables = variables.concat();
    let start = match connection {
        Connection::Works => "exec \"$@\"\n",
        Connection::LosesReply => {
            "\"$@\" | {\n\
             IFS= read -r line; printf '%s\\n' \"$line\"\n\
             while IFS= read -r line; do :; done\n\
             }\nexit 255\n"
        },
    };
    format!(
        "printf '%s\\n' \"$*\" >> '{}'\n\
         while [ \"$1\" != -- ]; do shift; done\nshift\n{variables}{start}",
        log.display()
    )
}

fn add_entries(folder: &Path, tree: &mut Tree) -> io::Result<()> {
    for entry in fs::read_dir(folder)? {
        let path = entry?.path();
        let metadata = path.symlink_metadata()?;
        let content = if metadata.is_dir() {
            add_entries(&path, tree)?;
            Vec::new()
        } else if metadata.is_file() {
            fs::read(&path)?
        } else {
            continue;
        };
        tree.insert(path, (content, metadata.modified()?));
    }
    Ok(())
}
