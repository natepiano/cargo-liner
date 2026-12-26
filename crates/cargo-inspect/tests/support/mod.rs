use std::fs;
use std::io;
use std::os::unix::fs::symlink;
use std::process::Command;

use tempfile::TempDir;

pub(super) const SETTINGS: &str = "CARGO_INSPECT_SETTINGS";

pub(super) fn inspect(dir: &TempDir) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_cargo-inspect"));
    command
        .current_dir(dir.path())
        .env_clear()
        .env("PATH", dir.path());
    command
}

pub(super) fn refusal(command: &mut Command, words: &[&str]) -> io::Result<String> {
    let output = command.args(words).output()?;
    assert_eq!(output.status.code(), Some(2), "{words:?}: {output:?}");
    assert!(output.stdout.is_empty(), "{words:?}: {output:?}");
    String::from_utf8(output.stderr).map_err(io::Error::other)
}

pub(super) fn tool_directory() -> io::Result<TempDir> {
    let dir = TempDir::new()?;
    let root = dir.path();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = ['a', 'b']\n",
    )?;
    // The shell reads Cargo's first argument as the script name.
    symlink("/bin/sh", root.join("cargo"))?;
    fs::write(
        root.join("metadata"),
        r#"printf '%s\n' "$0 $*" >> calls
printf '%s\n' '{
    "packages": [{
        "name": "a", "version": "1.0.0", "id": "a",
        "dependencies": [], "targets": [], "features": {}, "manifest_path": "/a/Cargo.toml"
    }, {
        "name": "b", "version": "1.0.0", "id": "b",
        "dependencies": [], "targets": [], "features": {}, "manifest_path": "/b/Cargo.toml"
    }],
    "workspace_members": ["a", "b"], "workspace_root": "/", "target_directory": "/target", "version": 1
}'
"#,
    )?;
    symlink("/bin/bash", root.join("bash"))?;
    let script = root.join("fake verify");
    fs::write(
        &script,
        r#"printf 'verify\n' >> calls
printf '%s\0' "$@"
printf '%s' "${CARGO_INSPECT_SETTINGS+the settings variable is set}" >&2
exit 37
"#,
    )?;
    let settings = root.join("settings.toml");
    fs::write(
        &settings,
        format!("verify_script = '{}'\n", script.display()),
    )?;
    Ok(dir)
}

pub(super) fn with_tools(dir: &TempDir) -> io::Result<Command> {
    fs::write(dir.path().join("calls"), "")?;
    let mut command = inspect(dir);
    command.env(SETTINGS, dir.path().join("settings.toml"));
    Ok(command)
}
