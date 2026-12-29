//! Prepare a next command for a restored fixture.

#[path = "search.rs"]
mod search;

use std::path::Path;
use std::process::Command;

use super::TestResult;

pub(super) fn prepare(
    command: &mut Command,
    root: &Path,
    directory: &Path,
    unit: &str,
) -> TestResult<()> {
    command
        .current_dir(directory)
        .env("PATH", search::path()?)
        .env("HOME", root.join("home"))
        .env("CONF_DIR", root.join("home/.claude/config"))
        .env("TMPDIR", root.join("temp"))
        .env("XDG_CONFIG_HOME", root.join("xdg-config"))
        .env("SHOWRUNNER_STATE_DIR", directory.join("showrunners"))
        .env("STYLE_HISTORY_NATE_STYLE_DIR", root.join("global-rules"))
        .env("STAFF_FILE", root.join("staff.json"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args(["next", "--repo"])
        .arg(directory.join("repo"))
        .arg("--ledger")
        .arg(directory.join("ledger.sqlite"))
        .args(["--unit", unit, "--state"])
        .arg(directory.join("state.json"));
    Ok(())
}
