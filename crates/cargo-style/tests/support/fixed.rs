//! Restore the inputs and the independent Python reply for one group.

use std::env;
use std::fs;
use std::io;
use std::path::Path;
use std::path::PathBuf;

use cargo_berth_test_support::FixtureCommand;

pub(crate) fn command(root: &Path, group: &str) -> io::Result<FixtureCommand> {
    build_config(&root.join("home/.claude/config"))?;
    let mut command = FixtureCommand::new("python3");
    command
        .args(["-I", "-B"])
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/fixed.py"))
        .arg(root)
        .arg(group);
    Ok(command)
}

/// Keep the host build settings when a fixture replaces HOME or `CONF_DIR`.
pub(crate) fn build_config(directory: &Path) -> io::Result<()> {
    let home = dirs::home_dir().ok_or_else(|| io::Error::other("missing home"))?;
    let source = env::var_os("CONF_DIR")
        .filter(|path| !path.is_empty())
        .map_or_else(|| home.join(".claude/config"), PathBuf::from);
    // Resolve home paths before the child uses its private HOME.
    let settings = fs::read_to_string(source.join("build_folders.conf"))?;
    let expanded = settings.replace("~/", &format!("{}/", home.display()));
    fs::create_dir_all(directory)?;
    fs::write(directory.join("build_folders.conf"), expanded)
}
