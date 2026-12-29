//! The seam between the delivery rules and the routes to a conversation.

pub(crate) mod claude;
pub(crate) mod codex;
mod constants;
mod error;
mod receipt;
mod route;
mod submission;

pub(crate) use error::RouteError;
use route::ConversationOwner;
pub(crate) use route::Destination;
pub(crate) use route::FindRoute;
pub(crate) use route::ProvenRoute;
pub(crate) use route::RouteState;
pub(crate) use route::SessionRecords;
pub(crate) use route::Transport;
pub(crate) use route::for_family;
use route::local_holder;
pub(crate) use submission::ExpectedText;
pub(crate) use submission::PreWrite;
pub(crate) use submission::ReceiptCheck;
pub(crate) use submission::RejectionReason;
pub(crate) use submission::StopReason;
pub(crate) use submission::Submission;
pub(crate) use submission::SubmitResult;
pub(crate) use submission::UncertainReason;
use submission::cause;
use submission::nothing_written;

use crate::identity::NativeId;

impl Destination {
    /// The native conversation that the claim names.
    pub(crate) const fn native_id(&self) -> &NativeId { &self.native_id }
}
