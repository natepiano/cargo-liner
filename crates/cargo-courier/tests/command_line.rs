//! The command table of the executable.

mod support;

use std::io;

use support::courier;

const COMMANDS: [&str; 13] = [
    "send",
    "status",
    "receive",
    "staff-index",
    "wake",
    "timer",
    "repair",
    "restore",
    "prompt",
    "hook-check",
    "listen",
    "review",
    "measure",
];

#[test]
fn a_command_that_is_not_built_is_refused() -> io::Result<()> {
    let built = [
        "send",
        "status",
        "receive",
        "staff-index",
        "wake",
        "hook-check",
        "listen",
    ];
    for command in COMMANDS
        .into_iter()
        .filter(|command| !built.contains(command))
    {
        let words = match command {
            "prompt" => vec!["prompt record", "prompt hold", "prompt settle"],
            _ => vec![command],
        };
        for command in words {
            let output = courier(&command.split(' ').collect::<Vec<_>>(), b"")?;
            assert_eq!(output.status.code(), Some(2), "{output:?}");
            assert_eq!(
                String::from_utf8_lossy(&output.stdout),
                format!("REFUSED: cargo-courier {command} is not built\n")
            );
            let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
            for file in [
                "send.conf",
                "machines.conf",
                "codex_daemon.conf",
                "send_repeat_guard.conf",
            ] {
                assert_eq!(stderr.matches(file).count(), 1, "{stderr}");
            }
        }
    }
    Ok(())
}

#[test]
fn no_command_prints_the_usage_to_stderr() -> io::Result<()> {
    for words in [&[][..], &["other"], &["sen"], &["--hel"]] {
        let output = courier(words, b"")?;
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert_eq!(output.stdout, b"", "{output:?}");
        assert!(output.stderr.starts_with(b"Usage: cargo-courier"));
    }
    Ok(())
}

#[test]
fn a_usage_error_names_the_command() -> io::Result<()> {
    for (words, message) in [
        (
            &["send", "--tex", "body"][..],
            "cargo-courier send: unknown option `--tex`",
        ),
        (
            &["prompt"],
            "cargo-courier prompt: the next word must be `record`, `hold` or `settle`",
        ),
        (
            &["staff-index", "--out"],
            "cargo-courier staff-index: the next word must be `build` or `lookup`",
        ),
        (
            &["staff-index", "build", "a"],
            "cargo-courier staff-index build: unexpected word `a`",
        ),
        (
            &["staff-index", "lookup"],
            "cargo-courier staff-index lookup: the address is missing",
        ),
        (
            &["staff-index", "lookup", "a", "b"],
            "cargo-courier staff-index lookup: unexpected word `b`",
        ),
        (
            &["staff-index", "lookup", "staff:one"],
            "cargo-courier staff-index lookup: `one` is not a staff ID",
        ),
        (
            &["hook-check", "--other"],
            "cargo-courier hook-check: unknown option `--other`",
        ),
        (
            &["hook-check", "--otherwise"],
            "cargo-courier hook-check: `--otherwise` needs a value",
        ),
        (
            &["listen", "--session", "c-1"],
            "cargo-courier listen: `--generation` is required",
        ),
        (
            &["listen", "--session", "c-1", "--generation", "0"],
            "cargo-courier listen: `0` is not a delivery generation",
        ),
        (
            &["prompt", "hold", "--id=1"],
            "cargo-courier prompt hold: unknown option `--id`",
        ),
    ] {
        let output = courier(words, b"")?;
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert_eq!(output.stdout, b"", "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert_eq!(stderr.lines().last(), Some(message));
    }
    Ok(())
}

#[test]
fn help_names_each_command_and_version_is_the_package_version() -> io::Result<()> {
    let help = courier(&["--help"], b"")?;
    assert!(help.status.success(), "{help:?}");
    let text = String::from_utf8_lossy(&help.stdout).into_owned();
    let words: Vec<_> = text
        .lines()
        .filter_map(|line| line.strip_prefix("  ")?.split(' ').next())
        .collect();
    assert_eq!(words, COMMANDS);

    let version = courier(&["--version"], b"")?;
    assert!(version.status.success(), "{version:?}");
    assert_eq!(
        String::from_utf8_lossy(&version.stdout),
        concat!("cargo-courier ", env!("CARGO_PKG_VERSION"), "\n")
    );
    Ok(())
}
