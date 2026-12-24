//! The seam between the delivery rules and the routes to a conversation.

pub(crate) mod claude;
mod codex;

use std::io::Error;

use claude::ClaudeRoute;
use claude::ClaudeTransport;
use codex::CodexRoute;
use codex::CodexTransport;
use serde::Deserialize;
use serde::Serialize;

use crate::bounded::ReadError;
use crate::budget::AllowanceError;
use crate::budget::Budget;
use crate::budget::DeadlineError;
use crate::config::Settings;
use crate::constants::HomeError;
use crate::identity::Checksum;
use crate::identity::DeliveryId;
use crate::identity::Family;
use crate::identity::NativeId;
use crate::identity::StaffId;
use crate::message::BoundRecipient;

/// The route to the conversations of one agent family.
pub(crate) trait Transport {
    /// Proves the route to the recipient and saves the receipt cursor. Writes nothing to the
    /// recipient.
    fn prove(
        &self,
        recipient: &Destination,
        budget: &mut Budget,
    ) -> Result<ProvenRoute, RouteError>;

    /// Submits the exact text one time on the proven route. Calls `before_write` one time,
    /// immediately before the first byte to the recipient.
    fn submit(
        &self,
        route: &ProvenRoute,
        submission: &Submission,
        before_write: &dyn Fn() -> PreWrite,
        budget: &mut Budget,
    ) -> SubmitResult;

    /// Checks the original submission only. Reads from the saved cursor.
    fn check(
        &self,
        route: &ProvenRoute,
        submission: &Submission,
        budget: &mut Budget,
    ) -> ReceiptCheck;
}

/// The conversation that a delivery is for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Destination {
    native_id: NativeId,
    owner:     ConversationOwner,
}

/// Who holds the conversation of a `Destination`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum ConversationOwner {
    Staff {
        staff_id: StaffId,
    },
    /// The mail is for the conversation itself, not for a staff member.
    Unlisted,
}

impl Destination {
    /// The conversation `native_id` of the recipient `bound`.
    pub(crate) fn new(native_id: NativeId, bound: &BoundRecipient) -> Self {
        let owner = match bound {
            BoundRecipient::Staff { staff_id }
            | BoundRecipient::Role {
                holder: staff_id, ..
            } => ConversationOwner::Staff {
                staff_id: staff_id.clone(),
            },
            BoundRecipient::Conversation { .. } => ConversationOwner::Unlisted,
        };
        Self { native_id, owner }
    }
}

/// A route that `Transport::prove` accepted. A claim stores it for each later check.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum ProvenRoute {
    Claude(ClaudeRoute),
    Codex(CodexRoute),
}

/// The complete text of one delivery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Submission {
    pub(crate) delivery: DeliveryId,
    pub(crate) text:     String,
    pub(crate) checksum: Checksum,
}

/// The answer of the caller immediately before the first byte leaves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PreWrite {
    Proceed,
    Stop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SubmitResult {
    /// Proof exists that the recipient got no byte.
    Rejected(RejectionReason),
    /// The peer accepted the request. This is not a receipt.
    Submitted,
    /// A write is possible.
    Uncertain(UncertainReason),
}

#[cfg_attr(not(test), expect(dead_code, reason = "first user: the Codex route"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RejectionReason {
    NotBuilt,
    /// The Courier made no request before the deadline.
    NoRequest,
    /// A failure with proof that no byte left.
    NothingWritten,
    /// An explicit error reply of the peer.
    Refused,
    /// `before_write` returned `PreWrite::Stop`.
    Stopped,
}

#[expect(dead_code, reason = "first user: the Codex route")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UncertainReason {
    /// The deadline passed after the first byte could leave.
    Deadline,
    /// The connection closed before a reply.
    Disconnected,
    /// The reply is not in a known form.
    UnknownReply,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReceiptCheck {
    /// The conversation recorded the complete input.
    Confirmed,
    /// The records after the cursor do not hold the input. This never means failure.
    NotFound,
    Stopped(StopReason),
}

/// Why a receipt check cannot give an answer.
#[expect(dead_code, reason = "first user: the receipt check")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StopReason {
    NotBuilt,
    /// A different file is at the path of the record.
    Replaced,
    /// The file is shorter than the cursor.
    Truncated,
    /// The cursor is not at the start of a record.
    PositionLost,
    Compressed,
    OversizedRecord,
    /// The read allowance has too few bytes.
    Allowance,
    Deadline,
    Unreadable,
}

