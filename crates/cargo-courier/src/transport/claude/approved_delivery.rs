//! The delivery of the approved request to the recipient.

use std::os::unix::net::UnixStream;

use super::connection::VerifiedConnection;
use super::constants::CLOSE_WAIT;
use super::constants::MAX_FRAME_BYTES;
use super::courier_end::WaitError;
use super::frame::Frame;
use super::frame::FrameError;
use super::frame::Sender;
use super::live_session::LiveSession;
use super::request::PendingRequest;
use super::send_limit::LimitError;
use super::send_limit::Place;
use crate::bounded;
use crate::bounded::ReadError;
use crate::budget::Budget;
use crate::stream::TimedStream;
use crate::transport;
use crate::transport::PreWrite;
use crate::transport::RejectionReason;
use crate::transport::SubmitResult;
use crate::transport::UncertainReason;

/// The approved native request.
pub(super) struct ApprovedDelivery {
    /// The connection of the Courier. The Courier gets its end when this value ends.
    _courier: UnixStream,
    frame:    Frame,
}

impl ApprovedDelivery {
    /// Takes the one native request of the Courier. It must hold `text` and have the approval. A
    /// connection that closes with no byte is not a request.
    pub(super) fn receive(
        request: &mut PendingRequest<'_>,
        text: &str,
        budget: &mut Budget,
    ) -> Result<Self, DeliveryError> {
        let (courier, bytes) = loop {
            let courier = request.serve(budget)?;
            let timed = TimedStream::new(&courier, budget.deadline);
            let bytes = bounded::read_capped(timed, MAX_FRAME_BYTES, budget)?;
            if !bytes.is_empty() {
                break (courier, bytes);
            }
        };
        let frame = Frame::parse(&bytes, MAX_FRAME_BYTES)?;
        frame.carries(text)?;
        if !request.is_approved() {
            return Err(DeliveryError::NotApproved);
        }
        Ok(Self {
            _courier: courier,
            frame,
        })
    }

    /// The sender that the session of the recipient counts.
    pub(super) const fn sender(&self) -> &Sender { self.frame.sender() }

    /// Writes the exact bytes of the Courier to the recipient one time. `take_place` takes a place
    /// of the send limit and holds no lock at its end. Without a place, nothing goes out.
    pub(super) fn forward(
        self,
        recipient: &LiveSession,
        take_place: impl FnOnce(&mut Budget) -> Result<Place, LimitError>,
        before_write: &dyn Fn(&mut Budget) -> PreWrite,
        budget: &mut Budget,
    ) -> SubmitResult {
        let connection = match VerifiedConnection::connect(recipient, budget) {
            Ok(connection) => connection,
            Err(error) => return SubmitResult::Rejected(transport::nothing_written(error)),
        };
        match take_place(budget) {
            Ok(Place::Free) => {},
            Ok(Place::Later(at)) => return SubmitResult::Later(at),
            Err(error) => return SubmitResult::Rejected(transport::nothing_written(error)),
        }
        if before_write(budget) == PreWrite::Stop {
            return SubmitResult::Rejected(RejectionReason::Stopped);
        }
        match connection.write_once(&self.frame, CLOSE_WAIT, budget) {
            Ok(()) => SubmitResult::Uncertain(UncertainReason::Unproven),
            Err(error) => error.into(),
        }
    }
}

/// Why the Courier gave no request that can go to the recipient.
#[derive(Debug, thiserror::Error)]
pub(super) enum DeliveryError {
    #[error(transparent)]
    Wait(#[from] WaitError),
    #[error(transparent)]
    Read(#[from] ReadError),
    #[error(transparent)]
    Frame(#[from] FrameError),
    #[error("the request has no approval")]
    NotApproved,
}
