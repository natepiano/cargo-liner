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

use crate::budget::AllowanceError;
use crate::budget::Budget;
use crate::budget::DeadlineError;
use crate::config::Settings;
use crate::identity::Checksum;
use crate::identity::DeliveryId;
use crate::identity::Family;
use crate::identity::NativeId;
use crate::identity::StaffId;

/// The route to the conversations of one agent family.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "first user: the `wake` command")
)]
trait Transport {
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
struct Destination {
    native_id: NativeId,
    owner:     ConversationOwner,
}

/// Who holds the conversation of a `Destination`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum ConversationOwner {
    /// `generation` grows each time the staff member changes its conversation.
    Staff {
        staff_id:   StaffId,
        generation: u64,
    },
    /// No staff record names the conversation.
    Unlisted,
}

/// A route that `Transport::prove` accepted. A claim stores it for each later check.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum ProvenRoute {
    Claude(ClaudeRoute),
    Codex(CodexRoute),
}

/// The complete text of one delivery.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "first user: the `wake` command")
)]
#[derive(Clone, Debug, PartialEq, Eq)]
struct Submission {
    delivery: DeliveryId,
    text:     String,
    checksum: Checksum,
}

/// The answer of the caller immediately before the first byte leaves.
#[expect(dead_code, reason = "first user: the `wake` command")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreWrite {
    Proceed,
    Stop,
}

#[expect(dead_code, reason = "first user: the Claude route")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SubmitResult {
    /// Proof exists that the recipient got no byte.
    Rejected(RejectionReason),
    /// The peer accepted the request. This is not a receipt.
    Submitted,
    /// A write is possible.
    Uncertain(UncertainReason),
}

#[expect(dead_code, reason = "first user: the Claude route")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RejectionReason {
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

#[expect(dead_code, reason = "first user: the Claude route")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UncertainReason {
    /// The deadline passed after the first byte could leave.
    Deadline,
    /// The connection closed before a reply.
    Disconnected,
    /// The reply is not in a known form.
    UnknownReply,
}

#[expect(dead_code, reason = "first user: the Claude route")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReceiptCheck {
    /// The conversation recorded the complete input.
    Confirmed,
    /// The records after the cursor do not hold the input. This never means failure.
    NotFound,
    Stopped(StopReason),
}

/// Why a receipt check cannot give an answer.
#[expect(dead_code, reason = "first user: the Claude route")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StopReason {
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
#[expect(dead_code, reason = "first user: the Claude route")]
#[derive(Debug, thiserror::Error)]
enum RouteError {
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
    #[error("read the facts of the route")]
    Read(#[from] Error),
}

/// Whether the settings permit a submission to a family.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RouteState {
    Off,
    On,
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "first user: the `wake` command")
)]
fn for_family(family: Family, settings: &Settings) -> Result<&'static dyn Transport, RouteError> {
    let (state, transport): (_, &'static dyn Transport) = match family {
        Family::Claude => (settings.routes.claude, &ClaudeTransport),
        Family::Codex => (settings.routes.codex, &CodexTransport),
    };
    match state {
        RouteState::Off => Err(RouteError::Off(family)),
        RouteState::On => Ok(transport),
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::time::Duration;

    use tempfile::TempDir;

    use super::ClaudeRoute;
    use super::CodexRoute;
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

    fn route(native_id: NativeId) -> ProvenRoute {
        match native_id.family() {
            Family::Claude => ProvenRoute::Claude(ClaudeRoute { native_id }),
            Family::Codex => ProvenRoute::Codex(CodexRoute { native_id }),
        }
    }

    #[test]
    fn a_route_is_off_by_default_and_not_built_when_on() {
        let folder = TempDir::new().unwrap();
        let mut settings = Settings::load(folder.path());
        let mut budget = Budget {
            reads:    ReadAllowance::new(1),
            deadline: Deadline::after(Duration::from_secs(1)),
        };
        let submission = Submission {
            delivery: DeliveryId::new(),
            text:     "text".to_owned(),
            checksum: Checksum::try_from(format!("sha256:{}", "0".repeat(64)).as_str()).unwrap(),
        };
        for text in ["session:a", "codex:a"] {
            let native_id = NativeId::try_from(text).unwrap();
            let family = native_id.family();
            assert!(matches!(
                for_family(family, &settings),
                Err(RouteError::Off(off)) if off == family
            ));

            settings.routes.claude = RouteState::On;
            settings.routes.codex = RouteState::On;
            let transport = for_family(family, &settings).unwrap();
            let destination = Destination {
                native_id: native_id.clone(),
                owner:     ConversationOwner::Unlisted,
            };
            assert!(matches!(
                transport.prove(&destination, &mut budget),
                Err(RouteError::NotBuilt)
            ));
            let route = route(native_id);
            assert_eq!(
                transport.submit(&route, &submission, &|| PreWrite::Proceed, &mut budget),
                SubmitResult::Rejected(RejectionReason::NotBuilt)
            );
            assert_eq!(
                transport.check(&route, &submission, &mut budget),
                ReceiptCheck::Stopped(StopReason::NotBuilt)
            );
            settings.routes.claude = RouteState::Off;
            settings.routes.codex = RouteState::Off;
        }
    }

    #[test]
    fn a_claim_can_store_a_destination_and_a_route() {
        let native_id = NativeId::try_from("codex:a").unwrap();
        let destination = Destination {
            native_id: native_id.clone(),
            owner:     ConversationOwner::Staff {
                staff_id:   StaffId::try_from("s0a1b2c3d4e5").unwrap(),
                generation: 3,
            },
        };
        let json = serde_json::to_string(&destination).unwrap();
        assert_eq!(
            serde_json::from_str::<Destination>(&json).unwrap(),
            destination
        );

        let route = route(native_id);
        let json = serde_json::to_string(&route).unwrap();
        assert_eq!(json, r#"{"kind":"codex","native_id":"codex:a"}"#);
        assert_eq!(serde_json::from_str::<ProvenRoute>(&json).unwrap(), route);
    }
}
