//! Starts test commands in a user and mount namespace.

use std::process::Command;

pub(crate) fn user_mount_namespace(command: &Command) -> Command {
    let mut namespace = Command::new("unshare");
    namespace
        .args(["-Urm", "--"])
        .arg(command.get_program())
        .args(command.get_args());
    namespace
}

pub(crate) fn kernel_predates_namespace_tmpfs_marks() -> bool {
    let system = rustix::system::uname();
    let release = system.release().to_string_lossy();
    let mut components = release.split(['.', '-']);
    let major = components.next().and_then(|part| part.parse::<u32>().ok());
    let minor = components.next().and_then(|part| part.parse::<u32>().ok());
    matches!((major, minor), (Some(major), Some(minor)) if (major, minor) < (6, 16))
}
