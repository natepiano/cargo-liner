//! The delivery of the approved request to the recipient.

use std::io::Error;
use std::io::ErrorKind;
use std::io::Write;
use std::os::unix::net::UnixStream;

use super::connection::VerifiedConnection;
use super::connection::WriteResult;
use super::constants::MAX_FRAME_BYTES;
use super::frame::Frame;
use super::frame::FrameError;
use super::request::PendingRequest;
use super::session_record::LiveSession;
use super::stream::TimedStream;
use crate::bounded;
use crate::bounded::ReadError;
use crate::budget::Budget;
use crate::transport::PreWrite;
use crate::transport::RejectionReason;
use crate::transport::SubmitResult;
use crate::transport::UncertainReason;

/// Why the Courier gave no request that can go to the recipient.
#[derive(Debug, thiserror::Error)]
pub(super) enum DeliveryError {
    #[error("the Courier made no request")]
    NoRequest(#[from] Error),
    #[error(transparent)]
    Read(#[from] ReadError),
    #[error(transparent)]
    Frame(#[from] FrameError),
    #[error("the request has no approval")]
    NotApproved,
}

/// The approved native request, with the connection that waits for the reply of the recipient.
pub(super) struct ApprovedDelivery {
    courier: UnixStream,
    frame:   Frame,
}

impl ApprovedDelivery {
    /// Takes the one native request of the Courier. It must hold `text` and have the approval.
    pub(super) fn receive(
        request: &mut PendingRequest<'_>,
        text: &str,
        budget: &mut Budget,
    ) -> Result<Self, DeliveryError> {
        let courier = request.serve(budget)?;
        let timed = TimedStream::new(&courier, budget.deadline);
        let bytes = bounded::read_capped(timed, MAX_FRAME_BYTES, budget)?;
        let frame = Frame::parse(&bytes, MAX_FRAME_BYTES)?;
        frame.carries(text)?;
        if !request.is_approved() {
            return Err(DeliveryError::NotApproved);
        }
        Ok(Self { courier, frame })
    }

    /// Writes the exact bytes of the Courier to the recipient one time.
    pub(super) fn forward(
        self,
        recipient: &LiveSession,
        before_write: &dyn Fn() -> PreWrite,
        budget: &mut Budget,
    ) -> SubmitResult {
        if before_write() == PreWrite::Stop {
            return SubmitResult::Rejected(RejectionReason::Stopped);
        }
        let Ok(connection) = VerifiedConnection::connect(recipient, budget) else {
            return SubmitResult::Rejected(RejectionReason::NothingWritten);
        };
        match connection.write_once(&self.frame, budget) {
            WriteResult::NothingWritten => SubmitResult::Rejected(RejectionReason::NothingWritten),
            WriteResult::Partial(error) => {
                SubmitResult::Uncertain(if error.kind() == ErrorKind::TimedOut {
                    UncertainReason::Deadline
                } else {
                    UncertainReason::Disconnected
                })
            },
            WriteResult::Complete { reply } => {
                if let Ok(reply) = reply {
                    // The reply is for the Courier only. It does not change the result.
                    let _ = TimedStream::new(&self.courier, budget.deadline).write_all(&reply);
                }
                SubmitResult::Submitted
            },
        }
    }
}
