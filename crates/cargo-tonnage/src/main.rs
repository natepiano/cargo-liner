//! Keeps the folder sizes of each drive current.

#[cfg(target_os = "linux")]
mod cli;
#[cfg(target_os = "linux")]
mod config;
#[cfg(target_os = "linux")]
mod constants;
#[cfg(target_os = "linux")]
mod control;
#[cfg(target_os = "linux")]
mod drive;
#[cfg(target_os = "linux")]
mod file_handle;
#[cfg(all(test, target_os = "linux"))]
#[path = "../tests/support/fixture.rs"]
mod fixture;
#[cfg(target_os = "linux")]
mod folder_contents;
#[cfg(target_os = "linux")]
mod follow;
#[cfg(target_os = "linux")]
mod index;
#[cfg(target_os = "linux")]
mod measure;
#[cfg(target_os = "linux")]
mod output;
#[cfg(target_os = "linux")]
mod roots;
#[cfg(target_os = "linux")]
mod service;
#[cfg(target_os = "linux")]
mod text;

use std::process::ExitCode;

#[cfg(target_os = "linux")]
fn main() -> ExitCode { cli::Cli::parse_arguments().run() }

#[cfg(not(target_os = "linux"))]
fn main() -> ExitCode {
    eprintln!("cargo-tonnage runs on Linux only");
    ExitCode::FAILURE
}
