//! The journal records that keep the accepted files that the reservation does not hold.

use super::checkpoint::ProvedCheckpoint;
use crate::ids::ReservationScopePath;
use crate::ledger::JournalOperation;
use crate::ledger::ReservationScope;
use crate::ledger::ReservationScopeAdditionSet;
use crate::ledger::WidenCause;
use crate::reservation::Reservation;
use crate::reservation::RetainedReservationSet;
use crate::reservation::WidenScopeBinding;

impl ProvedCheckpoint {
    /// The name of each accepted file, for `JournalOperation::Checkpoint` and
    /// `JournalOperation::Resnapshot`.
    pub(crate) fn accepted_files(&self) -> Vec<ReservationScopePath> {
        self.unreserved_files
            .iter()
            .map(|file| file.path.clone())
            .collect()
    }

    /// Add the accepted files that no other reservation holds to `reservation`.
    ///
    /// A file that another reservation protects is not added, because its holder keeps it.
    /// `Reservation::landing_scopes` still names that file.
    pub(crate) fn widen_for_unheld_files(
        &self,
        reservations: &RetainedReservationSet,
        reservation: &Reservation,
    ) -> Option<JournalOperation> {
        let path_case = self.path_case;
        let mut scopes: Vec<_> = self
            .unreserved_files
            .iter()
            .filter(|file| file.holders.is_empty())
            .map(|file| ReservationScope::file(file.path.clone()))
            .collect();
        // Each pass removes at least one scope, because a conflict always overlaps an added scope.
        while let Ok(added_scopes) = ReservationScopeAdditionSet::try_from(scopes) {
            match reservations.bind_widened_scopes(reservation, &added_scopes, path_case) {
                WidenScopeBinding::Authorized(authorization) => {
                    return Some(JournalOperation::Widen {
                        reservation_id: reservation.id(),
                        added_scopes,
                        cause: WidenCause::Drift,
                        authorization,
                        edit_blocking_status: reservation.edit_blocking_status(),
                    });
                },
                WidenScopeBinding::Blocked(conflicts) => {
                    scopes = added_scopes
                        .as_slice()
                        .iter()
                        .filter(|scope| {
                            !conflicts
                                .iter()
                                .flat_map(|conflict| conflict.overlapping_scopes.as_slice())
                                .any(|held| held.overlaps(scope, path_case))
                        })
                        .cloned()
                        .collect();
                },
            }
        }
        None
    }
}
