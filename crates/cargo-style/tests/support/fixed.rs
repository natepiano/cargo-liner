//! Restore the inputs and the independent Python reply for one group.

use std::fs;
use std::io;
use std::path::Path;
use std::process::Command;

pub(crate) struct Fixture<'a> {
    pub(crate) group: &'a str,
    pub(crate) names: &'a [&'a str],
}

impl<'a, T: AsRef<str> + ?Sized> From<&'a T> for Fixture<'a> {
    fn from(group: &'a T) -> Self {
        Self {
            group: group.as_ref(),
            names: &[],
        }
    }
}

pub(crate) fn command<'a>(root: &Path, fixture: impl Into<Fixture<'a>>) -> io::Result<Command> {
    let fixture = fixture.into();
    build_config(root)?;
    let mut command = Command::new("python3");
    command
        .args(["-I", "-B", "-S"])
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/fixed.py"))
        .arg(root)
        .arg(fixture.group)
        .args(fixture.names);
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
