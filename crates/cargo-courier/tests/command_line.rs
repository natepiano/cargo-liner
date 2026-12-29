//! The command table of the executable.

#[path = "support/machine.rs"]
mod machine;

use std::ffi::OsStr;
use std::io;
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;

use machine::Machine;

const COMMANDS: [&str; 5] = ["send", "read", "status", "hook", "wait"];

#[test]
fn missing_and_unknown_commands_print_the_reason_before_usage() -> io::Result<()> {
    let machine = Machine::new(&[])?;
    let help = machine.command(&["--help"]).output()?;
    assert!(help.status.success(), "{help:?}");
    assert!(help.stdout.starts_with(b"Usage: cargo-courier"));
    assert!(help.stderr.is_empty(), "{help:?}");
    for (word, reason) in [
        (None, "REFUSED: no command given"),
        (Some(OsStr::new("other")), "REFUSED: unknown command other"),
        (Some(OsStr::new("sen")), "REFUSED: unknown command sen"),
        (Some(OsStr::new("--hel")), "REFUSED: unknown command --hel"),
        (Some(OsStr::new("a\nb")), "REFUSED: unknown command a b"),
        #[cfg(unix)]
        (
            Some(OsStr::from_bytes(b"a\xffb")),
            "REFUSED: unknown command a\u{fffd}b",
        ),
    ] {
        let output = machine.command(&[]).args(word).output()?;
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert_eq!(output.stdout, b"", "{output:?}");
        let expected = format!("{reason}\n");
        assert_eq!(
            output.stderr.strip_prefix(expected.as_bytes()),
            Some(help.stdout.as_slice()),
            "{output:?}"
        );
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
