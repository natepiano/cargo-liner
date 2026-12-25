//! The journal records that a compaction must keep for the session index.

use std::collections::BTreeMap;
use std::collections::BTreeSet;

use super::HarnessSessionId;
use super::SessionIdentityStore;
use super::SessionMappingChange;
use crate::ids::ReservationId;
use crate::ledger::JournalEvent;

/// The journal records that prevent a compacted replay from restoring an older selection.
#[derive(Default)]
pub(crate) struct SessionCompactionRoots {
    pub(crate) reservations: BTreeSet<ReservationId>,
    pub(crate) retirements:  BTreeSet<usize>,
}

/// Finds the [`SessionCompactionRoots`] of a journal, one event at a time in append order.
#[derive(Default)]
pub(crate) struct SessionCompactionFold {
    store:       SessionIdentityStore,
    /// The selected reservation of each session, and the ordinal of the record that selected it.
    selections:  BTreeMap<HarnessSessionId, (ReservationId, usize)>,
    /// The ordinal of the last record that retired each reservation.
    retirements: BTreeMap<ReservationId, usize>,
    /// The number of events observed, which is the ordinal of the next event.
    observed:    usize,
}

impl SessionCompactionFold {
    pub(crate) fn observe(&mut self, event: &JournalEvent) {
        let ordinal = self.observed;
        self.observed += 1;
        self.store.apply(SessionMappingChange::for_event(event));
        match SessionMappingChange::for_event(event) {
            SessionMappingChange::Select {
                session, identity, ..
            } => {
                if self.store.identities.get(&session) == Some(&identity) {
                    self.selections
                        .insert(session, (identity.reservation_id(), ordinal));
                }
            },
            SessionMappingChange::Retire(reservations) => {
                self.retirements
                    .extend(reservations.into_iter().map(|id| (id, ordinal)));
            },
            SessionMappingChange::Clear(session) => {
                self.selections.remove(&session);
            },
            SessionMappingChange::Unchanged | SessionMappingChange::LeaveUnmapped => {},
        }
    }

    pub(crate) fn into_roots(self) -> SessionCompactionRoots {
        let mut roots = SessionCompactionRoots::default();
        for (id, selected_at) in self.selections.into_values() {
            roots.reservations.insert(id);
            if let Some(&retired_at) = self
                .retirements
                .get(&id)
                .filter(|&&ordinal| ordinal > selected_at)
            {
                roots.retirements.insert(retired_at);
            }
        }
        roots
    }
}
