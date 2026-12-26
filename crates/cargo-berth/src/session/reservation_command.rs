//! Route an explicit reservation through its resolved session owner.

use std::path::Path;
use std::path::PathBuf;
use std::sync::OnceLock;

use super::HarnessSessionId;
use super::HarnessSessionIdentity;
use super::OtherNameClaims;
use super::SessionIdentityStore;
use super::SessionReservationIdentity;
use crate::ids::ReservationId;
use crate::ids::WorktreeId;
use crate::ledger;
use crate::ledger::EditAuthorization;
use crate::ledger::Ledger;
use crate::ledger::LedgerError;
use crate::ledger::WorktreeContext;
use crate::output::CommandVerb;
use crate::output::OutputEnvelope;
use crate::reservation::Reservation;

static COMMAND_RESERVATION: OnceLock<OwnedReservationCommand> = OnceLock::new();

/// One command's holder directory and session identity.
struct OwnedReservationCommand {
    root:             PathBuf,
    ledger_directory: PathBuf,
    identity:         SessionReservationIdentity,
}

/// The directory a command discovers its worktree from: the selected holder's
/// root, or else the process directory. The journal still records the process
/// directory.
pub(crate) fn command_directory() -> Result<PathBuf, LedgerError> {
    COMMAND_RESERVATION
        .get()
        .map_or_else(ledger::current_directory, |command| {
            Ok(command.root.clone())
        })
}

pub(super) fn selected_identity(ledger_directory: &Path) -> Option<SessionReservationIdentity> {
    COMMAND_RESERVATION
        .get()
        .filter(|command| command.ledger_directory == ledger_directory)
        .map(|command| command.identity)
}

/// Route a command to the holder of an active reservation.
///
/// A check can select an active reservation of its own worktree when its session has no run
/// identity, or when the session selects a reservation in another worktree.
pub(crate) fn select_owned_reservation(
    reservation_id: ReservationId,
    verb: CommandVerb,
) -> Result<(), Box<OutputEnvelope>> {
    let HarnessSessionIdentity::Available {
        harness_session_id, ..
    } = HarnessSessionId::from_current_process()
    else {
        return Ok(());
    };
    let directory = ledger::current_directory()
        .map_err(|error| OutputEnvelope::ledger_unreadable(verb, &error))?;
    let context = WorktreeContext::discover(&directory)
        .map_err(|error| OutputEnvelope::ledger_error(verb, &error))?;
    let ledger_directory = context.ledger_directory();
    let (store, earlier_claims_read) =
        SessionIdentityStore::read_with_earlier_claims(&ledger_directory)
            .map_err(|error| OutputEnvelope::ledger_unreadable(verb, &error))?;
    let reservations = Ledger::open_from_discovered_worktree(&context)
        .and_then(|ledger| ledger.read_validated_live_reservations())
        .map_err(|error| OutputEnvelope::ledger_error(verb, &error))?
        .map_err(|error| OutputEnvelope::replay_failure(verb, &context.journal_path(), &error))?;
    // Let the existing validator report a stale current selection.
    if store
        .identities
        .get(&harness_session_id)
        .is_some_and(|identity| selection_ended(*identity, &reservations))
    {
        return Ok(());
    }
    let other_names = store.owned_under_other_names(&harness_session_id, earlier_claims_read);
    let owned_run = store
        .owned_reservations
        .get(&harness_session_id)
        .and_then(|owned| owned.get(&reservation_id))
        .or_else(|| match &other_names {
            OtherNameClaims::NotRead(_) => None,
            OtherNameClaims::Read(claims) => claims.get(&reservation_id),
        })
        .copied();
    let local_check = if owned_run.is_none() && matches!(verb, CommandVerb::Check) {
        local_check_worktree(&context, &reservations)
            .map_err(|error| OutputEnvelope::ledger_error(verb, &error))?
    } else {
        None
    };
    let Some(reservation) = reservations.iter().find(|reservation| {
        reservation.id() == reservation_id
            && owned_run.map_or_else(
                || {
                    local_check.is_some_and(|worktree_id| {
                        !reservation.is_plan_shrink()
                            && reservation.is_active_for_coordination_run_and_worktree(
                                reservation.actor().run,
                                worktree_id,
                            )
                    })
                },
                |run| reservation.is_active_for_coordination_run(run),
            )
    }) else {
        return match other_names {
            OtherNameClaims::NotRead(not_read) => Err(Box::new(
                OutputEnvelope::earlier_claims_not_read(verb, &not_read),
            )),
            OtherNameClaims::Read(_) => Ok(()),
        };
    };
    let holder = WorktreeContext::discover(reservation.worktree_root().as_ref())
        .map_err(|error| OutputEnvelope::ledger_error(verb, &error))?;
    let holder_id = ledger::read_worktree_identity(holder.administrative_directory())
        .map_err(|error| OutputEnvelope::ledger_error(verb, &error))?;
    if holder_id != reservation.actor().worktree
        || holder.common_git_directory() != context.common_git_directory()
    {
        return Err(Box::new(OutputEnvelope::invalid_with_recovery(
            verb,
            &holder_changed(reservation_id, holder.repository_root()),
        )));
    }
    let command = OwnedReservationCommand {
        root: holder.repository_root().to_path_buf(),
        ledger_directory,
        identity: SessionReservationIdentity::new(reservation.actor().run, reservation_id),
    };
    COMMAND_RESERVATION.set(command).map_err(|_| {
        Box::new(OutputEnvelope::invalid_with_recovery(
            verb,
            &already_selected(reservation_id, holder.repository_root()),
        ))
    })
}

/// The current worktree, when a check there can select a reservation that another session claimed.
fn local_check_worktree(
    context: &WorktreeContext,
    reservations: &[Reservation],
) -> Result<Option<WorktreeId>, LedgerError> {
    let caller = ledger::resolve_identity(context)?;
    let selects_other_worktree = matches!(
        caller.edit_authorization(),
        EditAuthorization::Session { reservation_id: selected, .. }
            if reservations.iter().any(|reservation| {
                reservation.id() == selected && reservation.actor().worktree != caller.worktree_id
            })
    );
    Ok((selects_other_worktree
        || matches!(caller.edit_authorization(), EditAuthorization::Unidentified))
    .then_some(caller.worktree_id))
}

fn selection_ended(selected: SessionReservationIdentity, reservations: &[Reservation]) -> bool {
    !reservations.iter().any(|reservation| {
        reservation.id() == selected.reservation_id
            && reservation.is_active_for_coordination_run(selected.coordination_run_id)
    })
}

fn holder_changed(id: ReservationId, root: &Path) -> String {
    format!(
        "The holder identity for reservation {id} changed at {}. Run `cargo-berth board --json` to verify the holder.",
        root.display()
    )
}

fn already_selected(id: ReservationId, root: &Path) -> String {
    format!(
        "Cannot select reservation {id} at {}. This command already selected a reservation. Run `cargo-berth board --json` to select one reservation per command.",
        root.display()
    )
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::ids::ReservationId;

    #[test]
    fn selection_failures_identify_the_requested_holder() {
        let id = ReservationId::new();
        let root = Path::new("/holder");
        assert_eq!(
            super::holder_changed(id, root),
            format!(
                "The holder identity for reservation {id} changed at /holder. Run `cargo-berth board --json` to verify the holder."
            )
        );
        assert_eq!(
            super::already_selected(id, root),
            format!(
                "Cannot select reservation {id} at /holder. This command already selected a reservation. Run `cargo-berth board --json` to select one reservation per command."
            )
        );
    }
}
