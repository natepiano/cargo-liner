//! Restore the inputs and the independent Python reply for one group.

use std::fs;
use std::io;
use std::path::Path;

use cargo_berth_test_support::FixtureCommand;

pub(crate) fn command(root: &Path, group: &str) -> io::Result<FixtureCommand> {
    build_config(root)?;
    let mut command = FixtureCommand::new("python3");
    command
        .args(["-I", "-B", "-S"])
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/fixed.py"))
        .arg(root)
        .arg(group);
    Ok(command)
}

/// Give the child separate build and temporary folders inside the fixture.
fn build_config(root: &Path) -> io::Result<()> {
    let build = root.join("build");
    let config = root.join("home/.claude/config");
    fs::create_dir_all(&build)?;
    fs::create_dir_all(root.join("temp"))?;
    fs::create_dir_all(&config)?;
    fs::write(
        config.join("build_folders.conf"),
        format!("roots.build={}\n", build.display()),
    )
}
