//! The route to a conversation, and the one place that selects it.

use std::path::Path;

use serde::Deserialize;
use serde::Serialize;

use super::claude;
use super::claude::ClaudeRoute;
use super::claude::ClaudeTransport;
use super::codex;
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
use crate::routing;
use crate::routing::Duty;
use crate::routing::DutyHolder;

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

    /// The agent program of the recipient.
    pub(crate) const fn family(&self) -> Family { self.native_id.family() }

    /// Whether `record`, one native record of an agent program, proves that this conversation read
    /// `text`.
    pub(crate) fn proves_read(&self, record: &[u8], text: &str) -> bool {
        match &self.native_id {
            NativeId::Claude(session) => {
                claude::proves_read(record, session, &claude::expected_text(text))
            },
            NativeId::Codex(thread) => codex::proves_read(record, thread, text),
        }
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
    /// The queue of a Codex conversation stays after the end of each process, so its route names
    /// none.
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
        Family::Codex => Box::new(CodexTransport::new(settings)?),
    })
}

/// The holder of `duty`, when it is on this machine.
pub(super) fn local_holder(
    duty: Duty,
    staff: &Path,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<DutyHolder, RouteError> {
    let holder = routing::duty_holder(duty, staff, settings, budget)?;
    let this = settings.machines.this.as_ref();
    if *this.ok_or(RouteError::ThisMachine)? == holder.machine {
        Ok(holder)
    } else {
        Err(RouteError::NoCourier)
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use serde_json::json;
    use tempfile::TempDir;

    use super::ConversationOwner;
    use super::Destination;
    use super::ProvenRoute;
    use super::RouteError;
    use super::RouteState;
    use super::for_family;
    use crate::config::Settings;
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

        let stored = json!({
            "kind": "codex",
            "thread": native_id,
            "staff_id": "s0a1b2c3d4e5",
            "home": "/a",
            "cursor": {
                "path": "/a/history.jsonl",
                "identity": { "device": 1, "inode": 2 },
                "position": "start_of_file",
            },
            "server": { "pid": 7, "start": "a" },
            "owner": { "kind": "daemon" },
            "courier": {
                "staff_id": "s5e4d3c2b1a0",
                "session": native_id,
                "machine": "server",
                "generation": 4,
            },
        });
        let route: ProvenRoute = serde_json::from_value(stored.clone()).unwrap();
        assert_eq!(serde_json::to_value(route).unwrap(), stored);
    }
}
