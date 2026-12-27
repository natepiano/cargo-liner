//! A machine that records each call of the service manager and starts no timer.

use std::fs::OpenOptions;
use std::io;
use std::io::Write;

use super::machine::SYSTEMCTL;
use super::machine::SYSTEMD_RUN;
use super::machine::THERE;
use super::temporary_machine::TemporaryMachine;

/// The machine of each staff member with its index and with `settings`. It runs the executable
/// `program`.
pub(crate) fn new(program: &str, settings: &str) -> io::Result<TemporaryMachine> {
    prepare(TemporaryMachine::new(THERE, program)?, settings)
}

pub(crate) fn prepare(machine: TemporaryMachine, settings: &str) -> io::Result<TemporaryMachine> {
    for program in [SYSTEMCTL, SYSTEMD_RUN] {
        machine.add_recorder(program, "")?;
    }
    OpenOptions::new()
        .append(true)
        .open(machine.settings().join("send.conf"))?
        .write_all(settings.as_bytes())?;
    let output = machine.run(&["staff-index", "build"], b"")?;
    assert!(output.status.success(), "{output:?}");
    Ok(machine)
}
