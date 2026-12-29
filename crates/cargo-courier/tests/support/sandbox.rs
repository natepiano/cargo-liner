//! A machine whose program can write only in its own folders. `bwrap` makes each other folder
//! read-only.
//!
//! An outside folder beside the state is also writable. Links in the state lead to it, so a change
//! behind a link occurs there and is visible.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::fs::OpenOptions;
use std::io;
use std::io::BufRead;
use std::io::BufReader;
use std::io::Read;
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::path::PathBuf;
use std::process::Child;
use std::process::Command;
use std::process::Output;
use std::process::Stdio;

use rustix::fs::AtFlags;
use rustix::fs::CWD;
use rustix::fs::Timespec;
use rustix::fs::Timestamps;

use super::machine::SYSTEMCTL;
use super::machine::SYSTEMD_RUN;
use super::machine::THERE;
use super::recorded_machine;
use super::temporary_machine::TemporaryMachine;
use crate::short_folder;

const BWRAP: &str = "bwrap";
/// The text of each file that is not of the program.
const FOREIGN: &str = "a file of another program";
/// Prints the ID of the process and then waits for the end of the input.
const HOLD: &str = r#"echo "$$"; read -r _"#;
/// The variables that make `START` put a link at the name of a temporary file.
const LINK_END: &str = "LINK_END";
const LINK_PROGRAM: &str = "LINK_PROGRAM";
const LINK_START: &str = "LINK_START";
const LINK_TARGET: &str = "LINK_TARGET";
/// The exit code of `START` when it cannot make the link.
const NO_LINK: i32 = 99;
/// The time of an old entry, in seconds since 1970.
const OLD: i64 = 1_000_000_000;
const PROGRAM: &str = env!("CARGO_BIN_EXE_cargo-courier");
/// The sandbox hides the session socket folder. It restores only the machine folders below it.
const SESSION_SOCKETS: &str = "/run/user";
const SHELL: &str = "/bin/sh";
const TEMPORARY: &str = "/tmp";
/// Starts the program in the process of the shell. A temporary file has the ID of its process in
/// its name, so only this process can put a link there before the program starts.
const START: &str = r#"
if [ -n "$LINK_PROGRAM" ]; then
    "$LINK_PROGRAM" -s "$LINK_TARGET" "$LINK_START$$$LINK_END" || exit "$NO_LINK"
fi
exec "$0" "$@"
"#;

/// The folders of the machine that the program can change.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Writable {
    State,
    StateAndSockets,
    /// `Sandbox::temporary_folder` is in the place of `/tmp`.
    StateAndTemporary,
}

/// The names of the four entries that `Sandbox::plant` makes.
pub(crate) struct Names<'a> {
    pub(crate) file_link:   &'a str,
    pub(crate) folder_link: &'a str,
    pub(crate) file:        &'a str,
    pub(crate) folder:      &'a str,
}

/// The entries that `Sandbox::plant` made.
pub(crate) struct Planted {
    links:  Snapshot,
    /// The file and the folder.
    others: Snapshot,
}

impl Planted {
    /// Requires that the file and the folder are the same as before, with each entry in the folder.
    pub(crate) fn assert_kept(&self) -> io::Result<()> { self.others.assert_same() }

    /// Requires that the links are still links with the same targets.
    pub(crate) fn assert_links_kept(&self) -> io::Result<()> { self.links.assert_same() }
}

/// Some paths and each entry below them, as they were at one time.
struct Snapshot {
    paths:   Vec<PathBuf>,
    entries: BTreeMap<PathBuf, Entry>,
}

impl Snapshot {
    fn new(paths: Vec<PathBuf>) -> io::Result<Self> {
        Ok(Self {
            entries: entries(paths.clone())?,
            paths,
        })
    }

    /// Requires that no entry changed, went or came.
    fn assert_same(&self) -> io::Result<()> {
        assert_eq!(entries(self.paths.clone())?, self.entries);
        Ok(())
    }
}

/// One entry of the disk.
#[derive(Debug, PartialEq, Eq)]
struct Entry {
    /// The kind and the permissions.
    mode:    u32,
    length:  u64,
    content: Content,
}

#[derive(Debug, PartialEq, Eq)]
enum Content {
    File(Vec<u8>),
    Folder,
    Link(PathBuf),
}

pub(crate) struct Sandbox {
    pub(crate) machine: TemporaryMachine,
    /// The script that starts the program in the sandbox.
    program:            PathBuf,
    /// Its user namespace is the one of each command. A process can examine a peer only in its own
    /// namespace.
    namespace:          Child,
}

