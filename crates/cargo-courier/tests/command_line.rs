//! The command table of the executable.

mod support;

use std::fs;
use std::io;
use std::path::Path;

use serde_json::json;
use support::courier;
use support::courier_with;
use tempfile::TempDir;

const COMMANDS: [&str; 14] = [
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
    "move",
];

#[test]
fn a_command_that_is_not_built_is_refused() -> io::Result<()> {
    let built = [
        "send",
        "status",
        "receive",
        "staff-index",
        "wake",
        "repair",
        "restore",
        "hook-check",
        "listen",
        "review",
        "measure",
        "move",
    ];
    for command in COMMANDS
        .into_iter()
        .filter(|command| !built.contains(command))
    {
        let words = match command {
            "prompt" => vec!["prompt hold", "prompt settle"],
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

/// Requires the exit code and the last line of each command.
fn assert_usage_errors(cases: &[(&[&str], &str)]) -> io::Result<()> {
    for (words, message) in cases {
        let output = courier(words, b"")?;
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert_eq!(output.stdout, b"", "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert_eq!(stderr.lines().last(), Some(*message));
    }
    Ok(())
}

#[test]
fn a_usage_error_names_the_command() -> io::Result<()> {
    assert_usage_errors(&[
        (
            &["send", "--tex", "body"][..],
            "cargo-courier send: unknown option `--tex`",
        ),
        (
            &["move"],
            "cargo-courier move: the next word must be `stop` or `start`",
        ),
        (
            &["move", "stop"],
            "cargo-courier move stop: `--mailbox` is required",
        ),
        (
            &["move", "start", "--other"],
            "cargo-courier move start: unknown option `--other`",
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
            "cargo-courier hook-check: unknown option `--other`. The other way to send the text is \
             `cargo-courier send`.",
        ),
        (
            &["hook-check", "--otherwise"],
            "cargo-courier hook-check: `--otherwise` needs a value. The other way to send the text \
             is `cargo-courier send`.",
        ),
        (&["listen"], "cargo-courier listen: `--session` is required"),
        (
            &["listen", "--check"],
            "cargo-courier listen: `--session` is required",
        ),
        (
            &["listen", "--session", "c-1", "--check=yes"],
            "cargo-courier listen: `--check` takes no value",
        ),
        (
            &["listen", "--session", "a/b"],
            "cargo-courier listen: `a/b` is not a conversation ID",
        ),
        (
            &["prompt", "hold", "--id=1"],
            "cargo-courier prompt hold: unknown option `--id`",
        ),
    ])
}

#[test]
fn a_usage_error_of_measure_names_the_command() -> io::Result<()> {
    assert_usage_errors(&[
        (
            &["measure"],
            "cargo-courier measure: the scenario is missing",
        ),
        (
            &["measure", "other"],
            "cargo-courier measure: unknown scenario `other`. The scenarios are: startup, \
             send-stored, send-direct-claude, claude-stored, hook-check, listen-idle, \
             listen-short, receipt-checks, status, prompt-record, urgent-deadline, wake-not-live, \
             restore-paused, limits, mailbox-full, receipts-day, cleanup, wake-empty, wake-batch, \
             batches-20, repair, restore-130, traffic-day",
        ),
        (
            &["measure", "startup"],
            "cargo-courier measure: `--out` is required",
        ),
        (
            &["measure", "startup", "a"],
            "cargo-courier measure: unexpected word `a`",
        ),
        (
            &["measure", "startup", "--out", "/a", "--runs", "0"],
            "cargo-courier measure: `--runs`: `0` is not a whole number above 0",
        ),
        (
            &["measure", "startup", "--out", "/"],
            "cargo-courier measure: `--out`: `/` is not empty",
        ),
        (
            &["measure", "startup", "--out", "/dev/null"],
            "cargo-courier measure: `--out`: `/dev/null` cannot be used: Not a directory (os \
             error 20)",
        ),
        (
            &["measure", "startup", "--out", "/a:b"],
            "cargo-courier measure: `--out`: `/a:b` has a `:`, which ends a folder name in `PATH`",
        ),
    ])
}

#[test]
fn a_command_without_a_home_folder_states_what_is_proved() -> io::Result<()> {
    let absent = Path::new("");
    for (words, code, stdout) in [
        (
            "send --to builder --text a",
            2,
            "REFUSED: find the settings folder: `HOME` is not set\n",
        ),
        (
            "send --key a",
            2,
            "REFUSED: cargo-courier does not handle --key; use send.py\n",
        ),
        ("send --text a", 2, ""),
        (
            "status --id 01900000-0000-7000-8000-00000000000a --to builder",
            5,
            "PENDING: find the settings folder: `HOME` is not set\n\
             SEND_ID: 01900000-0000-7000-8000-00000000000a\n\
             SEND_STATE: unknown\n",
        ),
        ("status --to builder", 2, ""),
        ("review", 3, ""),
    ] {
        let words: Vec<_> = words.split(' ').collect();
        let output = courier_with(&words, b"", &[("HOME", absent), ("CONF_DIR", absent)])?;
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        assert_eq!(String::from_utf8_lossy(&output.stdout), stdout);
    }
    Ok(())
}

#[test]
fn a_relative_xdg_folder_is_ignored() -> io::Result<()> {
    let home = TempDir::new()?;
    let socket = home.path().join(".local/state/cargo-courier/run/a/b");
    let call = json!({
        "session_id": "c-1",
        "tool_name": "SendMessage",
        "tool_input": { "to": format!("uds:{}", socket.display()), "message": "text" },
    });
    // A call to a socket outside the folder of the requests gets no decision.
    let output = courier_with(
        &["hook-check"],
        call.to_string().as_bytes(),
        &[
            ("HOME", home.path()),
            ("XDG_STATE_HOME", Path::new("state")),
            ("XDG_RUNTIME_DIR", Path::new("run")),
        ],
    )?;
    assert!(output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("\"deny\""),
        "{output:?}"
    );
    Ok(())
}

#[test]
fn the_zone_folder_of_the_environment_comes_first() -> io::Result<()> {
    let folder = TempDir::new()?;
    fs::write(folder.path().join("user_zone.conf"), "zone=UTC\n")?;
    fs::write(folder.path().join("UTC"), "not a zone")?;
    let output = courier_with(
        &["review"],
        b"",
        &[("CONF_DIR", folder.path()), ("TZDIR", folder.path())],
    )?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("user_zone.conf: zone: the file of the zone `UTC` cannot be used"),
        "{stderr}"
    );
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
