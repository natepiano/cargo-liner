//! Resume publication from the current head and reservation state.

use serde::Deserialize;
use serde::Serialize;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Reservation {
    Active,
    Pending,
    Released,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Operation {
    MoveHead,
    UpdateIndex,
    MarkCommitted,
    Checkpoint,
    Release,
    RequireReleased,
    DeletePublicationRef,
    Finish,
}

#[derive(Serialize)]
#[serde(tag = "next", rename_all = "snake_case")]
pub(super) enum RecoveryPlan {
    Refuse,
    Resume { operations: Vec<Operation> },
}

#[derive(Deserialize)]
pub(super) struct Recovery {
    head:        String,
    parent:      String,
    commit:      String,
    reservation: Reservation,
}

impl Recovery {
    pub(super) fn plan(&self) -> RecoveryPlan {
        let mut operations = Vec::new();
        if self.head == self.parent {
            operations.push(Operation::MoveHead);
        } else if self.head != self.commit {
            return RecoveryPlan::Refuse;
        }
        operations.push(Operation::UpdateIndex);
        if matches!(self.reservation, Reservation::Active) {
            operations.push(Operation::MarkCommitted);
        }
        operations.push(Operation::Checkpoint);
        if matches!(self.reservation, Reservation::Active | Reservation::Pending) {
            operations.extend([Operation::Release, Operation::RequireReleased]);
        }
        operations.extend([Operation::DeletePublicationRef, Operation::Finish]);
        RecoveryPlan::Resume { operations }
    }
}
