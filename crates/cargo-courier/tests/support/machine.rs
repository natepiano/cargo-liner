//! One machine on this host. It has its own folder for settings, staff record, programs and state.

use std::fs;
use std::fs::File;
use std::io;
use std::io::Seek;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Output;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

#[cfg(all(debug_assertions, not(test)))]
use super::testing;

/// The mailbox of builder.
pub(crate) const BUILDER: &str = "staff-s00000000001";
/// The alias of the machine that starts the requests.
pub(crate) const HERE: &str = "laptop";
/// The alias of the machine of each staff member.
pub(crate) const THERE: &str = "server";

pub(crate) const SYSTEMCTL: &str = "systemctl";
pub(crate) const SYSTEMD_RUN: &str = "systemd-run";

/// The word of the first start of a program. The program then does nothing.
const FIRST_START: &str = "--first-start";
/// The answer of the fixture `systemctl` to a question about a unit. It knows each unit, but no
/// repair wake.
const KNOWS_EACH_WAKE: &str = "\
case \"$*\" in *' show '*)
for word; do case \"$word\" in *.service|*.timer)
state=loaded
case \"$word\" in *-repair-wake-*) state=not-found;; esac
echo \"Id=$word\"; echo LoadState=$state; echo;;
esac; done
exit 0;; esac
";

/// Both machines use this staff record. Only planner, courier and reader have the
/// new mailbox, because notices go to them.
/// Two members have the name twin. Courier delivers Claude mail.
/// Only builder, planner and sleeper have a quiet period. Sleeper is paused.
const RECORD: &str = r#"{ "schema": 2, "rows": [
    { "id": "s00000000001", "kind": "unit", "name": "builder",
      "current_session": "00000000-0000-4000-8000-000000000001", "home": "/home/a/.claude",
      "worktree": { "machine": "server", "path": "/w" }, "duties": [] },
    { "id": "s00000000002", "kind": "session", "name": "twin",
      "current_session": "00000000-0000-4000-8000-000000000002", "home": "/home/a/.claude",
      "worktree": { "machine": "server", "path": "/w" }, "duties": [] },
    { "id": "s00000000003", "kind": "session", "name": "twin",
      "current_session": "00000000-0000-4000-8000-000000000003", "home": "/home/a/.claude",
      "worktree": { "machine": "server", "path": "/w" }, "duties": [] },
    { "id": "s00000000004", "kind": "producer", "name": "planner",
      "mailbox": "cargo-courier",
      "current_session": "00000000-0000-4000-8000-000000000004", "home": "/home/a/.claude",
      "worktree": { "machine": "server", "path": "/w" }, "duties": [] },
    { "id": "s00000000005", "kind": "worker", "name": "helper",
      "current_session": "00000000-0000-4000-8000-000000000005", "home": "/home/a/.claude",
      "worktree": { "machine": "server", "path": "/w" }, "duties": [] },
    { "id": "s00000000006", "kind": "session", "name": "courier",
      "mailbox": "cargo-courier",
      "current_session": "00000000-0000-4000-8000-000000000006", "home": "/home/a/.claude",
      "worktree": { "machine": "server", "path": "/w" }, "duties": ["claude-delivery"],
      "delivery_generation": 1 },
    { "id": "s00000000007", "kind": "session", "name": "reader",
      "mailbox": "cargo-courier",
      "current_session": "00000000-0000-4000-8000-000000000007", "home": "/home/a/.claude",
      "worktree": { "machine": "server", "path": "/w" }, "duties": [] },
    { "id": "s00000000008", "kind": "unit", "name": "sleeper",
      "current_session": "00000000-0000-4000-8000-000000000008", "home": "/home/a/.claude",
      "worktree": { "machine": "server", "path": "/w" }, "duties": [],
      "paused": { "since": "" } }
] }"#;

/// The number of input files that `Machine::run` made. It gives each file its own name, because
/// several threads can run a program at one time.
static INPUT_FILES: AtomicUsize = AtomicUsize::new(0);

/// The two empty folders of a machine. The caller makes them and removes them.
pub(crate) struct Folders {
    /// The folder with each file of the machine.
    pub(crate) root:    PathBuf,
    /// The folder of the sockets. Its path leaves room for the path of a socket.
    pub(crate) runtime: PathBuf,
}

pub(crate) struct Machine {
    program: PathBuf,
    folders: Folders,
}

#[cfg(any(test, not(debug_assertions)))]
const fn testing() -> bool { cfg!(test) }

