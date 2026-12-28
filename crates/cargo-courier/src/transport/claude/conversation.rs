//! Evidence of a conversation before a new local send.

use std::path::Path;

use super::constants::MAX_SEARCH_BYTES;
use super::live_session;
use super::live_session::RecordMatch;
use super::matches::Matches;
use super::receipt;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::budget::ReadAllowance;
use crate::constants;
use crate::transport::RouteError;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Conversation {
    Exists,
    Absent,
    Incomplete,
}

impl Conversation {
    pub(crate) fn look(session: &str, deadline: Deadline) -> Self {
        let (Ok(sessions), Ok(projects)) = (constants::session_records(), constants::transcripts())
        else {
            return Self::Incomplete;
        };
        Self::in_folders(&sessions, &projects, session, deadline)
    }

    pub(crate) fn in_folders(
        sessions: &Path,
        projects: &Path,
        session: &str,
        deadline: Deadline,
    ) -> Self {
        let mut budget = Budget {
            reads: ReadAllowance::new(MAX_SEARCH_BYTES),
            deadline,
        };
        let record = live_session::find_record(sessions, session, &mut budget);
        if matches!(record, Ok(RecordMatch::Found)) {
            return Self::Exists;
        }
        if deadline.remaining().is_err() {
            return Self::Incomplete;
        }
        match receipt::transcript(projects, session, &budget, Matches::First) {
            Ok(_) => Self::Exists,
            Err(RouteError::NoTranscript)
                if matches!(record, Ok(RecordMatch::Absent))
                    && budget.reads.remaining() > 0
                    && deadline.remaining().is_ok() =>
            {
                Self::Absent
            },
            Err(_) => Self::Incomplete,
        }
    }
}
