//! The route to a Claude conversation.

pub(crate) mod hook_check;
pub(crate) mod listen;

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
pub(super) struct ClaudeRoute {
    pub(super) native_id: NativeId,
}
