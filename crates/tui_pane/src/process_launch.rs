#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::process::Command;

/// Configure the child as a process group leader before spawn on Unix.
/// Leave the command unchanged on other platforms.
#[cfg(unix)]
pub fn isolate_process_group(command: &mut Command) { command.process_group(0); }

/// Leave the command unchanged on platforms without Unix process groups.
#[cfg(not(unix))]
pub fn isolate_process_group(_: &mut Command) {}
