//! One private machine and the measured commands that run on it.

use std::fs;
use std::fs::File;
use std::fs::OpenOptions;
use std::io;
use std::io::ErrorKind;
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;
use std::process::Output;
use std::sync::Mutex;
use std::sync::MutexGuard;
use std::sync::PoisonError;
use std::thread::ScopedJoinHandle;

use super::child;
use super::child::ChildRecord;
use super::constants::CHILD;
use super::constants::COMMAND_MARK;
use super::constants::COURIER_SESSION;
use super::constants::MEASURE;
use super::constants::RECIPIENT_SESSION;
use super::constants::RECORDS_FOLDER;
use super::constants::STAFF_INDEX_BUILD;
use super::disk_use::DiskUse;
use super::peers;
use super::peers::ClaudePeers;
use super::peers::Machine;
use super::peers::Scene;
use super::peers::THERE;
use super::report::NamedChild;
use super::report::Run;
use super::step;
use super::step::StepError;
use super::workspace::RunFolders;
use super::workspace::Workspace;
use crate::config::SEND_FILE;
use crate::config::Settings;
use crate::config::WAIT_KEY_PREFIX;
use crate::config::WAITS_FILE;

/// A machine with its folders. A command of it gets no variable and no path of the caller, and it
/// runs through its own helper process.
pub(super) struct Attempt {
    machine:  Machine,
    /// The program that each helper starts.
    program:  PathBuf,
    /// The name of each command. The place of a name is the number of its record.
    commands: Mutex<Vec<String>>,
    /// The lines of `Attempt::new` in the settings.
    settings: String,
    folders:  RunFolders,
}

impl Attempt {
    /// A machine with `settings` and with the index of its staff record.
    pub(super) fn new(workspace: &Workspace, settings: &str) -> Result<Self, StepError> {
        let folders = workspace.run_folders()?;
        let machine = Machine::new(THERE, &workspace.helper, folders.paths())?;
        peers::add_timer_programs(&machine, "")?;
        fs::create_dir(folders.root().join(RECORDS_FOLDER))?;
        let (waits, send): (Vec<_>, Vec<_>) = settings
            .split_inclusive('\n')
            .partition(|line| line.starts_with(WAIT_KEY_PREFIX));
        if !waits.is_empty() {
            fs::write(machine.settings().join(WAITS_FILE), waits.concat())?;
        }
        OpenOptions::new()
            .append(true)
            .open(machine.settings().join(SEND_FILE))?
            .write_all(send.concat().as_bytes())?;
        // The index is a part of the machine, so nothing measures this command.
        let output = machine.run(&STAFF_INDEX_BUILD, b"")?;
        step::require_success(&STAFF_INDEX_BUILD.join(" "), &output)?;
        Ok(Self {
            machine,
            program: workspace.program.clone(),
            commands: Mutex::default(),
            settings: settings.to_owned(),
            folders,
        })
    }

    pub(super) const fn machine(&self) -> &Machine { &self.machine }

    /// The settings that each command of the machine reads.
    pub(super) fn settings(&self) -> Settings { Settings::load(&self.machine.settings()) }

    /// The command with `words` that the report calls `name`, before its start.
    pub(super) fn command(&self, name: &str, words: &[&str]) -> Command {
        let mut commands = self.commands();
        let mut command = self.machine.command(&[MEASURE, CHILD]);
        command
            .arg(self.record(commands.len()))
            .arg(COMMAND_MARK)
            .arg(&self.program)
            .args(words);
        commands.push(name.to_owned());
        command
    }

    /// Runs the command with `words` and with `input` as its standard input.
    pub(super) fn run(&self, name: &str, words: &[&str], input: &[u8]) -> io::Result<Output> {
        let mut command = self.command(name, words);
        // A file, because a command can end before it reads the complete input.
        let path = self.folders.root().join("input");
        fs::write(&path, input)?;
        command.stdin(File::open(path)?).output()
    }

    /// The Courier and builder on this machine. This process is then the conversation of both.
    pub(super) fn peers(&self) -> io::Result<ClaudePeers<'_>> {
        ClaudePeers::start(Scene {
            command:   Box::new(move |words| {
                self.command(words.first().copied().unwrap_or_default(), words)
            }),
            home:      self.machine.root(),
            runtime:   self.machine.runtime(),
            courier:   COURIER_SESSION,
            recipient: RECIPIENT_SESSION,
        })
    }

    /// The process ID of the first command `name`, which runs now.
    pub(super) fn pid(&self, name: &str) -> io::Result<u32> {
        let number = self
            .commands()
            .iter()
            .position(|command| command == name)
            .ok_or(ErrorKind::NotFound)?;
        let path = child::pid_file(&self.record(number));
        // The helper writes the file directly after the start of the command.
        peers::poll(|| {
            Ok(fs::read_to_string(&path)
                .ok()
                .and_then(|pid| pid.parse().ok()))
        })
    }

    /// The usage of each command, in the order of the calls of `command`. Each one must be at its
    /// end.
    pub(super) fn children(&self) -> Result<Vec<NamedChild>, StepError> {
        self.commands()
            .iter()
            .enumerate()
            .map(|(number, name)| {
                let bytes = fs::read(self.record(number)).map_err(|source| StepError::Record {
                    name: name.clone(),
                    source,
                })?;
                let record: ChildRecord = serde_json::from_slice(&bytes)?;
                Ok(NamedChild {
                    name: name.clone(),
                    record,
                })
            })
            .collect()
    }

    /// Requires that `mailbox` has one message after `step`.
    pub(super) fn require_one_pending(&self, step: &str, mailbox: &str) -> Result<(), StepError> {
        let pending = self.machine.pending(mailbox)?;
        step::require(pending.len() == 1, step, format_args!("{pending:?}"))
    }

    /// Requires that `mailbox` has no message after `step`.
    pub(super) fn require_no_mail(&self, step: &str, mailbox: &str) -> Result<(), StepError> {
        let pending = self.machine.pending(mailbox)?;
        step::require(pending.is_empty(), step, format_args!("{pending:?}"))
    }

    /// The run of the commands with the present size of the state.
    pub(super) fn finish(&self) -> Result<Run, StepError> {
        let state = DiskUse::of(&self.machine.state())?;
        let mut run = Run::new(self.children()?, state.allocated_bytes);
        run.settings = self.settings.lines().map(str::to_owned).collect();
        Ok(run)
    }

    fn commands(&self) -> MutexGuard<'_, Vec<String>> {
        self.commands.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn record(&self, number: usize) -> PathBuf {
        self.folders
            .root()
            .join(RECORDS_FOLDER)
            .join(number.to_string())
    }
}

/// Requires the success of the command `name` that `thread` runs.
pub(super) fn joined(
    name: &str,
    thread: ScopedJoinHandle<'_, io::Result<Output>>,
) -> Result<(), StepError> {
    let output = thread.join().map_err(|_| StepError::Thread)??;
    step::require_success(name, &output)
}