impl Sandbox {
    /// A machine with `settings` and with the index of its staff record.
    pub(crate) fn new(settings: &str, writable: Writable) -> io::Result<Self> {
        Self::with_machine(recorded_machine::new(PROGRAM, settings)?, writable)
    }

    /// Without `XDG_RUNTIME_DIR`, the socket path includes the state folder and must stay short.
    pub(crate) fn with_short_root(settings: &str, writable: Writable) -> io::Result<Self> {
        let root = short_folder::create()?;
        let machine = TemporaryMachine::with_root(THERE, PROGRAM, root)?;
        Self::with_machine(recorded_machine::prepare(machine, settings)?, writable)
    }

    fn with_machine(machine: TemporaryMachine, writable: Writable) -> io::Result<Self> {
        // `bwrap` can bind only a file that exists.
        for program in [SYSTEMCTL, SYSTEMD_RUN] {
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(machine.log(program))?;
        }

        let bwrap = find_program(BWRAP)?;
        let (namespace, id) = hold_namespace(&bwrap)?;
        let sandbox = Self {
            program: machine.root().join("sandbox"),
            machine,
            namespace,
        };
        fs::create_dir(sandbox.machine.state())?;
        fs::create_dir(sandbox.temporary_folder())?;
        if writable == Writable::StateAndTemporary {
            for folder in [sandbox.machine.root(), sandbox.machine.runtime()] {
                if let Ok(relative) = folder.strip_prefix(TEMPORARY) {
                    fs::create_dir_all(sandbox.temporary_folder().join(relative))?;
                }
            }
        }
        fs::create_dir_all(sandbox.outside_folder().join("nested"))?;
        for file in [
            sandbox.outside_file(),
            sandbox.outside_folder().join("one"),
            sandbox.outside_folder().join("nested/two"),
        ] {
            fs::write(file, FOREIGN)?;
        }
        fs::write(&sandbox.program, sandbox.script(&bwrap, id, writable))?;
        fs::set_permissions(&sandbox.program, PermissionsExt::from_mode(0o700))?;
        Ok(sandbox)
    }

    fn script(&self, bwrap: &Path, namespace: u32, writable: Writable) -> String {
        let machine = &self.machine;
        let folders = [
            machine.state(),
            self.outside(),
            machine.log(SYSTEMCTL),
            machine.log(SYSTEMD_RUN),
        ];
        let mut options = Vec::new();
        if writable == Writable::StateAndTemporary {
            let folder = self.temporary_folder();
            options.push(format!("--bind '{}' {TEMPORARY}", folder.display()));
        }
        if Path::new(SESSION_SOCKETS).exists() {
            options.push(format!("--tmpfs {SESSION_SOCKETS}"));
        }
        // Restore the machine folders after the private mounts. Keep the session bus hidden.
        options.push(format!("--ro-bind '{0}' '{0}'", machine.root().display()));
        let sockets = if writable == Writable::StateAndSockets {
            "--bind"
        } else {
            "--ro-bind"
        };
        options.push(format!(
            "{sockets} '{0}' '{0}'",
            machine.runtime().display()
        ));
        for folder in folders {
            options.push(format!("--bind '{0}' '{0}'", folder.display()));
        }
        format!(
            "#!{SHELL}\n\
             exec 9<'/proc/{namespace}/ns/user'\n\
             exec '{}' --userns 9 --ro-bind / / --dev-bind /dev/null /dev/null {} \
             --unshare-net --die-with-parent -- {SHELL} -c '{START}' '{PROGRAM}' \"$@\"\n",
            bwrap.display(),
            options.join(" ")
        )
    }

    fn outside(&self) -> PathBuf { self.machine.root().join("outside") }

    /// The folder that the program sees as `/tmp` with `Writable::StateAndTemporary`.
    pub(crate) fn temporary_folder(&self) -> PathBuf { self.machine.root().join("temporary") }

    pub(crate) fn outside_file(&self) -> PathBuf { self.outside().join("file") }

    pub(crate) fn outside_folder(&self) -> PathBuf { self.outside().join("folder") }

    /// The program with `words` in the sandbox, before its start.
    pub(crate) fn command(&self, words: &[&str]) -> Command {
        self.machine.command_through(&self.program, words)
    }

    /// The same with a link to the outside file at `start`, the ID of the process and `end`.
    pub(crate) fn command_with_link(
        &self,
        start: &Path,
        end: &str,
        words: &[&str],
    ) -> io::Result<Command> {
        let mut command = self.command(words);
        command
            .env(LINK_PROGRAM, find_program("ln")?)
            .env(LINK_TARGET, self.outside_file())
            .env(LINK_START, format!("{}.", start.display()))
            .env(LINK_END, end)
            .env("NO_LINK", NO_LINK.to_string());
        Ok(command)
    }

