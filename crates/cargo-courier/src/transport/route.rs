//! The route to a conversation, and the one place that selects it.

use serde::Deserialize;
use serde::Serialize;

use super::claude;
use super::claude::ClaudeRoute;
use super::claude::ClaudeTransport;
use super::codex::CodexRoute;
use super::codex::CodexTransport;
use super::error::RouteError;
use super::submission::ExpectedText;
use super::submission::PreWrite;
use super::submission::ReceiptCheck;
use super::submission::Submission;
use super::submission::SubmitResult;
use crate::budget::Budget;
use crate::config::Settings;
use crate::identity::Family;
use crate::identity::NativeId;
use crate::identity::StaffId;
use crate::message::BoundRecipient;
use crate::process::ProcessIdentity;

/// The size of the session records in the largest search of a delivery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SessionRecords {
    /// No search was complete, so nothing is known about the size.
    NotSearched,
    Small,
    /// Each delivery still works, but few more sessions can start.
    NearLimit {
        bytes: u64,
        limit: u64,
    },
    /// No message can go to an agent of the family. The search stopped, so the size is not known.
    AboveLimit {
        limit: u64,
    },
}

/// The route to the conversations of one agent family.
pub(crate) trait Transport {
    /// Proves the route to the recipient and saves the receipt cursor. Writes nothing to the
    /// recipient.
    fn prove(
        &self,
        recipient: &Destination,
        budget: &mut Budget,
    ) -> Result<ProvenRoute, RouteError>;

    /// Submits the exact text one time on the proven route. Calls `before_write` one time at most,
    /// immediately before the first byte to the recipient, and gives it `budget`. A route that
    /// takes no message now gives `SubmitResult::Later` without this call.
    fn submit(
        &self,
        route: &ProvenRoute,
        submission: &Submission,
        before_write: &dyn Fn(&mut Budget) -> PreWrite,
        budget: &mut Budget,
    ) -> SubmitResult;

    /// Looks for the text of the original submission only. Reads from the saved cursor, and never
    /// moves it after the record that confirms the submission. The caller stores the route for the
    /// next check. The cursor can move after the proof of `ReceiptCheck::Queued` or
    /// `ReceiptCheck::QueuedThenStopped`, so a later check can give `ReceiptCheck::NotFound`, and
    /// the caller keeps this fact.
    fn check(
        &self,
        route: &mut ProvenRoute,
        expected: &ExpectedText,
        budget: &mut Budget,
    ) -> ReceiptCheck;

    /// Takes the size of the session records in the largest search since the last call.
    fn take_session_records(&self) -> SessionRecords { SessionRecords::NotSearched }
}

/// The conversation that a delivery is for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Destination {
    pub(super) native_id: NativeId,
    pub(super) owner:     ConversationOwner,
}

/// Who holds the conversation of a `Destination`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum ConversationOwner {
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

impl ProvenRoute {
    /// What a receipt check of this route looks for after the submission of `text`.
    pub(crate) fn expected_text(&self, text: &str) -> ExpectedText {
        match self {
            Self::Claude(_) => claude::expected_text(text),
            Self::Codex(_) => ExpectedText::of(text),
        }
    }

    /// The process that had the conversation at the proof of the route, when the route names it.
    pub(crate) const fn process(&self) -> Option<&ProcessIdentity> {
        match self {
            Self::Claude(route) => Some(route.process()),
            Self::Codex(_) => None,
        }
    }
}

/// Whether the settings permit a submission to a family.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RouteState {
    Off,
    On,
}

/// Finds the route of an agent family.
pub(crate) type FindRoute<'a> =
    dyn Fn(Family, &Settings) -> Result<Box<dyn Transport + '_>, RouteError> + 'a;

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
    use super::RouteError;
    use super::RouteState;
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
    use crate::transport::submission::RejectionReason;
    use crate::transport::submission::StopReason;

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
        let mut route = ProvenRoute::Codex(CodexRoute { native_id });
        assert!(matches!(
            CodexTransport.submit(&route, &submission, &|_| PreWrite::Proceed, &mut budget),
            SubmitResult::Rejected(RejectionReason::NotBuilt)
        ));
        let expected = route.expected_text(&submission.text);
        assert_eq!(
            CodexTransport.check(&mut route, &expected, &mut budget),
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
