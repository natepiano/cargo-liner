use std::env;
use std::ffi::OsStr;
use std::path;
use std::path::Path;

use super::Staff;
use super::staff::StaffMatch;
use super::staff_row::StaffRow;
use crate::cli::arguments::PROGRAM_OPTION;
use crate::cli::arguments::ReadArguments;
use crate::constants::PROGRAM;
use crate::constants::STAFF_PREFIX;
use crate::constants::USER;
use crate::identity::Family;
use crate::identity::NativeId;
use crate::message::Sender;
use crate::message::SenderIdentity;
use crate::message::SenderKind;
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

#[derive(Clone)]
pub(crate) struct ProgramName(String);

impl TryFrom<&str> for ProgramName {
    type Error = Problem;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        let missing = || Problem::Refused(format!("{PROGRAM_OPTION} needs a program name"));
        let file = Path::new(value);
        let absolute;
        let source = if file.file_name() == Some(OsStr::new("__main__.py")) {
            absolute = path::absolute(file).map_err(|_| missing())?;
            absolute.parent().ok_or_else(missing)?
        } else {
            file
        };
        let stem = source
            .file_stem()
            .and_then(OsStr::to_str)
            .ok_or_else(missing)?;
        let name = stem
            .strip_prefix('.')
            .and_then(|inner| inner.strip_suffix("-wrapped"))
            .unwrap_or(stem)
            .to_ascii_lowercase();
        if !(1..=Self::LIMIT).contains(&name.len())
            || !name.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
            })
        {
            return Err(Problem::Refused(format!(
                "{PROGRAM_OPTION} needs 1 to {} characters from a-z, 0-9, - and _",
                Self::LIMIT
            )));
        }
        if matches!(name.as_str(), USER | PROGRAM) {
            return Err(Problem::Refused(format!(
                "{PROGRAM_OPTION} cannot use a reserved name"
            )));
        }
        Ok(Self(name))
    }
}

impl ProgramName {
    const LIMIT: usize = 48;

    fn sender_name(&self, staff: &Staff) -> Result<String, Problem> {
        if !staff.has_name(&self.0) {
            return Ok(self.0.clone());
        }
        let name = format!("{}-program", self.0);
        if staff.has_name(&name) {
            return Err(Problem::Refused(format!(
                "{PROGRAM_OPTION} still matches a staff name after adding -program"
            )));
        }
        Ok(name)
    }
}

#[derive(Clone)]
pub(crate) enum Caller {
    Agent(NativeId),
    Program(ProgramName),
    StartedProgram(ProgramName, NativeId),
    InvalidStarter(ProgramName, &'static str),
}

impl From<NativeId> for Caller {
    fn from(id: NativeId) -> Self { Self::Agent(id) }
}

impl Caller {
    pub(crate) fn for_send(options: &ReadArguments) -> Result<Self, Problem> {
        match (current_conversation(), options.value(PROGRAM_OPTION)?) {
            (Err(ConversationError::Invalid(key)), Some(name)) => {
                Ok(Self::InvalidStarter(ProgramName::try_from(name)?, key))
            },
            (Err(ConversationError::Invalid(key)), None) => {
                Err(Problem::Refused(format!("{key} has an invalid ID.")))
            },
            (Ok(id), None) => Ok(Self::Agent(id)),
            (Ok(id), Some(name)) => Ok(Self::StartedProgram(ProgramName::try_from(name)?, id)),
            (Err(ConversationError::NoSession), Some(name)) => {
                Ok(Self::Program(ProgramName::try_from(name)?))
            },
            (Err(ConversationError::NoSession), None) => Err(Problem::Refused(format!(
                "Only an agent or a program can send. An agent needs a valid ID in {CODEX} or {CLAUDE}. A program needs {PROGRAM_OPTION} VALUE."
            ))),
        }
    }

    pub(crate) fn unresolved_kind(&self) -> SenderKind<'_> {
        match self {
            Self::Agent(_) => SenderKind::Agent,
            Self::Program(name) | Self::StartedProgram(name, _) | Self::InvalidStarter(name, _) => {
                SenderKind::Program(&name.0)
            },
        }
    }

    pub(crate) fn for_read() -> Result<Self, Problem> {
        current_conversation()
            .map(Self::Agent)
            .map_err(|_| Problem::refuse("no valid conversation"))
    }

    pub(crate) fn sender(
        &self,
        staff: &Staff,
        ambiguity: AmbiguousAgent,
    ) -> Result<Sender, Problem> {
        let agent = |id: &NativeId| match ambiguity {
            AmbiguousAgent::Refuse => staff.sender(id.clone()),
            AmbiguousAgent::UseAddress => Ok(staff
                .sender(id.clone())
                .unwrap_or_else(|_| Sender::from(id.clone()))),
        };
        match self {
            Self::Agent(id) => agent(id),
            Self::Program(name) | Self::InvalidStarter(name, _) => {
                Ok(Sender::program(name.sender_name(staff)?))
            },
            Self::StartedProgram(name, id) => {
                let program = name.sender_name(staff)?;
                Ok(Sender::started_by(&program, agent(id)?))
            },
        }
    }
}

fn current_conversation() -> Result<NativeId, ConversationError> {
    match conversation(Family::Codex) {
        Err(ConversationError::NoSession) => conversation(Family::Claude),
        other => other,
    }
}

#[derive(Clone, Copy)]
pub(crate) enum AmbiguousAgent {
    Refuse,
    UseAddress,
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
            StaffMatch::NoMatch => Sender::from(native_id),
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
