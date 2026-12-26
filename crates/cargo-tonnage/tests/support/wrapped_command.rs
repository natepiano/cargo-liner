//! Runs a test command through another program.

use std::process::Command;

/// Keep the working folder so the child can find the control socket.
pub(crate) fn wrap(mut wrapper: Command, command: &Command) -> Command {
    if let Some(directory) = command.get_current_dir() {
        wrapper.current_dir(directory);
    }
    wrapper.arg(command.get_program()).args(command.get_args());
    wrapper
}
