use std::path::Path;

use super::ToolEnd::Sandbox;
use super::ToolEnd::Status;
use super::check_status;
use super::result;
use super::toml_line;
use crate::call::LintMode::JudgeOnly;
use crate::call::LintMode::RepairAndJudge;
use crate::constants::PREFIX;
use crate::results::LintTool::Clippy;
use crate::results::LintTool::Mend;
use crate::results::LintTool::Rustfmt;
use crate::results::LintTool::Taplo;
use crate::workspace::Platform::Linux;
use crate::workspace::Platform::Macos;

#[test]
fn tool_results() {
    let toml =
        format!("{PREFIX} TOML check failed; files can be invalid or not properly formatted.\n");
    let mac = format!(
        "{toml}{PREFIX} taplo panicked; the macOS sandbox does this. Re-run the same command with the sandbox disabled.\n"
    );
    let linux = format!("{toml}{PREFIX} taplo panicked; this is a tooling failure.\n");
    for (tool, mode, platform, end, status, lines) in [
        (Taplo, RepairAndJudge, Linux, Status(0), 0, ""),
        (Taplo, RepairAndJudge, Linux, Status(1), 1, toml.as_str()),
        (Taplo, RepairAndJudge, Linux, Status(7), 7, toml.as_str()),
        (Taplo, RepairAndJudge, Linux, Status(101), 2, linux.as_str()),
        (Taplo, RepairAndJudge, Macos, Status(101), 3, mac.as_str()),
        (Rustfmt, RepairAndJudge, Linux, Status(7), 7, ""),
        (Clippy, RepairAndJudge, Linux, Status(101), 101, ""),
        (Mend, RepairAndJudge, Linux, Status(125), 125, ""),
        (Mend, RepairAndJudge, Linux, Status(137), 137, ""),
        (Mend, RepairAndJudge, Linux, Status(7), 1, ""),
        (Mend, RepairAndJudge, Macos, Sandbox, 1, ""),
        (Rustfmt, RepairAndJudge, Macos, Sandbox, 3, ""),
        (Taplo, RepairAndJudge, Macos, Sandbox, 3, toml.as_str()),
        (Clippy, RepairAndJudge, Macos, Sandbox, 3, ""),
        (Mend, JudgeOnly, Linux, Status(137), 1, ""),
        (Rustfmt, JudgeOnly, Linux, Status(7), 1, ""),
        (Taplo, JudgeOnly, Macos, Status(101), 1, toml.as_str()),
        (Clippy, JudgeOnly, Linux, Status(101), 1, ""),
        (Mend, JudgeOnly, Macos, Sandbox, 1, ""),
        (Rustfmt, JudgeOnly, Macos, Sandbox, 1, ""),
        (Taplo, JudgeOnly, Macos, Sandbox, 1, toml.as_str()),
        (Clippy, JudgeOnly, Macos, Sandbox, 1, ""),
    ] {
        let actual = result(tool, mode, platform, end);
        assert_eq!(
            (actual.status, actual.lines.as_str()),
            (status, lines),
            "{tool:?} {mode:?} {platform:?} {end:?}"
        );
    }
}

#[test]
fn check_all_tools() {
    for (ends, expected) in [([0, 0, 0, 0], 0), ([0, 7, 0, 0], 1), ([1, 0, 101, 0], 1)] {
        let results: Vec<_> = [Mend, Rustfmt, Taplo, Clippy]
            .into_iter()
            .zip(ends)
            .map(|(tool, status)| result(tool, JudgeOnly, Linux, Status(status)))
            .collect();
        assert_eq!(check_status(&results), expected, "{ends:?}");
    }
}

#[test]
fn toml_name() {
    assert_eq!(
        toml_line(Path::new("a b/one\ntwo\n.toml")),
        format!("{PREFIX} a b/one\\ntwo\\n.toml: TOML is invalid or not properly formatted.\n")
    );
}
