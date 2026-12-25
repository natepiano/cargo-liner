//! The delivery of the approved request to the recipient.

use std::io::Error;
use std::io::ErrorKind;
use std::io::Write;
use std::os::unix::net::UnixStream;

use super::connection::VerifiedConnection;
use super::connection::WriteResult;
use super::constants::MAX_FRAME_BYTES;
use super::courier_end::WaitError;
use super::frame::Frame;
use super::frame::FrameError;
use super::live_session::LiveSession;
use super::request::PendingRequest;
use crate::bounded;
use crate::bounded::ReadError;
use crate::budget::Budget;
use crate::stream::TimedStream;
use crate::transport;
use crate::transport::PreWrite;
use crate::transport::RejectionReason;
use crate::transport::SubmitResult;
use crate::transport::UncertainReason;

/// The approved native request, with the connection that waits for the reply of the recipient.
pub(super) struct ApprovedDelivery {
    courier: UnixStream,
    frame:   Frame,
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
        Ok(Self { courier, frame })
    }

    /// Writes the exact bytes of the Courier to the recipient one time.
    pub(super) fn forward(
        self,
        recipient: &LiveSession,
        before_write: &dyn Fn() -> PreWrite,
        budget: &mut Budget,
    ) -> SubmitResult {
        let connection = match VerifiedConnection::connect(recipient, budget) {
            Ok(connection) => connection,
            Err(error) => {
                return SubmitResult::Rejected(RejectionReason::NothingWritten(transport::cause(
                    error,
                )));
            },
        };
        if before_write() == PreWrite::Stop {
            return SubmitResult::Rejected(RejectionReason::Stopped);
        }
        match connection.write_once(&self.frame, budget) {
            WriteResult::NothingWritten(error) => {
                SubmitResult::Rejected(RejectionReason::NothingWritten(transport::cause(error)))
            },
            WriteResult::Partial(error) => uncertain(&error),
            WriteResult::Complete { reply } => {
                let result = after_write(&reply);
                if let Ok(reply) = reply {
                    // A failed write to the Courier does not change the result.
                    let _ = TimedStream::new(&self.courier, budget.deadline).write_all(&reply);
                }
                result
            },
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

/// The result after a write of each byte. Only a reply proves that the recipient took them, because
/// the socket also takes the bytes for a process that does not read.
fn after_write(reply: &Result<Vec<u8>, ReadError>) -> SubmitResult {
    match reply {
        Ok(reply) if reply.is_empty() => SubmitResult::Uncertain(UncertainReason::Disconnected),
        Ok(_) => SubmitResult::Submitted,
        Err(ReadError::Io(error)) => uncertain(error),
        Err(ReadError::Deadline(_)) => SubmitResult::Uncertain(UncertainReason::Deadline),
        Err(ReadError::TooLarge | ReadError::Allowance(_)) => {
            SubmitResult::Uncertain(UncertainReason::UnknownReply)
        },
    }
}

/// The result when `error` stopped the write after its first byte or stopped the read of the reply.
fn uncertain(error: &Error) -> SubmitResult {
    SubmitResult::Uncertain(if error.kind() == ErrorKind::TimedOut {
        UncertainReason::Deadline
    } else {
        UncertainReason::Disconnected
    })
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;

    use super::ReadError;
    use super::SubmitResult;
    use super::UncertainReason;
    use crate::budget::AllowanceError;
    use crate::budget::DeadlineError;

    #[test]
    fn only_a_reply_with_a_byte_proves_the_submission() {
        let allowance = AllowanceError::Exhausted {
            requested: 1,
            remaining: 0,
        };
        for (reply, expected) in [
            (Ok(b"a".to_vec()), SubmitResult::Submitted),
            (
                Ok(Vec::new()),
                SubmitResult::Uncertain(UncertainReason::Disconnected),
            ),
            (
                Err(ReadError::Io(ErrorKind::ConnectionReset.into())),
                SubmitResult::Uncertain(UncertainReason::Disconnected),
            ),
            (
                Err(ReadError::Io(ErrorKind::TimedOut.into())),
                SubmitResult::Uncertain(UncertainReason::Deadline),
            ),
            (
                Err(ReadError::Deadline(DeadlineError::Passed)),
                SubmitResult::Uncertain(UncertainReason::Deadline),
            ),
            (
                Err(ReadError::TooLarge),
                SubmitResult::Uncertain(UncertainReason::UnknownReply),
            ),
            (
                Err(ReadError::Allowance(allowance)),
                SubmitResult::Uncertain(UncertainReason::UnknownReply),
            ),
        ] {
            assert_eq!(super::after_write(&reply), expected, "{reply:?}");
        }
    }

    #[test]
    fn an_incomplete_write_keeps_its_reason() {
        for (kind, expected) in [
            (ErrorKind::TimedOut, UncertainReason::Deadline),
            (ErrorKind::BrokenPipe, UncertainReason::Disconnected),
        ] {
            let result = super::uncertain(&kind.into());
            assert!(
                matches!(result, SubmitResult::Uncertain(reason) if reason == expected),
                "{result:?}"
            );
        }
    }
}
