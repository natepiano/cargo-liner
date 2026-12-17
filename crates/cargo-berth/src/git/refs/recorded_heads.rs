//! Keep both commits reachable until the journal confirms a change of HEAD.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::Path;
use std::sync::OnceLock;

use gix::lock::acquire::Fail;
use gix::refs::Target;
use gix::refs::transaction::Change;
use gix::refs::transaction::PreviousValue;
use gix::refs::transaction::RefEdit;
use gix::refs::transaction::RefLog;

use super::CommitAvailability;
use super::GIT_FOR_EACH_REF_COMMAND;
use super::GitError;
use super::GitObjectId;
use super::GitOutputSource;
use super::OperationObjectReader;
use super::RepositoryRead;
use super::ReservationId;
use super::RetentionMaintenance;
use super::apply_transaction_with_policy;
use super::command;
use super::command::GitHookExecutionPolicy;
use super::read;
use crate::ledger::ClaimHeadSnapshot;
use crate::ledger::JournalEvent;
use crate::ledger::JournalOperation;
use crate::ledger::LedgerError;
use crate::reservation::KeptWork;
use crate::reservation::KeptWorkRelease;
use crate::reservation::ReleaseDisposition;
use crate::reservation::ReservationLifecycle;
use crate::reservation::RetainedReservationSet;
use crate::reservation::phase_boundary;

/// Install handlers once before the first in-process reference edit.
/// Our handler preserves ignored signals because the gix signals feature does not.
#[allow(unsafe_code, reason = "POSIX signal handlers require libc")]
fn install_lock_cleanup() -> std::io::Result<()> {
    extern "C" fn terminate(signal: libc::c_int) {
        gix::tempfile::registry::cleanup_tempfiles_signal_safe();
        // SAFETY: raise is signal-safe. SA_RESETHAND restored the default action.
        unsafe {
            libc::raise(signal);
        }
    }

    // Initialize the registry outside the handler while it is still empty.
    gix::tempfile::registry::cleanup_tempfiles();
    for signal in [libc::SIGHUP, libc::SIGINT, libc::SIGQUIT, libc::SIGTERM] {
        // SAFETY: Both structures have valid storage. Set the mask and handler
        // before registration. Preserve inherited signal dispositions.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(signal, std::ptr::null(), &raw mut action) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if action.sa_sigaction != libc::SIG_DFL {
                continue;
            }
            action.sa_sigaction = terminate as *const () as libc::sighandler_t;
            action.sa_flags = libc::SA_RESETHAND;
            libc::sigfillset(&raw mut action.sa_mask);
            if libc::sigaction(signal, &raw const action, std::ptr::null_mut()) != 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
    }
    Ok(())
}

thread_local! {
    static HEAD_WARNINGS: std::cell::RefCell<Option<Vec<String>>> = const { std::cell::RefCell::new(None) };
}

/// `SessionStart` includes missing commits in its stdout response.
pub(crate) fn capture_head_warnings<T>(read: impl FnOnce() -> T) -> (T, Vec<String>) {
    let previous = HEAD_WARNINGS.replace(Some(Vec::new()));
    let result = read();
    (result, HEAD_WARNINGS.replace(previous).unwrap_or_default())
}

fn warn_missing_head(message: String) {
    HEAD_WARNINGS.with_borrow_mut(|warnings| match warnings {
        Some(messages) => {
            if !messages.contains(&message) {
                messages.push(message);
            }
        },
        None => {
            let _ = writeln!(std::io::stderr().lock(), "{message}");
        },
    });
}

const PREFIX: &str = "refs/cargo-berth/heads/";

fn name(id: ReservationId, tip: &GitObjectId) -> String { format!("{PREFIX}{id}/{tip}") }

// The release check uses the recorded HEAD when the holder cannot supply a kept tip.
const fn needs_head(lifecycle: &ReservationLifecycle) -> bool {
    match lifecycle {
        ReservationLifecycle::Active | ReservationLifecycle::Outstanding { .. } => true,
        ReservationLifecycle::Released { disposition } => matches!(
            disposition,
            ReleaseDisposition::KeptOnBranch(KeptWorkRelease {
                work: KeptWork::Unknown,
                ..
            })
        ),
    }
}

fn write_error(root: &Path, reference: String, error: GitError) -> LedgerError {
    let error = match error {
        GitError::LockRefused(lock) => GitError::RecordedHeadUpdateBlocked(lock),
        other => other,
    };
    LedgerError::reference("write the recorded HEAD reference", root, reference, error)
}

