//! Keep both commits reachable until the journal confirms a change of HEAD.

use std::collections::BTreeMap;
use std::fmt::Write as _;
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
use crate::reservation::ReservationLifecycle;
use crate::reservation::RetainedReservationSet;
use crate::reservation::phase_boundary::recorded_claim_tip;

const PREFIX: &str = "refs/cargo-berth/heads/";

fn name(id: ReservationId, tip: &GitObjectId) -> String { format!("{PREFIX}{id}/{tip}") }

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
        )?;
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
pub(crate) struct RetireHeads(String);

impl RetireHeads {
    /// Repair old claims and protect new observations under the ledger lock.
    pub(crate) fn prepare(
        root: &Path,
        before: &RetainedReservationSet,
        after: &RetainedReservationSet,
    ) -> Result<Self, GitError> {
        let mut stale = current(root)?;
        let mut updates = String::new();
        let mut repairs = Vec::new();
        for reservation in after.iter() {
            if matches!(
                reservation.lifecycle(),
                ReservationLifecycle::Released { .. }
            ) {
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
        let availability = OperationObjectReader::new(root).commit_availability(&tips)?;
        for ((id, reference, tip), status) in repairs.into_iter().zip(availability) {
            // Git must accept every new tip before the append.
            if matches!(status, CommitAvailability::ObjectUnknown)
                && before
                    .reservation(id)
                    .is_ok_and(|old| recorded_claim_tip(old) == tip)
            {
                eprintln!(
                    "Reservation {id} cannot retain its recorded HEAD {tip} because the commit is missing."
                );
                continue;
            }
            let _ = writeln!(updates, "option no-deref\nupdate {reference} {tip}");
        }
        if !updates.is_empty() {
            apply_transaction(root, &updates)?;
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
            let _ = writeln!(retire.0, "option no-deref\ndelete {reference}");
        }
        Ok(retire)
    }

    /// Remove the old refs after a successful append.
    pub(crate) fn finish(self, root: &Path) -> Result<(), LedgerError> {
        if !self.0.is_empty() {
            apply_transaction(root, &self.0)?;
        }
        Ok(())
    }
}

/// Remove the last observed head after an explicit release.
pub(crate) fn release(
    root: &Path,
    id: ReservationId,
    reservations: &RetainedReservationSet,
) -> Result<(), LedgerError> {
    let reservation = reservations
        .reservation(id)
        .map_err(LedgerError::ReservationReplay)?;
    let reference = name(id, recorded_claim_tip(reservation));
    apply_transaction(root, &format!("option no-deref\ndelete {reference}\n"))
        .map_err(LedgerError::from)
}
