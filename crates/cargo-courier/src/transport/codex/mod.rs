//! The route to a Codex conversation.

use serde::Deserialize;
use serde::Serialize;

use super::Destination;
use super::ExpectedText;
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

pub(super) struct CodexTransport;

impl Transport for CodexTransport {
    fn prove(&self, _: &Destination, _: &mut Budget) -> Result<ProvenRoute, RouteError> {
        Err(RouteError::NotBuilt)
    }

    fn submit(
        &self,
        _: &ProvenRoute,
        _: &Submission,
        _: &dyn Fn(&mut Budget) -> PreWrite,
        _: &mut Budget,
    ) -> SubmitResult {
        SubmitResult::Rejected(RejectionReason::NotBuilt)
    }

    fn check(&self, _: &mut ProvenRoute, _: &ExpectedText, _: &mut Budget) -> ReceiptCheck {
        ReceiptCheck::Stopped(StopReason::NotBuilt)
    }
}

/// The facts that `CodexTransport::prove` found.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CodexRoute {
    pub(super) native_id: NativeId,
}
