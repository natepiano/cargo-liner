use serde::Deserialize;

use super::Caller;
use super::staff_row::Parent;
use super::staff_row::StaffRow;
use crate::address::Address;
use crate::address::Destination;
use crate::config::Settings;
use crate::constants;
use crate::constants::STAFF_PREFIX;
use crate::constants::WORKER_HINT;
use crate::identity::NativeId;
use crate::identity::StaffId;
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

fn worker_hint(error: Problem) -> Problem {
    match error {
        Problem::Refused(detail) => Problem::Refused(format!("{detail}. {WORKER_HINT}")),
        other => other,
    }
}

impl Staff {
    pub(crate) fn load() -> Result<Self, Problem> {
        let path = constants::staff_record().map_err(Problem::refuse)?;
        let refused = |detail: String| Problem::FileRefusal {
            detail: format!("{}{detail}", path.display()),
            short:  format!("staff.json{detail}"),
        };
        let file = regular_file::open(&path)?;
        let bytes = limited_read::file(&path, file, RECORD_BYTES).map_err(|error| match error {
            ReadError::Io(error) => Problem::Failed(error),
            ReadError::TooLarge => refused(format!(" exceeds {RECORD_BYTES} bytes")),
        })?;
        let staff: Self = serde_json::from_slice(&bytes).map_err(|error| Problem::FileRefusal {
            detail: format!("{}: {error}", path.display()),
            short:  format!(
                "staff.json: invalid data at line {} column {}",
                error.line(),
                error.column()
            ),
        })?;
        if staff.schema != 2 {
            return Err(refused(" needs schema 2".to_owned()));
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

    #[cfg(target_os = "linux")]
    pub(crate) fn member(&self, id: &StaffId) -> Result<StaffMatch<'_>, Problem> {
        self.unique(&id.to_string(), |row| row.id == *id)
    }

    pub(crate) fn conversation(&self, id: &NativeId) -> Result<StaffMatch<'_>, Problem> {
        self.unique(&id.to_string(), |row| row.owns(id))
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

    pub(crate) fn director(&self, worker: &StaffRow) -> Result<StaffMatch<'_>, Problem> {
        match &worker.parent {
            Parent::Director(id) => {
                self.unique(&id.to_string(), |row| !row.is_worker() && row.id == *id)
            },
            Parent::Missing => Ok(StaffMatch::NoMatch),
        }
    }

    fn worker(&self, name: &str, director: &StaffId) -> Result<StaffMatch<'_>, Problem> {
        self.unique(name, |row| {
            row.is_worker()
                && matches!(&row.parent, Parent::Director(id) if id == director)
                && row.named(name)
        })
        .map_err(worker_hint)
    }

    fn by_name(&self, name: &str, caller: &Caller) -> Result<StaffMatch<'_>, Problem> {
        let member = self.unique(name, |row| !row.is_worker() && row.named(name))?;
        if matches!(member, StaffMatch::Unique(_))
            || !self
                .rows
                .iter()
                .any(|row| row.is_worker() && row.named(name))
        {
            return Ok(member);
        }
        if let Caller::Agent(id) = caller
            && let StaffMatch::Unique(row) = self.conversation(id)?
        {
            let director = match &row.parent {
                Parent::Director(id) if row.is_worker() => id,
                _ => &row.id,
            };
            if let worker @ StaffMatch::Unique(_) = self.worker(name, director)? {
                return Ok(worker);
            }
        }
        Err(Problem::Refused(format!(
            "{name} is a worker. {WORKER_HINT}"
        )))
    }

    pub(crate) fn mailbox_owner(
        &self,
        text: &str,
        settings: &Settings,
        caller: &Caller,
    ) -> Result<StaffId, Problem> {
        let address = Destination::try_from(text).map_err(Problem::refuse)?;
        if let Destination::Individual(Address::Staff(id)) = &address
            && !self.rows.iter().any(|row| row.id == *id)
        {
            return Ok(id.clone());
        }
        let row = self.resolve(text, address, caller)?;
        self.check_recipient(row, settings)?;
        Ok(row.id.clone())
    }

    pub(crate) fn recipient(
        &self,
        text: &str,
        settings: &Settings,
        caller: &Caller,
    ) -> Result<&StaffRow, Problem> {
        let row = self.intended_recipient(text, caller)?;
        self.check_recipient(row, settings)?;
        Ok(row)
    }

    pub(crate) fn intended_recipient(
        &self,
        text: &str,
        caller: &Caller,
    ) -> Result<&StaffRow, Problem> {
        let address = Destination::try_from(text).map_err(Problem::refuse)?;
        self.resolve(text, address, caller)
    }

    fn resolve(
        &self,
        text: &str,
        address: Destination<'_>,
        caller: &Caller,
    ) -> Result<&StaffRow, Problem> {
        let member = match address {
            Destination::Individual(Address::Name(name)) => self.by_name(&name, caller)?,
            Destination::Individual(Address::Staff(id)) => self.unique(text, |row| row.id == id)?,
            Destination::Individual(Address::Conversation(id)) => self.conversation(&id)?,
            Destination::Worker { unit, name } => {
                let director = self
                    .unique(unit, |row| !row.is_worker() && row.named(unit))
                    .map_err(worker_hint)?;
                let unknown = || Problem::Refused(format!("unknown address {text}. {WORKER_HINT}"));
                let StaffMatch::Unique(row) = director else {
                    return Err(unknown());
                };
                let worker = self.worker(name, &row.id)?;
                if matches!(worker, StaffMatch::NoMatch) {
                    return Err(unknown());
                }
                worker
            },
        };
        let StaffMatch::Unique(row) = member else {
            return Err(Problem::Refused(format!("unknown address {text}")));
        };
        Ok(row)
    }

    pub(crate) fn check_recipient(
        &self,
        row: &StaffRow,
        settings: &Settings,
    ) -> Result<(), Problem> {
        if row.is_worker() {
            if let StaffMatch::Unique(director) = self.director(row)? {
                director.check_local(settings)?;
            }
        } else {
            row.check_local(settings)?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use super::Caller;
    use super::Parent;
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
            {"id":"s00000000005","name":"writer","kind":"worker","former_names":["former","helper"]},
            {"id":"s00000000006","name":"orphan","kind":"worker","parent":"invalid"}
        ]}"#).unwrap();
        assert!(matches!(staff.rows.last().unwrap().parent, Parent::Missing));
        let sender = Caller::Agent(NativeId::try_from("codex:a-1").unwrap());
        assert_eq!(staff.duty("owner").unwrap().name, "writer");
        assert_eq!(staff.duty("backup").unwrap().name, "active");
        assert!(matches!(
            staff.by_name("WRITER", &sender).unwrap(),
            StaffMatch::Unique(row) if row.id == staff.rows.first().unwrap().id
        ));
        assert!(staff.by_name("Former", &sender).is_err());
        assert!(staff.by_name("helper", &sender).is_err());
        assert!(matches!(
            staff.by_name("missing", &sender).unwrap(),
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
