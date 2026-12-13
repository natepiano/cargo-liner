//! `cargo-port` — a TUI for inspecting and managing Rust projects.

mod cache_paths;
mod channel;
mod ci;
mod config;
mod constants;
mod http;
mod lint;
mod project;
mod scan;
mod sccache;
#[cfg(test)]
mod test_support;
mod themes;
mod tui;
mod watcher;

use std::process::ExitCode;

fn main() -> ExitCode { tui::run() }
