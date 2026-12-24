//! Launch a shell command in a supplied directory.

use std::io::Result;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;

#[cfg(not(windows))]
use crate::constants::ENVRC;

/// The environment that the shell command receives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellEnvironment {
    /// Use the environment of the process that launches the shell.
    Inherited,
    /// Use `direnv exec` to load the project environment.
    #[cfg(not(windows))]
    Direnv,
}

/// Spawn a command through the platform shell with child output suppressed.
///
/// # Errors
/// Returns the I/O error when spawning the shell fails.
pub fn spawn_shell_command(command: &str, cwd: &Path) -> Result<()> {
    let mut process = if cfg!(windows) {
        let mut process = std::process::Command::new("cmd");
        process.arg("/C").arg(command);
        process
    } else {
        let mut process = std::process::Command::new("sh");
        process.arg("-c").arg(command);
        process
    };
    process
        .current_dir(cwd)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
}

/// Build a shell command with Windows `cmd /C`.
///
/// `cmd` strips the outer quotes from `raw_arg` and preserves inner quotes.
/// The inner quotes protect arguments such as paths with spaces.
#[cfg(windows)]
#[must_use]
pub fn build_shell_command(command_line: &str, environment: ShellEnvironment, _: &Path) -> Command {
    match environment {
        ShellEnvironment::Inherited => {
            let mut shell = Command::new("cmd");
            shell.raw_arg(format!("/C \"{command_line}\""));
            shell
        },
    }
}

/// Build a command with `/bin/sh -c` on platforms other than Windows.
///
/// `Direnv` supplies project dependencies such as pkg-config and library paths.
/// The launching environment can differ from the project environment.
#[cfg(not(windows))]
#[must_use]
pub fn build_shell_command(
    command_line: &str,
    environment: ShellEnvironment,
    project_root: &Path,
) -> Command {
    match environment {
        ShellEnvironment::Direnv => {
            let mut direnv = Command::new("direnv");
            direnv
                .arg("exec")
                .arg(project_root)
                .arg("/bin/sh")
                .arg("-c")
                .arg(command_line);
            direnv
        },
        ShellEnvironment::Inherited => {
            let mut shell = Command::new("/bin/sh");
            shell.arg("-c").arg(command_line);
            shell
        },
    }
}

/// Use the inherited environment because Windows `cmd` has no direnv wrapper.
#[cfg(windows)]
#[must_use]
pub const fn shell_environment(_: &Path) -> ShellEnvironment { ShellEnvironment::Inherited }

/// Select direnv when `project_root/.envrc` is a file.
#[cfg(not(windows))]
#[must_use]
pub fn shell_environment(project_root: &Path) -> ShellEnvironment {
    if project_root.join(ENVRC).is_file() {
        ShellEnvironment::Direnv
    } else {
        ShellEnvironment::Inherited
    }
}

/// Read the constructed `Command` to display its program and arguments in order.
#[must_use]
pub fn shell_command_display(command_line: &str, project_root: &Path) -> String {
    let shell = build_shell_command(command_line, shell_environment(project_root), project_root);
    std::iter::once(shell.get_program())
        .chain(shell.get_args())
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Quote a path as one shell argument with single quotes.
#[must_use]
pub fn shell_escape_path(path: &Path) -> String {
    let path = path.to_string_lossy();
    if path.is_empty() {
        return "''".to_string();
    }
    format!("'{}'", path.replace('\'', "'\\''"))
}

#[cfg(all(test, not(windows)))]
#[expect(clippy::expect_used, reason = "fixture creation must succeed")]
mod tests {
    use super::ShellEnvironment;
    use super::shell_environment;
    use crate::constants::ENVRC;

    #[test]
    fn shell_environment_selects_inherited_or_direnv() {
        let project_dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            shell_environment(project_dir.path()),
            ShellEnvironment::Inherited
        );
        std::fs::write(project_dir.path().join(ENVRC), "exit 1\n").expect("write .envrc");
        assert_eq!(
            shell_environment(project_dir.path()),
            ShellEnvironment::Direnv
        );
    }
}
