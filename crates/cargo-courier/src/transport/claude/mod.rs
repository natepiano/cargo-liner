//! The route to a Claude conversation.

#[cfg_attr(not(test), expect(dead_code, reason = "first user: the Claude route"))]
mod connection;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod connection_tests;
mod constants;
#[cfg_attr(not(test), expect(dead_code, reason = "first user: the Claude route"))]
mod frame;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod frame_tests;
pub(crate) mod hook_check;
pub(crate) mod listen;
pub(crate) mod session_record;

use serde::Deserialize;
use serde::Serialize;

use super::Destination;
use super::PreWrite;
use super::ProvenRoute;
use super::ReceiptCheck;
use super::RejectionReason;
use super::RouteError;
use super::StopReason;
use super::Submission;
use super::SubmitResult;
use super::Transport;
use crate::budget::Budget;
use crate::identity::NativeId;

pub(super) struct ClaudeTransport;

impl Transport for ClaudeTransport {
    fn prove(&self, _: &Destination, _: &mut Budget) -> Result<ProvenRoute, RouteError> {
        Err(RouteError::NotBuilt)
    }

    fn submit(
        &self,
        _: &ProvenRoute,
        _: &Submission,
        _: &dyn Fn() -> PreWrite,
        _: &mut Budget,
    ) -> SubmitResult {
        SubmitResult::Rejected(RejectionReason::NotBuilt)
    }

    fn check(&self, _: &ProvenRoute, _: &Submission, _: &mut Budget) -> ReceiptCheck {
        ReceiptCheck::Stopped(StopReason::NotBuilt)
    }
}

/// The facts that `ClaudeTransport::prove` found.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClaudeRoute {
    pub(super) native_id: NativeId,
}
