use std::io;
use std::process::Command;
use std::process::Output;

use tempfile::TempDir;

/// Runs the program in an empty home folder with no program of the machine in its `PATH`.
pub(super) fn courier(words: &[&str]) -> io::Result<Output> {
    let home = TempDir::new()?;
    let path = |name: &str| home.path().join(name);
    Command::new(env!("CARGO_BIN_EXE_cargo-courier"))
        .args(words)
        .current_dir(home.path())
        .env_clear()
        .env("HOME", home.path())
        .env("PATH", path("bin"))
        .env("XDG_STATE_HOME", path("state"))
        .env("XDG_RUNTIME_DIR", path("run"))
        .env("CONF_DIR", path("config"))
        .env("STAFF_FILE", path("staff.json"))
        .output()
}
