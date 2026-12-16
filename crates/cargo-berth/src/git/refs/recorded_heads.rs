//! Keep both commits reachable until the journal confirms a change of HEAD.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::Path;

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
use crate::reservation::phase_boundary::recorded_claim_tip;

const PREFIX: &str = "refs/cargo-berth/heads/";

fn name(id: ReservationId, tip: &GitObjectId) -> String { format!("{PREFIX}{id}/{tip}") }

// The release check uses the recorded HEAD when the holder cannot supply a kept tip.
fn needs_head(lifecycle: &ReservationLifecycle) -> bool {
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
        apply_transaction(
            root,
            &format!("option no-deref\nupdate {reference} {tip}\n"),
        )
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
        let mut names = Vec::new();
        let mut updates = String::new();
        let mut repairs = Vec::new();
        for reservation in after.iter() {
            if !needs_head(reservation.lifecycle()) {
                continue;
            }
            let id = reservation.id();
            let tip = recorded_claim_tip(reservation);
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
                    .is_ok_and(|old| recorded_claim_tip(old) == tip)
            {
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "Reservation {id} cannot retain its recorded HEAD {tip} because the commit is missing. If the holder's worktree and branch are both gone, the holder's owner can run `cargo-berth resolve {id} --retire-orphan --why <why>`."
                );
                continue;
            }
            let _ = writeln!(updates, "option no-deref\nupdate {reference} {tip}");
            names.push(reference);
        }
        if !updates.is_empty() {
            apply_transaction(root, &updates)
                .map_err(|error| write_error(root, names.join(", "), error))?;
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
        let mut deletes = String::new();
        for reference in &self.0 {
            let _ = writeln!(deletes, "option no-deref\ndelete {reference}");
        }
        if let Err(error) = apply_transaction(root, &deletes) {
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

/// Leave orphan retirement to the next reconciliation.
pub(crate) fn release(root: &Path, id: ReservationId, reservations: &RetainedReservationSet) {
    let Ok(reservation) = reservations.reservation(id) else {
        return;
    };
    if needs_head(reservation.lifecycle())
        || matches!(
            reservation.lifecycle(),
            ReservationLifecycle::Released {
                disposition: ReleaseDisposition::RetiredOrphan(_),
            }
        )
    {
        return;
    }
    RetireHeads(vec![name(id, recorded_claim_tip(reservation))]).finish(root);
}