/// Why no route is proved. Nothing went to the recipient.
#[expect(dead_code, reason = "first user: the Codex route")]
#[derive(Debug, thiserror::Error)]
pub(crate) enum RouteError {
    #[error("the {0} route is off")]
    Off(Family),
    #[error("the route is not built")]
    NotBuilt,
    #[error("the conversation is not of the family of this route")]
    WrongFamily,
    #[error("no Courier holds this route")]
    NoCourier,
    #[error("the endpoint of the Courier is stale")]
    StaleEndpoint,
    #[error("the recipient is not live")]
    NotLive,
    #[error("the record of the conversation is not found")]
    NoTranscript,
    #[error("no server is proved to own the conversation")]
    NoServer,
    #[error("more than one server can own the conversation")]
    SeveralOwners,
    #[error("the server refused the connection")]
    ServerRefused,
    #[error("the recipient takes no direct mail")]
    RecipientRefused,
    #[error(transparent)]
    Allowance(#[from] AllowanceError),
    #[error(transparent)]
    Deadline(#[from] DeadlineError),
    #[error(transparent)]
    Home(#[from] HomeError),
    #[error("read the facts of the route")]
    Read(#[from] Error),
}

impl From<ReadError> for RouteError {
    fn from(error: ReadError) -> Self {
        match error {
            ReadError::Allowance(error) => error.into(),
            ReadError::Deadline(error) => error.into(),
            ReadError::Io(error) => error.into(),
            error @ ReadError::TooLarge => Self::Read(Error::other(error)),
        }
    }
}

/// Whether the settings permit a submission to a family.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RouteState {
    Off,
    On,
}

/// The route to the conversations of `family`, when the settings permit it.
pub(crate) fn for_family(
    family: Family,
    settings: &Settings,
) -> Result<Box<dyn Transport + '_>, RouteError> {
    let state = match family {
        Family::Claude => settings.routes.claude,
        Family::Codex => settings.routes.codex,
    };
    if state == RouteState::Off {
        return Err(RouteError::Off(family));
    }
    Ok(match family {
        Family::Claude => Box::new(ClaudeTransport::new(settings)?),
        Family::Codex => Box::new(CodexTransport),
    })
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::time::Duration;

    use tempfile::TempDir;

    use super::CodexRoute;
    use super::CodexTransport;
    use super::ConversationOwner;
    use super::Destination;
    use super::PreWrite;
    use super::ProvenRoute;
    use super::ReceiptCheck;
    use super::RejectionReason;
    use super::RouteError;
    use super::RouteState;
    use super::StopReason;
    use super::Submission;
    use super::SubmitResult;
    use super::Transport;
    use super::for_family;
    use crate::budget::Budget;
    use crate::budget::Deadline;
    use crate::budget::ReadAllowance;
    use crate::config::Settings;
    use crate::identity::Checksum;
    use crate::identity::DeliveryId;
    use crate::identity::Family;
    use crate::identity::NativeId;
    use crate::identity::StaffId;

    #[test]
    fn a_route_is_off_by_default() {
        let folder = TempDir::new().unwrap();
        let mut settings = Settings::load(folder.path());
        for family in [Family::Claude, Family::Codex] {
            assert!(matches!(
                for_family(family, &settings),
                Err(RouteError::Off(off)) if off == family
            ));
        }
        settings.routes.claude = RouteState::On;
        settings.routes.codex = RouteState::On;
        for family in [Family::Claude, Family::Codex] {
            assert!(for_family(family, &settings).is_ok());
        }
    }

    #[test]
    fn the_codex_route_is_not_built() {
        let native_id = NativeId::try_from("codex:a").unwrap();
        let mut budget = Budget {
            reads:    ReadAllowance::new(1),
            deadline: Deadline::after(Duration::from_secs(1)),
        };
        let submission = Submission {
            delivery: DeliveryId::new(),
            text:     "text".to_owned(),
            checksum: Checksum::try_from(format!("sha256:{}", "0".repeat(64)).as_str()).unwrap(),
        };
        let destination = Destination {
            native_id: native_id.clone(),
            owner:     ConversationOwner::Unlisted,
        };
        assert!(matches!(
            CodexTransport.prove(&destination, &mut budget),
            Err(RouteError::NotBuilt)
        ));
        let route = ProvenRoute::Codex(CodexRoute { native_id });
        assert_eq!(
            CodexTransport.submit(&route, &submission, &|| PreWrite::Proceed, &mut budget),
            SubmitResult::Rejected(RejectionReason::NotBuilt)
        );
        assert_eq!(
            CodexTransport.check(&route, &submission, &mut budget),
            ReceiptCheck::Stopped(StopReason::NotBuilt)
        );
    }

    #[test]
    fn a_claim_can_store_a_destination_and_a_route() {
        let native_id = NativeId::try_from("codex:a").unwrap();
        let destination = Destination {
            native_id: native_id.clone(),
            owner:     ConversationOwner::Staff {
                staff_id: StaffId::try_from("s0a1b2c3d4e5").unwrap(),
            },
        };
        let json = serde_json::to_string(&destination).unwrap();
        assert_eq!(
            serde_json::from_str::<Destination>(&json).unwrap(),
            destination
        );

        let route = ProvenRoute::Codex(CodexRoute { native_id });
        let json = serde_json::to_string(&route).unwrap();
        assert_eq!(json, r#"{"kind":"codex","native_id":"codex:a"}"#);
        assert_eq!(serde_json::from_str::<ProvenRoute>(&json).unwrap(), route);
    }
}
