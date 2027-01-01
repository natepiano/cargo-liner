//! Run one test in a child process with the slow log limit set to zero.

use std::env;
use std::process::Command;

use super::CommandDeadlineExt as _;
use super::constants::GIT_CONFIG_COUNT_ENVIRONMENT;
use super::constants::GIT_CONFIG_PARAMETERS_ENVIRONMENT;
use super::constants::GIT_INHERITED_READ_ENVIRONMENT;
use super::constants::GIT_REPOSITORY_ENVIRONMENT;
use super::constants::UNCERTAIN_ENVIRONMENT;
use super::constants::UNCERTAIN_LOG_ENVIRONMENT;
use super::fixture::FixtureResult;
use crate::constants::SLOW_LOG_LIMIT_ENVIRONMENT;

const CHILD: &str = "CARGO_BERTH_SAVED_LOG_TEST";

// Set the limit in a separate process so other tests keep their own limit.
pub(super) fn with_slow_logs(name: &str, check: impl FnOnce() -> FixtureResult) -> FixtureResult {
    if env::var(CHILD).as_deref() == Ok(name) {
        return check();
    }
    run_child(name, |_| {})
}

pub(super) fn run_child(name: &str, configure: impl FnOnce(&mut Command)) -> FixtureResult {
    let mut command = Command::new(env::current_exe()?);
    #[cfg(target_os = "macos")]
    {
        // Use the Git binary of the active developer tools instead of the launcher.
        let git = Command::new("xcrun")
            .args(["--find", "git"])
            .bounded_output()?;
        assert!(git.status.success(), "{git:?}");
        let path = String::from_utf8(git.stdout)?;
        let (directory, _) = path.trim().rsplit_once('/').ok_or("Git directory")?;
        command.env("PATH", format!("{directory}:{}", env::var("PATH")?));
    }
    for variable in GIT_REPOSITORY_ENVIRONMENT
        .into_iter()
        .chain(GIT_INHERITED_READ_ENVIRONMENT)
        .chain(UNCERTAIN_ENVIRONMENT)
        .chain(UNCERTAIN_LOG_ENVIRONMENT)
        .chain([
            GIT_CONFIG_COUNT_ENVIRONMENT,
            GIT_CONFIG_PARAMETERS_ENVIRONMENT,
            "GIT_DEFAULT_HASH",
            "GIT_DEFAULT_REF_FORMAT",
        ])
    {
        command.env_remove(variable);
    }
    configure(&mut command);
    let output = command
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args([name, "--nocapture"])
        .env(CHILD, name)
        .env(SLOW_LOG_LIMIT_ENVIRONMENT, "0")
        .bounded_output()?;
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("running 1 test"));
    Ok(())
}
