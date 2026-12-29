use serde::Deserialize;

use super::staff_row::StaffRow;
use crate::address::Address;
use crate::config::Settings;
use crate::constants;
use crate::constants::SEND_HINT;
use crate::constants::STAFF_PREFIX;
use crate::identity::NativeId;
use crate::outcome::Problem;
use crate::support::limited_read;
use crate::support::limited_read::ReadError;
use crate::support::regular_file;

const RECORD_BYTES: usize = 16_777_216;

pub(crate) enum StaffMatch<'a> {
    NoMatch,
    Unique(&'a StaffRow),
}

#[derive(Deserialize)]
pub(crate) struct Staff {
    schema: u64,
    rows:   Vec<StaffRow>,
}

impl Staff {
    pub(crate) fn load() -> Result<Self, Problem> {
        let path = constants::staff_record().map_err(Problem::refuse)?;
        let file = regular_file::open(&path)?;
        let bytes = limited_read::file(&path, file, RECORD_BYTES).map_err(|error| match error {
            ReadError::Io(error) => Problem::Failed(error),
            ReadError::TooLarge => {
                Problem::Refused(format!("{} exceeds {RECORD_BYTES} bytes", path.display()))
            },
        })?;
        let staff: Self = serde_json::from_slice(&bytes)
            .map_err(|error| Problem::Refused(format!("{}: {error}", path.display())))?;
        if staff.schema != 2 {
            return Err(Problem::Refused(format!(
                "{} needs schema 2",
                path.display()
            )));
        }
        Ok(staff)
    }

    pub(super) fn unique(
        &self,
        key: &str,
        matches: impl Fn(&StaffRow) -> bool,
    ) -> Result<StaffMatch<'_>, Problem> {
        let rows = self
            .rows
            .iter()
            .filter(|row| matches(row))
            .collect::<Vec<_>>();
        match rows.as_slice() {
            [] => Ok(StaffMatch::NoMatch),
            [row] => Ok(StaffMatch::Unique(row)),
            _ => {
                let names = rows
                    .iter()
                    .map(|row| format!("{} ({STAFF_PREFIX}{})", row.name, row.id))
                    .collect::<Vec<_>>()
                    .join(", ");
                Err(Problem::Refused(format!(
                    "ambiguous address {key}: {names}"
                )))
            },
        }
    }

    pub(super) fn conversation(&self, id: &NativeId) -> Result<StaffMatch<'_>, Problem> {
        self.unique(&id.to_string(), |row| row.owns(id))
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn member(&self, id: &NativeId) -> Result<StaffMatch<'_>, Problem> {
        match self.conversation(id)? {
            StaffMatch::Unique(row) if row.is_worker() => Ok(StaffMatch::NoMatch),
            member => Ok(member),
        }
    }

    pub(crate) fn duty(&self, duty: &str) -> Result<&StaffRow, Problem> {
        match self.unique(duty, |row| row.holds(duty))? {
            StaffMatch::Unique(row) => Ok(row),
            StaffMatch::NoMatch => Err(Problem::Refused(format!("no holder of {duty}"))),
        }
    }

    pub(super) fn has_name(&self, name: &str) -> bool {
        self.rows.iter().any(|row| row.named(name))
    }

    fn by_name(&self, name: &str) -> Result<StaffMatch<'_>, Problem> {
        let member = self.unique(name, |row| !row.is_worker() && row.named(name))?;
        if matches!(member, StaffMatch::NoMatch)
            && self
                .rows
                .iter()
                .any(|row| row.is_worker() && row.named(name))
        {
            return Err(worker_error(name));
        }
        Ok(member)
    }

    pub(crate) fn recipient(&self, text: &str, settings: &Settings) -> Result<&StaffRow, Problem> {
        let member = match Address::try_from(text).map_err(Problem::refuse)? {
            Address::Name(name) => self.by_name(&name),
            Address::Staff(id) => self.unique(text, |row| row.id == id),
            Address::Conversation(id) => self.conversation(&id),
        }?;
        let StaffMatch::Unique(row) = member else {
            return Err(Problem::Refused(format!("unknown address {text}")));
        };
        if row.is_worker() {
            return Err(worker_error(&row.name));
        }
        row.check_local(settings)?;
        Ok(row)
    }
}

fn worker_error(name: &str) -> Problem {
    Problem::Refused(format!("{name} is a worker. {SEND_HINT}"))
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use super::Staff;
    use super::StaffMatch;
    use crate::identity::NativeId;
    use crate::message::Sender;
    use crate::message::SenderIdentity;

    #[test]
    fn current_and_former_names_match_once_per_row() {
        let staff: Staff = serde_json::from_str(r#"{"schema":2,"rows":[
            {"id":"s00000000001","name":"writer","kind":"session","former_names":["Writer","former"],"duties":["owner"]},
            {"id":"s00000000002","name":"other","kind":"session","former_names":["FORMER"],"duties":["owner"],"doc":{"state":"wrapped"}},
            {"id":"s00000000003","name":"past","kind":"session","duties":["owner"],"worktree":{"state":"removed"}},
            {"id":"s00000000004","name":"active","kind":"session","duties":["backup"],
             "launch_folder":{"state":42},"worktree":{"state":null},"doc":{"state":{"other":true}}},
            {"id":"s00000000005","name":"writer","kind":"worker","former_names":["former","helper"]}
        ]}"#).unwrap();
        assert_eq!(staff.duty("owner").unwrap().name, "writer");
        assert_eq!(staff.duty("backup").unwrap().name, "active");
        assert!(matches!(
            staff.by_name("WRITER").unwrap(),
            StaffMatch::Unique(row) if row.id == staff.rows.first().unwrap().id
        ));
        assert!(staff.by_name("Former").is_err());
        assert!(staff.by_name("helper").is_err());
        assert!(matches!(
            staff.by_name("missing").unwrap(),
            StaffMatch::NoMatch
        ));
    }

    #[test]
    fn a_sender_without_a_staff_row_uses_the_conversation_address() {
        let staff = Staff {
            schema: 2,
            rows:   Vec::new(),
        };
        let native_id = NativeId::try_from("codex:a-1").unwrap();
        assert_eq!(
            staff.sender(native_id.clone()).unwrap(),
            Sender {
                name:     "codex:a-1".to_owned(),
                identity: SenderIdentity::Session { native_id },
            }
        );
    }
}