    /// Runs `command` to its end. The outside folder must stay the same.
    pub(crate) fn run(&self, mut command: Command, input: &[u8]) -> io::Result<Output> {
        self.watch(|| {
            let mut child = command
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?;
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(input)?;
            }
            let output = child.wait_with_output()?;
            assert_ne!(output.status.code(), Some(NO_LINK), "{output:?}");
            Ok(output)
        })
    }

    /// Does `work` and requires that the outside folder stays the same.
    pub(crate) fn watch<T>(&self, work: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        let before = Snapshot::new(vec![self.outside()])?;
        let result = work()?;
        before.assert_same()?;
        Ok(result)
    }

    /// Puts old entries that are not of the program in `folder`: a link to the outside file, a link
    /// to the outside folder, a file, and a folder with a file.
    pub(crate) fn plant(&self, folder: &Path, names: &Names<'_>) -> io::Result<Planted> {
        fs::create_dir_all(folder)?;
        symlink(self.outside_file(), folder.join(names.file_link))?;
        symlink(self.outside_folder(), folder.join(names.folder_link))?;
        fs::write(folder.join(names.file), FOREIGN)?;
        fs::create_dir(folder.join(names.folder))?;
        fs::write(folder.join(names.folder).join("one"), FOREIGN)?;
        for name in [names.file_link, names.folder_link, names.file, names.folder] {
            make_old(&folder.join(name))?;
        }
        let snapshot = |names: [&str; 2]| Snapshot::new(names.map(|name| folder.join(name)).into());
        Ok(Planted {
            links:  snapshot([names.file_link, names.folder_link])?,
            others: snapshot([names.file, names.folder])?,
        })
    }

    /// Moves `path` to the outside folder and leaves a link to it.
    pub(crate) fn move_outside(&self, path: &Path) -> io::Result<()> {
        let target = self.outside().join(path.file_name().unwrap_or_default());
        fs::rename(path, &target)?;
        symlink(target, path)
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = self.namespace.kill();
        let _ = self.namespace.wait();
    }
}

/// Gives `path` an old time. A link gets the time itself.
pub(crate) fn make_old(path: &Path) -> io::Result<()> {
    let time = Timespec {
        tv_sec:  OLD,
        tv_nsec: 0,
    };
    let times = Timestamps {
        last_access:       time,
        last_modification: time,
    };
    Ok(rustix::fs::utimensat(
        CWD,
        path,
        &times,
        AtFlags::SYMLINK_NOFOLLOW,
    )?)
}

/// Each of the paths `left`, and each entry below them.
fn entries(mut left: Vec<PathBuf>) -> io::Result<BTreeMap<PathBuf, Entry>> {
    let mut found = BTreeMap::new();
    while let Some(path) = left.pop() {
        let metadata = fs::symlink_metadata(&path).map_err(|error| {
            io::Error::new(error.kind(), format!("{}: {error}", path.display()))
        })?;
        let content = if metadata.is_dir() {
            for entry in fs::read_dir(&path)? {
                left.push(entry?.path());
            }
            Content::Folder
        } else if metadata.is_symlink() {
            Content::Link(fs::read_link(&path)?)
        } else {
            Content::File(fs::read(&path)?)
        };
        let entry = Entry {
            mode: metadata.mode(),
            length: metadata.len(),
            content,
        };
        found.insert(path, entry);
    }
    Ok(found)
}

/// The program `name` in the `PATH` of the test.
fn find_program(name: &str) -> io::Result<PathBuf> {
    let folders = env::var_os("PATH").unwrap_or_default();
    env::split_paths(&folders)
        .map(|folder| folder.join(name))
        .find(|program| program.is_file())
        .ok_or_else(|| io::Error::other(format!("this test needs `{name}` in its `PATH`")))
}

/// Starts a process with a new user namespace, and gives its ID in that namespace.
fn hold_namespace(bwrap: &Path) -> io::Result<(Child, u32)> {
    let mut holder = Command::new(bwrap)
        .args(["--ro-bind", "/", "/", "--die-with-parent", "--"])
        .args([SHELL, "-c", HOLD])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut line = String::new();
    if let Some(output) = holder.stdout.take() {
        BufReader::new(output).read_line(&mut line)?;
    }
    if let Ok(id) = line.trim_end().parse() {
        return Ok((holder, id));
    }
    // The process ends with no line when the system refuses the namespace.
    let mut cause = String::new();
    if let Some(mut errors) = holder.stderr.take() {
        errors.read_to_string(&mut cause)?;
    }
    holder.wait()?;
    Err(io::Error::other(format!(
        "`{BWRAP}` cannot make a sandbox: {cause}"
    )))
}
