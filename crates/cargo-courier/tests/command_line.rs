//! The command table of the executable.

#[path = "support/machine.rs"]
mod machine;

use std::io;

use machine::Machine;

const COMMANDS: [&str; 5] = ["send", "read", "status", "hook", "wait"];

#[test]
fn no_command_prints_the_usage_to_stderr() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    for words in [&[][..], &["other"], &["sen"], &["--hel"]] {
        let output = machine.command(words).output()?;
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert_eq!(output.stdout, b"", "{output:?}");
        assert!(output.stderr.starts_with(b"Usage: cargo-courier"));
    }
    Ok(())
}

#[test]
fn help_names_each_command_and_version_is_the_package_version() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    let help = machine.command(&["--help"]).output()?;
    assert!(help.status.success(), "{help:?}");
    let text = String::from_utf8_lossy(&help.stdout).into_owned();
    let words: Vec<_> = text
        .lines()
        .filter_map(|line| line.strip_prefix("  ")?.split(' ').next())
        .collect();
    assert_eq!(words, COMMANDS);

    let version = machine.command(&["--version"]).output()?;
    assert!(version.status.success(), "{version:?}");
    assert_eq!(
        String::from_utf8_lossy(&version.stdout),
        concat!("cargo-courier ", env!("CARGO_PKG_VERSION"), "\n")
    );
    Ok(())
}
