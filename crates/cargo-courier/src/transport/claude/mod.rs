//! The route to a Claude conversation.

mod connection;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod connection_tests;
mod constants;
mod endpoint;
mod forward;
mod frame;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod frame_tests;
pub(crate) mod hook_check;
mod http;
pub(crate) mod listen;
mod peer;
mod request;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod route_tests;
pub(crate) mod session_record;
mod stream;

use std::io::Error;
use std::path::PathBuf;

use endpoint::Endpoint;
use endpoint::EndpointError;
use forward::ApprovedDelivery;
use peer::PeerError;
use request::PendingRequest;
use serde::Deserialize;
use serde::Serialize;
use session_record::RecordError;
use session_record::SessionError;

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
use crate::config::Settings;
use crate::constants as crate_constants;
use crate::constants::HomeError;
use crate::identity::NativeId;
use crate::process::ProcessError;
use crate::routing;
use crate::routing::Duty;
use crate::routing::DutyHolder;
use crate::routing::RoutingError;

/// The route through the Courier, the Claude session that holds the duty `claude-delivery`.
pub(super) struct ClaudeTransport<'settings> {
    settings: &'settings Settings,
    /// The folder of the sockets.
    run_root: PathBuf,
    /// The folder of the Claude session records.
    sessions: PathBuf,
    /// The staff record.
    staff:    PathBuf,
}

/// The facts that `ClaudeTransport::prove` found.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClaudeRoute {
    native_id: NativeId,
    courier:   DutyHolder,
}

impl<'settings> ClaudeTransport<'settings> {
    pub(super) fn new(settings: &'settings Settings) -> Result<Self, HomeError> {
        Ok(Self {
            settings,
            run_root: crate_constants::run_root()?,
            sessions: crate_constants::session_records()?,
            staff: crate_constants::staff_record()?,
        })
    }

    /// The Courier that has the duty now.
    fn courier(&self, budget: &mut Budget) -> Result<DutyHolder, RoutingError> {
        routing::duty_holder(Duty::ClaudeDelivery, &self.staff, self.settings, budget)
    }

    /// Gets the request of the Courier for `submission` and forwards it one time.
    fn deliver(
        &self,
        route: &ClaudeRoute,
        submission: &Submission,
        before_write: &dyn Fn() -> PreWrite,
        budget: &mut Budget,
    ) -> Result<SubmitResult, RejectionReason> {
        let endpoint = Endpoint::of_holder(&self.run_root, &route.courier, budget)
            .map_err(|_| RejectionReason::NothingWritten)?;
        let mut request = PendingRequest::open(&self.run_root, &endpoint, submission)
            .map_err(|_| RejectionReason::NothingWritten)?;
        endpoint
            .wake(request.socket(), budget)
            .map_err(|_| RejectionReason::NoRequest)?;
        let delivery = ApprovedDelivery::receive(&mut request, &submission.text, budget)
            .map_err(|_| RejectionReason::NoRequest)?;

        let NativeId::Claude(session) = &route.native_id else {
            return Err(RejectionReason::NothingWritten);
        };
        let recipient = session_record::find(&self.sessions, session, budget)
            .map_err(|_| RejectionReason::NothingWritten)?;
        // The duty can move to another Courier while the request waits.
        if self.courier(budget).ok().as_ref() != Some(&route.courier) {
            return Err(RejectionReason::NothingWritten);
        }
        Ok(delivery.forward(&recipient, before_write, budget))
    }
}

impl Transport for ClaudeTransport<'_> {
    fn prove(
        &self,
        recipient: &Destination,
        budget: &mut Budget,
    ) -> Result<ProvenRoute, RouteError> {
        let NativeId::Claude(session) = &recipient.native_id else {
            return Err(RouteError::WrongFamily);
        };
        let courier = self.courier(budget)?;
        if self.settings.machines.this.as_ref() != Some(&courier.machine) {
            return Err(RouteError::NoCourier);
        }
        Endpoint::of_holder(&self.run_root, &courier, budget)?;
        session_record::find(&self.sessions, session, budget)?;
        Ok(ProvenRoute::Claude(ClaudeRoute {
            native_id: recipient.native_id.clone(),
            courier,
        }))
    }

    fn submit(
        &self,
        route: &ProvenRoute,
        submission: &Submission,
        before_write: &dyn Fn() -> PreWrite,
        budget: &mut Budget,
    ) -> SubmitResult {
        let ProvenRoute::Claude(route) = route else {
            return SubmitResult::Rejected(RejectionReason::NothingWritten);
        };
        self.deliver(route, submission, before_write, budget)
            .unwrap_or_else(SubmitResult::Rejected)
    }

    fn check(&self, _: &ProvenRoute, _: &Submission, _: &mut Budget) -> ReceiptCheck {
        ReceiptCheck::Stopped(StopReason::NotBuilt)
    }
}

impl From<RoutingError> for RouteError {
    fn from(error: RoutingError) -> Self {
        match error {
            RoutingError::NoHolder(_)
            | RoutingError::ExitedHolder { .. }
            | RoutingError::NoSession(_) => Self::NoCourier,
            RoutingError::Record(error) | RoutingError::Index(error) => error.into(),
            error => Self::Read(Error::other(error)),
        }
    }
}

impl From<EndpointError> for RouteError {
    fn from(error: EndpointError) -> Self {
        match error {
            EndpointError::Absent
            | EndpointError::OtherCourier
            | EndpointError::Peer(PeerError::NoCourier) => Self::StaleEndpoint,
            EndpointError::Read(error)
            | EndpointError::Peer(PeerError::Process(ProcessError::Budget {
                source: error, ..
            })) => error.into(),
            error => Self::Read(Error::other(error)),
        }
    }
}

impl From<SessionError> for RouteError {
    fn from(error: SessionError) -> Self {
        match error {
            SessionError::NotLive => Self::NotLive,
            SessionError::Unreadable(RecordError::Read(error))
            | SessionError::Process(ProcessError::Budget { source: error, .. }) => error.into(),
            error => Self::Read(Error::other(error)),
        }
    }
}
