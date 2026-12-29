use std::fs;
use std::fs::File;
use std::io;
use std::path::Path;
use std::process::Command;
use std::process::Output;

use tempfile::TempDir;

use crate::short_folder;

/// Runs the program in an empty home folder with no program of the machine in its `PATH`. The
/// standard input has the bytes of `input`, and so has the file `input` in the working folder.
pub(super) fn courier(words: &[&str], input: &[u8]) -> io::Result<Output> {
    courier_with(words, input, &[])
}

/// The same with `variables` in place of the paths in the empty home folder.
pub(super) fn courier_with(
    words: &[&str],
    input: &[u8],
    variables: &[(&str, &Path)],
) -> io::Result<Output> {
    let home = TempDir::new()?;
    let path = |name: &str| home.path().join(name);
    fs::write(path("input"), input)?;
    let mut command = Command::new(env!("CARGO_BIN_EXE_cargo-courier"));
    command
        .args(words)
        .current_dir(home.path())
        .env_clear()
        .env("HOME", home.path())
        .env("PATH", path("bin"))
        .env("XDG_STATE_HOME", path("state"))
        .env("XDG_RUNTIME_DIR", path("run"))
        .env("CONF_DIR", path("config"))
        .env("STAFF_FILE", path("staff.json"));
    // The default temporary folder on macOS is too long for the sockets of a measurement.
    let temporary;
    if words.first() == Some(&"measure") {
        temporary = short_folder::create()?;
        command.env("TMPDIR", temporary.path());
    }
    #[cfg(debug_assertions)]
    set_clock(&mut command);
    command
        .envs(variables.iter().copied())
        .stdin(File::open(path("input"))?)
        .output()
}

#[cfg(debug_assertions)]
pub(super) fn set_clock(command: &mut Command) {
    let clock = if command
        .get_args()
        .next()
        .is_some_and(|word| word == "measure")
    {
        "measure"
    } else {
        "still-no-flush"
    };
    command.env("COURIER_TEST_CLOCK", clock);
}