/// Keep first touches and post-commit observations within their Git process limits.
fn edit_heads(root: &Path, changes: &[(&str, Option<&GitObjectId>)]) -> Result<(), GitError> {
    static CLEANUP_READY: OnceLock<bool> = OnceLock::new();
    let git_edit = || {
        let mut input = String::new();
        for (reference, tip) in changes {
            input.push_str("option no-deref\n");
            let _ = match tip {
                Some(id) => writeln!(input, "update {reference} {id}"),
                None => writeln!(input, "delete {reference}"),
            };
        }
        apply_transaction_with_policy(
            root,
            &input,
            GitHookExecutionPolicy::DeferrableRetentionMaintenance,
        )
    };
    let repository = match read::open(root)? {
        RepositoryRead::InProcess(repository) => repository,
        RepositoryRead::GitRequired(reason) => return reason.execute(git_edit),
    };
    if !*CLEANUP_READY.get_or_init(|| install_lock_cleanup().is_ok()) {
        return git_edit();
    }
    let mut edits = Vec::with_capacity(changes.len());
    for &(reference, tip) in changes {
        let name = reference
            .try_into()
            .map_err(|error| read::failure(root, "parse recorded HEAD reference", error))?;
        let change = if let Some(tip) = tip {
            let id = gix::ObjectId::from_hex(tip.to_string().as_bytes())
                .map_err(|error| read::failure(root, "parse recorded HEAD", error))?;
            // Unlike git update-ref, gix can create a ref to a missing object.
            repository
                .find_commit(id)
                .map_err(|error| read::failure(root, "verify recorded HEAD", error))?;
            Change::Update {
                log:      gix::refs::transaction::LogChange::default(),
                expected: PreviousValue::Any,
                new:      Target::Object(id),
            }
        } else {
            Change::Delete {
                expected: PreviousValue::Any,
                log:      RefLog::AndReference,
            }
        };
        edits.push(RefEdit::new(name, change));
    }
    // Use the same transaction as edit_references with zero wait for both locks.
    // Git can still write a loose ref when another writer holds packed-refs.lock.
    // Git retries the whole batch. Its diagnostic suffices if both attempts fail.
    let edit = || -> gix::Result<()> {
        let committer = repository.committer().transpose()?;
        repository
            .refs
            .transaction()
            .prepare(edits, Fail::Immediately, Fail::Immediately)?
            .commit(committer)?;
        Ok(())
    };
    edit().or_else(|_| git_edit())
}

/// Protect a new claim before either claim path appends it.
pub(crate) fn protect_claim(root: &Path, operation: &JournalOperation) -> Result<(), LedgerError> {
    if let JournalOperation::Claim {
        reservation_id,
        head_snapshot,
        ..
    } = operation
    {
        let (ClaimHeadSnapshot::Branch { head, .. } | ClaimHeadSnapshot::Detached { head }) =
            head_snapshot;
        protect_head(root, *reservation_id, head.as_ref())?;
    }
    Ok(())
}

fn protect_head(root: &Path, id: ReservationId, tip: &GitObjectId) -> Result<(), LedgerError> {
    let reference = name(id, tip);
    edit_heads(root, &[(&reference, Some(tip))])
        .map_err(|error| write_error(root, reference, error))
}

/// Replay stopped before it could identify all the new tips. Keep every existing ref.
pub(crate) fn protect_batch_heads(root: &Path, events: &[JournalEvent]) -> Result<(), LedgerError> {
    for event in events {
        match &event.operation {
            JournalOperation::HolderMergeExtentObserved {
                extent,
                reservations,
            } => {
                if let Some(key) = extent.last_observed_key() {
                    for observed in reservations.as_slice() {
                        protect_head(root, observed.reservation_id, &key.head)?;
                    }
                }
            },
            operation => protect_claim(root, operation)?,
        }
    }
    Ok(())
}

/// Read loose and packed refs in one pass.
fn current(root: &Path) -> Result<BTreeMap<String, String>, GitError> {
    let repository = match read::open(root)? {
        RepositoryRead::InProcess(repository) => repository,
        RepositoryRead::GitRequired(reason) => {
            return reason.execute(|| {
                let output = command::git_output(
                    root,
                    [
                        GIT_FOR_EACH_REF_COMMAND,
                        "--format=%(refname) %(objectname)",
                        PREFIX,
                    ],
                )
                .map_err(GitError::Io)?;
                if !output.status.success() {
                    return Err(GitError::CommandFailed {
                        command: GIT_FOR_EACH_REF_COMMAND,
                        stderr:  String::from_utf8_lossy(&output.stderr).trim().to_owned(),
                    });
                }
                Ok(GitOutputSource::Command(GIT_FOR_EACH_REF_COMMAND, root)
                    .text(output.stdout)?
                    .lines()
                    .filter_map(|line| line.split_once(' '))
                    .map(|(reference, tip)| (reference.to_owned(), tip.to_owned()))
                    .collect())
            });
        },
    };
    let refs = repository
        .references()
        .map_err(|error| read::failure(root, "open retention references", error))?;
    let mut current = BTreeMap::new();
    for entry in refs
        .prefixed(PREFIX)
        .map_err(|error| read::failure(root, "list retention references", error))?
    {
        let reference =
            entry.map_err(|error| read::failure(root, "read retention reference", error))?;
        if let Some(id) = reference.try_id() {
            current.insert(reference.name().as_bstr().to_string(), id.to_string());
        }
    }
    Ok(current)
}

