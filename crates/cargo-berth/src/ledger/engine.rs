//! Prepare the shared ledger before a command starts its gate deadline.

use std::fs;
use std::fs::TryLockError;
use std::path::Path;

use super::Ledger;
use super::WorktreeContext;
use super::constants::FOLD_FORMAT_VERSION;
use super::lock::FileLock;
use super::publication;
use super::replay_checkpoint::PreparationWait;
use crate::config::BerthConfig;
use crate::config::Enrollment;
use crate::gate::install;
use crate::gate::install::ManagedHookInstallation;
use crate::gate_timing::GateStep;
use crate::slow_call;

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

/// How the preparation of the ledger for one hook ended.
pub(crate) enum HookPreparation {
    /// The hook can load the ledger. Its own load reports an unreadable ledger.
    Ready,
    /// The hook did not get a lock that it needs inside its time limit.
    Stopped,
}

/// Prepare the ledger and its saved state inside the time limit of this hook.
pub(crate) fn prepare_for_hook(context: &WorktreeContext) -> HookPreparation {
    prepare_once(context, refresh);
    if !Ledger::has_stopped_hook() {
        Ledger::prepare_saved_state_for_hook(context);
    }
    if Ledger::has_stopped_hook() {
        HookPreparation::Stopped
    } else {
        HookPreparation::Ready
    }
}

fn prepare_once(
    context: &WorktreeContext,
    refresh_engine: impl FnOnce(&WorktreeContext) -> Option<()>,
) {
    let _step = GateStep::EnginePreparation.enter();
    let directory = context.ledger_directory();
    slow_call::remember_directory(&directory);
    let expected = version();
    let current =
        || fs::read(directory.join(VERSION_FILE)).is_ok_and(|bytes| bytes == expected.as_bytes());
    if current() {
        return;
    }
    // The directory survives journal replacement. Required replay takes the journal
    // lock itself, so we cannot hold that lock across replay and hook installation.
    let Ok(directory_file) = fs::File::open(&directory) else {
        return;
    };
    let wait = PreparationWait::for_this_process();
    let locked = match directory_file.try_lock() {
        Ok(()) => Ok(FileLock::Locked(directory_file)),
        // The lock holder updates the engine. A hook needs only a usable checkpoint.
        Err(TryLockError::WouldBlock)
            if matches!(wait, PreparationWait::Until(_)) && has_usable_checkpoint(context) =>
        {
            return;
        },
        Err(_) => {
            let _step = GateStep::EngineLockWait.enter();
            wait.lock(directory_file)
        },
    };
    // Keep the lock until the version is recorded.
    let Ok(FileLock::Locked(_lock)) = locked else {
        return;
    };
    if !current() && refresh_engine(context).is_some() {
        record(&directory, &expected);
    }
}

fn has_usable_checkpoint(context: &WorktreeContext) -> bool {
    Ledger::open_from_discovered_worktree(context)
        .and_then(|ledger| ledger.has_usable_checkpoint())
        .unwrap_or(false)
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
    use crate::ledger::constants::REPLAY_CHECKPOINT_FILE_NAME;
    use crate::ledger::journal;
    use crate::ledger::journal::Journal;
    use crate::ledger::replay_checkpoint;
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

    /// The version of such a repository is never recorded, so each hook prepares the ledger.
    #[test]
    fn a_repository_with_an_unverified_hook_loads_its_saved_state_once()
    -> Result<(), Box<dyn Error>> {
        let repository = test_support::scratch_repository();
        let root = repository.path();
        Ledger::initialize(root)?;
        let repo_instance_id = Ledger::open(root)?.repository_identity()?;
        let mut events = journal::settled_history_events()?;
        for event in &mut events {
            event.actor.repository = repo_instance_id;
        }
        let context = WorktreeContext::discover(root)?;
        Journal::open_existing(&context.journal_path())?.append_events(&events)?;
        fs::create_dir_all(root.join(".git/hooks"))?;
        fs::write(root.join(".git/hooks/post-commit"), "user hook")?;

        prepare(root);
        let directory = context.ledger_directory();
        let saved = fs::read(directory.join(REPLAY_CHECKPOINT_FILE_NAME))?;
        let ((), decodes) = replay_checkpoint::count_checkpoint_decodes(|| prepare(root));
        assert_eq!(decodes, 0);
        assert_eq!(
            fs::read(directory.join(REPLAY_CHECKPOINT_FILE_NAME))?,
            saved
        );
        assert!(!directory.join(VERSION_FILE).exists());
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
