//! Keep both commits reachable until the journal confirms a change of HEAD.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::Path;

use gix::refs::Target;
use gix::refs::transaction::Change;
use gix::refs::transaction::PreviousValue;
use gix::refs::transaction::RefEdit;
use gix::refs::transaction::RefLog;

use super::CommitAvailability;
use super::GIT_FOR_EACH_REF_COMMAND;
use super::GitError;
use super::GitObjectId;
use super::OperationObjectReader;
use super::RepositoryRead;
use super::ReservationId;
use super::apply_transaction;
use super::command;
use super::read;
use crate::ledger::ClaimHeadSnapshot;
use crate::ledger::JournalOperation;
use crate::ledger::LedgerError;
use crate::reservation::KeptWork;
use crate::reservation::KeptWorkRelease;
use crate::reservation::ReleaseDisposition;
use crate::reservation::ReservationLifecycle;
use crate::reservation::RetainedReservationSet;
use crate::reservation::phase_boundary;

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
    LedgerError::reference("write the recorded HEAD reference", root, reference, error)
}

/// Keep first touches and post-commit observations within their Git process limits.
fn edit_heads(root: &Path, changes: &[(&str, Option<&GitObjectId>)]) -> Result<(), GitError> {
    let repository = match read::open(root)? {
        RepositoryRead::InProcess(repository) => repository,
        RepositoryRead::GitRequired(reason) => {
            return reason.execute(|| {
                let mut input = String::new();
                for (reference, tip) in changes {
                    input.push_str("option no-deref\n");
                    let _ = match tip {
                        Some(id) => writeln!(input, "update {reference} {id}"),
                        None => writeln!(input, "delete {reference}"),
                    };
                }
                apply_transaction(root, &input)
            });
        },
    };
    let mut edits = Vec::with_capacity(changes.len());
    for &(reference, tip) in changes {
        let name = reference
            .try_into()
            .map_err(|error| read::failure("parse recorded HEAD reference", error))?;
        let change = if let Some(tip) = tip {
            let id = gix::ObjectId::from_hex(tip.to_string().as_bytes())
                .map_err(|error| read::failure("parse recorded HEAD", error))?;
            // Unlike git update-ref, gix can create a ref to a missing object.
            repository
                .find_commit(id)
                .map_err(|error| read::failure("verify recorded HEAD", error))?;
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
    repository
        .edit_references(edits)
        .map_err(|error| read::failure("edit recorded HEAD references", error))?;
    Ok(())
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
        let reference = name(*reservation_id, head.as_ref());
        let tip: &GitObjectId = head.as_ref();
        edit_heads(root, &[(&reference, Some(tip))])
            .map_err(|error| write_error(root, reference, error))?;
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
                )?;
                if !output.status.success() {
                    return Err(GitError::CommandFailed {
                        command: GIT_FOR_EACH_REF_COMMAND,
                        stderr:  String::from_utf8_lossy(&output.stderr).trim().to_owned(),
                    });
                }
                Ok(String::from_utf8(output.stdout)
                    .map_err(GitError::InvalidOutput)?
                    .lines()
                    .filter_map(|line| line.split_once(' '))
                    .map(|(reference, tip)| (reference.to_owned(), tip.to_owned()))
                    .collect())
            });
        },
    };
    let refs = repository
        .references()
        .map_err(|error| read::failure("read retention reference", error))?;
    let mut current = BTreeMap::new();
    for entry in refs
        .prefixed(PREFIX)
        .map_err(|error| read::failure("read retention reference", error))?
    {
        let reference = entry.map_err(|error| read::failure("read retention reference", error))?;
        if let Some(id) = reference.try_id() {
            current.insert(reference.name().as_bstr().to_string(), id.to_string());
        }
    }
    Ok(current)
}

/// Defer deletion until the journal confirms the replacement or release.
#[derive(Default)]
pub(crate) struct RetireHeads(Vec<String>);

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
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "Reservation {id} cannot retain its recorded HEAD {tip} because the commit is missing. If the holder's worktree and branch are both gone, the holder's owner can run `cargo-berth resolve {id} --retire-orphan --why <why>`."
                );
                continue;
            }
            updates.push((reference, tip));
        }
        if !updates.is_empty() {
            let changes = updates
                .iter()
                .map(|(reference, tip)| (reference.as_str(), Some(*tip)))
                .collect::<Vec<_>>();
            edit_heads(root, &changes).map_err(|error| {
                let names = updates
                    .iter()
                    .map(|(reference, _)| reference.as_str())
                    .collect::<Vec<_>>();
                write_error(root, names.join(", "), error)
            })?;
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
            retire.0.push(reference.clone());
        }
        Ok(retire)
    }

    /// A failed deletion leaves the commit safe until the next reconciliation.
    pub(crate) fn finish(self, root: &Path) {
        if self.0.is_empty() {
            return;
        }
        let deletes = self
            .0
            .iter()
            .map(|reference| (reference.as_str(), None))
            .collect::<Vec<_>>();
        if let Err(error) = edit_heads(root, &deletes) {
            let failure = LedgerError::reference(
                "remove the recorded HEAD reference",
                root,
                self.0.join(", "),
                error,
            );
            let _ = writeln!(
                std::io::stderr().lock(),
                "{failure}. The next reconciliation will retry the deletion."
            );
        }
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
    RetireHeads(vec![name(
        id,
        phase_boundary::recorded_claim_tip(reservation),
    )])
    .finish(root);
}