/// Defer deletion until the journal confirms the replacement or release.
#[derive(Default)]
pub(crate) struct RetireHeads {
    stale: Vec<String>,
}

impl RetireHeads {
    /// Repair old claims and protect new observations under the ledger lock.
    pub(crate) fn prepare(
        root: &Path,
        before: &RetainedReservationSet,
        after: &RetainedReservationSet,
    ) -> Result<Self, LedgerError> {
        let mut stale = current(root).map_err(|error| {
            LedgerError::reference(
                "read recorded HEAD references under",
                root,
                PREFIX.to_owned(),
                error,
            )
        })?;
        let mut updates = Vec::new();
        let mut repairs = Vec::new();
        for reservation in after.iter() {
            if !needs_head(reservation.lifecycle()) {
                continue;
            }
            let id = reservation.id();
            let tip = phase_boundary::recorded_claim_tip(reservation);
            let reference = name(id, tip);
            if stale.remove(&reference).as_ref() == Some(&tip.to_string()) {
                continue;
            }
            repairs.push((id, reference, tip));
        }
        let tips = repairs
            .iter()
            .map(|(_, _, tip)| (*tip).clone())
            .collect::<Vec<_>>();
        let availability = OperationObjectReader::new(root)
            .commit_availability(&tips)
            .map_err(|error| {
                LedgerError::reference(
                    "check commits for recorded HEAD references under",
                    root,
                    PREFIX.to_owned(),
                    error,
                )
            })?;
        for ((id, reference, tip), status) in repairs.into_iter().zip(availability) {
            // Git must accept every new tip before the append.
            if matches!(status, CommitAvailability::ObjectUnknown)
                && before
                    .reservation(id)
                    .is_ok_and(|old| phase_boundary::recorded_claim_tip(old) == tip)
            {
                warn_missing_head(format!(
                    "Reservation {id} cannot retain its recorded HEAD {tip} because the commit is missing. If the holder's worktree and branch are both gone, the holder's owner can run `cargo-berth resolve {id} --retire-orphan --why <why>`."
                ));
                continue;
            }
            updates.push((reference, tip));
        }
        if !updates.is_empty() {
            let changes = updates
                .iter()
                .map(|(reference, tip)| (reference.as_str(), Some(*tip)))
                .collect::<Vec<_>>();
            if let Err(error) = edit_heads(root, &changes) {
                let names = updates
                    .iter()
                    .map(|(reference, _)| reference.as_str())
                    .collect::<Vec<_>>();
                return Err(write_error(root, names.join(", "), error));
            }
        }
        let mut retire = Self::default();
        for reference in stale.keys() {
            let Some((id, tip)) = reference
                .strip_prefix(PREFIX)
                .and_then(|suffix| suffix.split_once('/'))
            else {
                continue;
            };
            if id.parse::<ReservationId>().is_err() || tip.parse::<GitObjectId>().is_err() {
                continue;
            }
            retire.stale.push(reference.clone());
        }
        Ok(retire)
    }

    /// A failed deletion leaves the commit safe until the next reconciliation.
    pub(crate) fn finish(self, root: &Path) -> RetentionMaintenance { self.delete(root, true) }

    fn delete(self, root: &Path, reconciliation: bool) -> RetentionMaintenance {
        if self.stale.is_empty() {
            return RetentionMaintenance::Completed;
        }
        let deletes = self
            .stale
            .iter()
            .map(|reference| (reference.as_str(), None))
            .collect::<Vec<_>>();
        if let Err(error) = edit_heads(root, &deletes) {
            if reconciliation && let GitError::LockRefused(lock) = error {
                return RetentionMaintenance::defer_deletion(self.stale, lock);
            }
            let failure = LedgerError::reference(
                "remove the recorded HEAD reference",
                root,
                self.stale.join(", "),
                error,
            );
            let _ = writeln!(
                std::io::stderr().lock(),
                "{failure}. The next reconciliation will retry the deletion."
            );
        }
        RetentionMaintenance::Completed
    }
}

/// Remove the ref when the release no longer needs the recorded HEAD.
pub(crate) fn release(root: &Path, id: ReservationId, reservations: &RetainedReservationSet) {
    let Ok(reservation) = reservations.reservation(id) else {
        return;
    };
    if needs_head(reservation.lifecycle()) {
        return;
    }
    RetireHeads {
        stale: vec![name(id, phase_boundary::recorded_claim_tip(reservation))],
    }
    .delete(root, false);
}
