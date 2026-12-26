//! The programs of a machine that record their calls.

use std::fs;
use std::io;
use std::io::ErrorKind;
use std::path::PathBuf;

use super::machine;
use super::machine::Machine;

impl Machine {
    /// Puts a program in the place of `name` that records its words and then runs `script`. A
    /// question about a unit does not run the `script` of `systemctl`.
    pub(crate) fn add_recorder(&self, name: &str, script: &str) -> io::Result<()> {
        let log = self.log(name);
        self.add_program(
            name,
            &format!(
                "printf '%s\\n' \"$*\" >> '{}'\n{}",
                log.display(),
                machine::answers(name, script)
            ),
        )
    }

    /// The file with the words of each call of the recorder `name`.
    pub(crate) fn log(&self, name: &str) -> PathBuf { self.root().join(format!("{name}.log")) }

    /// The words of each call of the recorder `name`, with one line for each call.
    pub(crate) fn calls(&self, name: &str) -> io::Result<String> {
        match fs::read_to_string(self.log(name)) {
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(String::new()),
            calls => calls,
        }
    }
}