impl Machine {
    /// The machine with the alias `alias`, which runs the executable `program`.
    pub(crate) fn new(alias: &str, program: &Path, folders: Folders) -> io::Result<Self> {
        let machine = Self {
            program: program.to_owned(),
            folders,
        };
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
        // A test can wait for the disk after it writes the time of a request.
        let skew = if testing() {
            "courier.clock.skew_seconds=1000000\n"
        } else {
            ""
        };
        fs::write(
            machine.settings().join("send.conf"),
            format!("courier.timer.machine={alias}\n{skew}"),
        )?;
        fs::write(
            machine.settings().join("waits.conf"),
            "size.short.seconds=30\nsize.fast.seconds=8\n",
        )?;
        fs::write(machine.staff_file(), RECORD)?;
        fs::create_dir(machine.programs())?;
        symlink(program, machine.programs().join("cargo-courier"))?;
        for program in [SYSTEMCTL, SYSTEMD_RUN] {
            machine.add_program(program, &answers(program, ""))?;
        }
        Ok(machine)
    }

    pub(super) fn add_program(&self, name: &str, script: &str) -> io::Result<()> {
        let path = self.programs().join(name);
        let script = format!("#!/bin/sh\nif [ \"$1\" = {FIRST_START} ]; then exit; fi\n{script}");
        fs::write(&path, script)?;
        fs::set_permissions(&path, PermissionsExt::from_mode(0o700))?;
        if cfg!(target_os = "macos") {
            // macOS checks a new program at its first start. With many tests, the check can take
            // longer than the time that a command gives the program.
            let status = Command::new(path).arg(FIRST_START).status()?;
            if !status.success() {
                return Err(io::Error::other(format!(
                    "the first start of {name} failed: {status}"
                )));
            }
        }
        Ok(())
    }

    /// The folder with each file of the machine.
    pub(crate) fn root(&self) -> &Path { &self.folders.root }

    fn path(&self, name: &str) -> PathBuf { self.root().join(name) }

    fn programs(&self) -> PathBuf { self.path("bin") }

    /// The folder of the sockets, outside the folder of the state.
    pub(crate) fn runtime(&self) -> &Path { &self.folders.runtime }

    /// The folder of the settings files.
    pub(crate) fn settings(&self) -> PathBuf { self.path("config") }

    /// The folder of the state. It does not exist before the first message.
    pub(crate) fn state(&self) -> PathBuf { self.path("state") }

    pub(crate) fn staff_file(&self) -> PathBuf { self.path("staff.json") }

    pub(crate) fn variables(&self) -> Vec<(&'static str, PathBuf)> {
        let mut variables = Vec::with_capacity(7);
        #[cfg(debug_assertions)]
        if testing() {
            variables.push(("COURIER_TEST_CLOCK", PathBuf::from("still-no-flush")));
        }
        variables.extend([
            ("HOME", self.root().to_owned()),
            ("PATH", self.programs()),
            ("CONF_DIR", self.settings()),
            ("STAFF_FILE", self.staff_file()),
            ("XDG_RUNTIME_DIR", self.runtime().to_owned()),
            ("XDG_STATE_HOME", self.state()),
        ]);
        variables
    }

    /// The program with `words` on this machine, before its start.
    pub(crate) fn command(&self, words: &[&str]) -> Command {
        self.command_through(&self.program, words)
    }

    /// The same through the executable `program`.
    pub(crate) fn command_through(&self, program: &Path, words: &[&str]) -> Command {
        let mut command = Command::new(program);
        command
            .args(words)
            .current_dir(self.root())
            .env_clear()
            .envs(self.variables());
        #[cfg(debug_assertions)]
        if testing() && words.first() == Some(&"measure") {
            command.env("COURIER_TEST_CLOCK", "measure");
        }
        command
    }

    /// Runs the program on this machine to its end.
    pub(crate) fn run(&self, words: &[&str], input: &[u8]) -> io::Result<Output> {
        // The file loses its name at once, so the folders of the machine do not change.
        let number = INPUT_FILES.fetch_add(1, Ordering::Relaxed);
        let path = self.runtime().join(format!("input-{number}"));
        let mut file = File::create_new(&path)?;
        fs::remove_file(path)?;
        file.write_all(input)?;
        file.rewind()?;
        self.command(words).stdin(file).output()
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

/// The lines of the program `name` that runs `script`.
pub(super) fn answers(name: &str, script: &str) -> String {
    let answer = if name == SYSTEMCTL {
        KNOWS_EACH_WAKE
    } else {
        ""
    };
    format!("{answer}{script}")
}
