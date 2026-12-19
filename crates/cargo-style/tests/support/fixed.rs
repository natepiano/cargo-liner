//! Restore the inputs and the independent Python reply for one group.

use std::path::Path;

use cargo_berth_test_support::FixtureCommand;

pub(crate) fn command(root: &Path, group: &str) -> FixtureCommand {
    let mut command = FixtureCommand::new("python3");
    command
        .args(["-I", "-B"])
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/fixed.py"))
        .arg(root)
        .arg(group);
    command
}
