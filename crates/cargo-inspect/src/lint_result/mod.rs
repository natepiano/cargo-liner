mod tests;
use std::fmt::Write;
use std::path::Path;

use crate::call::LintMode;
use crate::constants::LOST_TOKEN;
use crate::constants::PREFIX;
use crate::constants::REFUSAL_STATUS;
use crate::constants::SANDBOX_ERROR;
use crate::constants::SIGNAL_STATUS;
use crate::results::LintTool;
use crate::workspace::Platform;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ToolEnd {
    Status(u8),
    Sandbox,
}
#[derive(Debug, PartialEq, Eq)]
pub(super) struct LintResult {
    pub(super) status: u8,
    pub(super) lines:  String,
}
pub(super) fn result(
    tool: LintTool,
    mode: LintMode,
    platform: Platform,
    end: ToolEnd,
) -> LintResult {
    const KILLED: u8 = SIGNAL_STATUS + 9;
    let code = match end {
        ToolEnd::Status(status) => status,
        ToolEnd::Sandbox => SANDBOX_ERROR,
    };
    let mut lines = String::new();
    if tool == LintTool::Taplo && code != 0 {
        let _ = writeln!(
            lines,
            "{PREFIX} TOML check failed; files can be invalid or not properly formatted."
        );
    }
    let status = match (mode, tool, code) {
        (_, _, 0) => 0,
        (LintMode::JudgeOnly, _, _) => 1,
        (_, LintTool::Mend, LOST_TOKEN | KILLED) => code,
        (_, LintTool::Mend, _) => 1,
        (_, LintTool::Taplo, 101) => match platform {
            Platform::Macos => {
                let _ = writeln!(
                    lines,
                    "{PREFIX} taplo panicked; the macOS sandbox does this. Re-run the same command with the sandbox disabled."
                );
                SANDBOX_ERROR
            },
            Platform::Linux => {
                let _ = writeln!(lines, "{PREFIX} taplo panicked; this is a tooling failure.");
                REFUSAL_STATUS
            },
        },
        _ => code,
    };
    LintResult { status, lines }
}

pub(super) fn check_status(results: &[LintResult]) -> u8 {
    u8::from(results.iter().any(|tool| tool.status != 0))
}

pub(super) fn toml_line(path: &Path) -> String {
    let name = path.to_string_lossy().replace('\n', "\\n");
    format!("{PREFIX} {name}: TOML is invalid or not properly formatted.\n")
}
