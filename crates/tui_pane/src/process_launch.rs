#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::process::Child;
use std::process::Command;

#[cfg(unix)]
use rustix::process::Pid;
#[cfg(unix)]
use rustix::process::Signal;
#[cfg(unix)]
use rustix::process::getpgrp;
#[cfg(unix)]
use rustix::process::kill_process_group;

/// Configure the child as a process group leader before spawn on Unix.
/// Leave the command unchanged on other platforms.
#[cfg(unix)]
pub fn isolate_process_group(command: &mut Command) { command.process_group(0); }

/// Leave the command unchanged on platforms without Unix process groups.
#[cfg(not(unix))]
pub fn isolate_process_group(_: &mut Command) {}

/// Stop and reap a child launched with [`isolate_process_group`].
///
/// On Unix, `isolate_process_group` makes the child PID its process group ID.
/// A signal to the group stops the child and its descendants.
/// `Child::kill` stops the child directly if the group signal fails or is unavailable.
pub fn kill_child_tree(child: &mut Child) {
    #[cfg(unix)]
    if let Some(group) = i32::try_from(child.id()).ok().and_then(Pid::from_raw)
        && group != getpgrp()
    {
        let _ = kill_process_group(group, Signal::KILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}
