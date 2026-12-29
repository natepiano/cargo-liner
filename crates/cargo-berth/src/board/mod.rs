//! Headless reservation-board projection and its machine-readable sections.

mod alerts;
mod answers;
mod error;
mod overview;
mod report;
mod rows;
pub(crate) mod tui;

#[cfg(test)]
mod test_support;

pub(crate) use answers::RecordedOverlapAnswer;
pub(crate) use error::BoardError;
pub(crate) use report::reservation_lifecycle_presentation;
pub(crate) use report::reservation_lifecycle_snapshot;
pub(crate) use rows::BoardModel;
pub(crate) use rows::BoardReportRendering;
pub(crate) use rows::HolderBranch;
pub(crate) use rows::ReservationOrderingEdge;
pub(crate) use rows::holder_branch;
