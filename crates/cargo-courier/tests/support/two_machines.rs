//! Two machines on this host, with a connection between them.

use std::io;
use std::process::Child;
use std::process::ChildStdin;
use std::process::ChildStdout;
use std::process::Stdio;

use super::machine::HERE;
use super::machine::Machine;
use super::machine::THERE;
use super::temporary_machine::TemporaryMachine;
use super::tree;
use super::tree::Tree;

/// The name of the program that connects to the other machine.
pub(crate) const SSH: &str = "ssh";
/// The name of the index beside the staff record.
pub(crate) const STAFF_INDEX: &str = "staff.index.json";

/// What the fixture `ssh` does with the output of the command that it starts.
#[derive(Clone, Copy)]
pub(crate) enum Connection {
    Works,
    /// It gives the first line and loses the reply after it.
    LosesReply,
}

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

impl Machine {
    /// Starts the program on this machine for a caller that holds its input open.
    pub(crate) fn start(&self, words: &[&str]) -> io::Result<Running> {
        let process = self
            .command(words)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(Running { process })
    }

    /// Each file and folder of the state, the settings and the staff record.
    pub(crate) fn tree(&self) -> io::Result<Tree> {
        let mut tree = tree::below(self.root())?;
        tree.remove(&self.log(SSH));
        Ok(tree)
    }
}

pub(crate) struct TwoMachines {
    pub(crate) here:  TemporaryMachine,
    pub(crate) there: TemporaryMachine,
}

impl TwoMachines {
    /// Both machines have the index of their staff record.
    pub(crate) fn new(connection: Connection, program: &str) -> io::Result<Self> {
        let machines = Self::without_index(connection, program)?;
        for machine in [&machines.here, &machines.there] {
            let output = machine.run(&["staff-index", "build"], b"")?;
            assert!(output.status.success(), "{output:?}");
        }
        Ok(machines)
    }

    pub(crate) fn without_index(connection: Connection, program: &str) -> io::Result<Self> {
        let machines = Self {
            here:  TemporaryMachine::new(HERE, program)?,
            there: TemporaryMachine::new(THERE, program)?,
        };
        machines
            .here
            .add_recorder(SSH, &ssh(&machines, connection))?;
        Ok(machines)
    }

    /// The words of each call of the fixture `ssh`.
    pub(crate) fn ssh_calls(&self) -> io::Result<String> { self.here.calls(SSH) }
}

/// The script starts the command after `--` on the other machine.
fn ssh(machines: &TwoMachines, connection: Connection) -> String {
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
    format!("while [ \"$1\" != -- ]; do shift; done\nshift\n{variables}{start}")
}
