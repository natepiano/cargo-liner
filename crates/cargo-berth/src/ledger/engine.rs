//! Prepare the shared ledger before a command starts its gate timer.

use std::fs;
use std::path::Path;

use super::Ledger;
use super::WorktreeContext;
use super::constants::FOLD_FORMAT_VERSION;
use super::publication;
use crate::config::BerthConfig;
use crate::config::Enrollment;
use crate::gate::install;
use crate::gate::install::ManagedHookInstallation;

const VERSION_FILE: &str = "engine-version";

fn version() -> String {
    format!(
        "{}-{FOLD_FORMAT_VERSION}-{}",
        env!("CARGO_PKG_VERSION"),
        install::engine_fingerprint()
    )
}

/// A failure leaves the command in control of its usual diagnostics and exit status.
pub(crate) fn prepare(directory: &Path) {
    if let Ok(context) = WorktreeContext::discover(directory) {
        prepare_once(&context, refresh);
    }
}

fn prepare_once(
    context: &WorktreeContext,
    refresh_engine: impl FnOnce(&WorktreeContext) -> Option<()>,
) {
    let directory = context.ledger_directory();
    let expected = version();
    let current =
        || fs::read(directory.join(VERSION_FILE)).is_ok_and(|bytes| bytes == expected.as_bytes());
    if current() {
        return;
    }
    // The directory survives journal replacement. Required replay takes the journal
    // lock itself, so we cannot hold that lock across replay and hook installation.
    let Ok(lock) = fs::File::open(&directory) else {
        return;
    };
    if lock.lock().is_ok() && !current() && refresh_engine(context).is_some() {
        record(&directory, &expected);
    }
}

fn refresh(context: &WorktreeContext) -> Option<()> {
    let Enrollment::Enrolled(config) = BerthConfig::read(&context.configuration_lookup()).ok()?
    else {
        return None;
    };
    let ledger = Ledger::open_from_discovered_worktree(context).ok()?;
    ledger.prepare_engine_checkpoint().ok()?;
    let installations = install::refresh_scripts(
        context.common_git_directory(),
        context.repository_root(),
        &format!("refs/heads/{}", config.trunk),
    )?;
    install::verified(&installations).then_some(())
}

/// Plain init already performed the required replay.
pub(crate) fn record_installation(
    context: &WorktreeContext,
    installations: &[ManagedHookInstallation],
) {
    if install::verified(installations) {
        record(&context.ledger_directory(), &version());
    }
}

fn record(directory: &Path, expected: &str) {
    let temporary = directory.join(format!("{VERSION_FILE}.{}.tmp", uuid::Uuid::now_v7()));
    let _ = publication::replace(
        directory,
        &directory.join(VERSION_FILE),
        &temporary,
        expected.as_bytes(),
    );
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fs;
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering;
    use std::thread;

    use cargo_berth_test_support::CommandDeadlineExt as _;
    use cargo_berth_test_support::fixture_git_command;

    use super::Ledger;
    use super::VERSION_FILE;
    use super::WorktreeContext;
    use super::prepare;
    use super::prepare_once;
    use super::refresh;
    use super::version;
    use crate::ledger::test_support;

    #[test]
    fn concurrent_worktrees_prepare_once_after_a_change() -> Result<(), Box<dyn Error>> {
        let repository = test_support::scratch_repository();
        let root = repository.path();
        let _ = test_support::claim_base(root);
        let parent = tempfile::tempdir()?;
        let linked = parent.path().join("linked");
        assert!(
            fixture_git_command()
                .current_dir(root)
                .args([
                    "-c",
                    "core.hooksPath=/dev/null",
                    "worktree",
                    "add",
                    "--quiet",
                    "--detach"
                ])
                .arg(&linked)
                .bounded_status()?
                .success()
        );
        Ledger::initialize(root)?;
        let main = WorktreeContext::discover(root)?;
        let sibling = WorktreeContext::discover(&linked)?;
        let marker = main.ledger_directory().join(VERSION_FILE);
        fs::write(&marker, "previous")?;
        let attempts = AtomicUsize::new(0);
        let run = |context: &WorktreeContext| {
            prepare_once(context, |worktree| {
                attempts.fetch_add(1, Ordering::Relaxed);
                refresh(worktree)
            });
        };
        thread::scope(|scope| {
            scope.spawn(|| run(&main));
            run(&sibling);
        });
        assert_eq!(attempts.load(Ordering::Relaxed), 1);
        assert_eq!(fs::read_to_string(marker)?, version());
        Ok(())
    }

    #[test]
    fn failed_verification_retries_on_the_next_call() -> Result<(), Box<dyn Error>> {
        let repository = test_support::scratch_repository();
        let root = repository.path();
        Ledger::initialize(root)?;
        let marker = root.join(".git/cargo-berth").join(VERSION_FILE);
        let hook = root.join(".git/hooks/post-commit");
        fs::create_dir_all(root.join(".git/hooks"))?;
        fs::write(&hook, "user hook")?;
        prepare(root);
        assert!(!marker.exists());
        assert_eq!(fs::read_to_string(&hook)?, "user hook");
        fs::remove_file(hook)?;
        prepare(root);
        assert_eq!(fs::read_to_string(marker)?, version());
        Ok(())
    }

    #[test]
    fn engine_change_replaces_an_old_post_commit() -> Result<(), Box<dyn Error>> {
        let repository = test_support::scratch_repository();
        let root = repository.path();
        Ledger::initialize(root)?;
        prepare(root);
        let hook = root.join(".git/hooks/post-commit");
        let current = fs::read(&hook)?;
        fs::write(
            &hook,
            "#!/bin/sh\n# cargo-berth managed hook: post-commit\nexit 0\n",
        )?;
        fs::write(root.join(".git/cargo-berth").join(VERSION_FILE), "previous")?;
        prepare(root);
        assert_eq!(fs::read(hook)?, current);
        Ok(())
    }

    #[test]
    fn matching_version_skips_preparation() -> Result<(), Box<dyn Error>> {
        let repository = test_support::scratch_repository();
        Ledger::initialize(repository.path())?;
        let context = WorktreeContext::discover(repository.path())?;
        fs::write(context.ledger_directory().join(VERSION_FILE), version())?;
        let mut called = false;
        prepare_once(&context, |_| {
            called = true;
            None
        });
        assert!(!called);
        Ok(())
    }
}
