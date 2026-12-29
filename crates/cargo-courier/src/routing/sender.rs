use std::env;

use super::Staff;
use super::staff::StaffMatch;
use super::staff_row::StaffRow;
use crate::constants::STAFF_PREFIX;
use crate::identity::Family;
use crate::identity::NativeId;
use crate::message::Sender;
use crate::message::SenderIdentity;
use crate::outcome::Problem;

const CLAUDE: &str = "CLAUDE_CODE_SESSION_ID";
const CODEX: &str = "CODEX_THREAD_ID";

enum ConversationError {
    NoSession,
    Invalid(&'static str),
}

fn conversation(family: Family) -> Result<NativeId, ConversationError> {
    let key = match family {
        Family::Codex => CODEX,
        Family::Claude => CLAUDE,
    };
    let value = env::var_os(key)
        .filter(|value| !value.is_empty())
        .ok_or(ConversationError::NoSession)?;
    NativeId::new(family, &value.to_string_lossy()).map_err(|_| ConversationError::Invalid(key))
}

pub(crate) fn sender_id() -> Result<NativeId, Problem> {
    let caller = match conversation(Family::Codex) {
        Err(ConversationError::NoSession) => conversation(Family::Claude),
        other => other,
    };
    caller.map_err(|error| {
        let detail = match error {
            ConversationError::NoSession => "Both variables are empty or absent.".to_owned(),
            ConversationError::Invalid(key) => format!("{key} has an invalid ID."),
        };
        Problem::Refused(format!(
            "Only an agent can send. The agent needs a valid ID in {CODEX} or {CLAUDE}. {detail}"
        ))
    })
}

impl Staff {
    pub(crate) fn sender(&self, native_id: NativeId) -> Result<Sender, Problem> {
        Ok(match self.conversation(&native_id)? {
            StaffMatch::Unique(row) => Sender {
                name:     row.name.clone(),
                identity: SenderIdentity::Staff {
                    staff_id: row.id.clone(),
                    native_id,
                },
            },
            StaffMatch::NoMatch => Sender {
                name:     native_id.to_string(),
                identity: SenderIdentity::Session { native_id },
            },
        })
    }

    pub(crate) fn reader(&self) -> Result<&StaffRow, Problem> {
        let member = |caller: Result<NativeId, ConversationError>, key: &str| {
            let id =
                caller.map_err(|_| Problem::Refused(format!("no valid conversation in {key}")))?;
            match self.unique(key, |row| row.owns(&id))? {
                StaffMatch::Unique(row) => Ok(row),
                StaffMatch::NoMatch => {
                    Err(Problem::Refused(format!("no staff row for {key} ({id})")))
                },
            }
        };
        let first = match conversation(Family::Codex) {
            Err(ConversationError::NoSession) => {
                return member(conversation(Family::Claude), CLAUDE);
            },
            caller => member(caller, CODEX)?,
        };
        if let Ok(id) = conversation(Family::Claude)
            && let StaffMatch::Unique(second) = self.conversation(&id)?
            && first.id != second.id
        {
            return Err(Problem::Refused(format!(
                "{CODEX} names {} ({STAFF_PREFIX}{}). {CLAUDE} names {} ({STAFF_PREFIX}{})",
                first.name, first.id, second.name, second.id
            )));
        }
        Ok(first)
    }
}
