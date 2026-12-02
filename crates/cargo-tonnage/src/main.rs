//! Keeps the folder sizes of each drive current.

#[cfg(all(target_os = "linux", test))]
mod constants;
#[cfg(all(target_os = "linux", test))]
mod drive;
#[cfg(all(target_os = "linux", test))]
mod file_handle;
#[cfg(all(target_os = "linux", test))]
mod folder_contents;
#[cfg(all(target_os = "linux", test))]
mod folder_tree;

use std::process::ExitCode;

fn main() -> ExitCode {
    if cfg!(target_os = "linux") {
        eprintln!("cargo-tonnage has no command yet");
    } else {
        eprintln!("cargo-tonnage runs on Linux only");
    }
    ExitCode::FAILURE
}
