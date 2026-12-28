//! The result line and the exit code that a caller reads.

#[path = "support/short_folder.rs"]
mod short_folder;
mod support;

use std::io;
use std::io::PipeWriter;
use std::process::Command;
use std::process::ExitStatus;

use support::courier;
use tempfile::TempDir;

#[test]
fn the_process_returns_the_code_of_its_header() -> io::Result<()> {
    let output = courier(&["review", "--mailbox", "staff-s00000000001"], b"")?;
    assert!(output.stdout.starts_with(b"REFUSED: "), "{output:?}");
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    Ok(())
}

#[test]
fn an_output_that_nobody_reads_gives_an_exit_code() -> io::Result<()> {
    for (words, code) in [
        ("review --mailbox staff-s00000000001", 2),
        (
            "status --id 01900000-0000-7000-8000-00000000000a --to builder",
            5,
        ),
        // No outcome gives a code to these commands.
        ("--help", 3),
        ("other", 2),
    ] {
        assert_eq!(without_a_reader(words)?.code(), Some(code), "{words}");
    }
    Ok(())
}

/// Runs the program while the other end of its stdout and of its stderr is closed.
fn without_a_reader(words: &str) -> io::Result<ExitStatus> {
    let home = TempDir::new()?;
    let mut command = Command::new(env!("CARGO_BIN_EXE_cargo-courier"));
    command
        .args(words.split(' '))
        .current_dir(home.path())
        .env_clear();
    #[cfg(debug_assertions)]
    support::set_clock(&mut command);
    command
        .env("HOME", home.path())
        .env("CONF_DIR", home.path())
        .stdout(closed_pipe()?)
        .stderr(closed_pipe()?)
        .status()
}

fn closed_pipe() -> io::Result<PipeWriter> {
    let (reader, writer) = io::pipe()?;
    drop(reader);
    Ok(writer)
}
