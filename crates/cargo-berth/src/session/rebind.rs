//! Read legacy session operations from existing journals.

use std::path::PathBuf;

use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;
use uuid::Uuid;

use super::HarnessSessionId;
use crate::ids::CoordinationRunId;
use crate::ids::GitObjectId;
use crate::ids::ReservationId;
use crate::ids::WorktreeId;
use crate::ledger::CanonicalWorktreeRoot;
use crate::ledger::ReservationScopeSet;

/// A rebind receipt in an existing journal.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub(crate) struct RebindReceipt {
    #[schemars(with = "String")]
    operation_id: Uuid,
    caller:       HarnessSessionId,
    session_id:   HarnessSessionId,
    phase_record: PathBuf,
    source:       ReservationId,
    target:       ReservationId,
    run:          CoordinationRunId,
    worktree_id:  WorktreeId,
    checkout:     CanonicalWorktreeRoot,
    baseline:     GitObjectId,
    scopes:       ReservationScopeSet,
}

impl RebindReceipt {
    pub(crate) const fn target(&self) -> ReservationId { self.target }

    pub(crate) const fn session(&self) -> &HarnessSessionId { &self.session_id }
}

/// A phase assignment in an existing journal.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub(crate) struct PhaseDelegation {
    director:       HarnessSessionId,
    session_id:     HarnessSessionId,
    phase_record:   PathBuf,
    reservation_id: ReservationId,
}
