//! Read and write tickets in an existing style ledger.

mod assignment;
mod build;
mod build_marks;
mod bulk;
mod candidate;
mod candidates;
mod create;
mod edits;
mod fold;
mod held;
mod listing;
mod maintenance;
mod merge;
mod proof_rows;
mod publication;
mod reads;
mod recheck;
mod store;
mod test_files;
mod unfold;
mod write_error;
mod yield_couplings;
mod yield_path;
mod yields;

use std::ffi::OsString;
use std::io;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use gix::hash;
use rusqlite::Connection;
use rusqlite::OpenFlags;
use rusqlite::TransactionBehavior;
use serde::Deserialize;

pub(crate) use self::reads::read as read_snapshot;
pub(crate) use self::reads::select_search_locale;
use crate::constants::PROTOCOL_VERSION;
use crate::facts::line_count;
use crate::finding_anchor;

pub(crate) const SUBCOMMAND: &str = "ticket";
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Deserialize)]
pub(crate) struct ReaderRequirements {
    build:    String,
    protocol: u32,
    ticket:   i64,
    minimum:  [u64; 3],
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum ReaderRefusal {
    #[error("cargo-style protocol mismatch")]
    Protocol,
    #[error("cargo-style is older than the minimum version")]
    OlderThanMinimum,
    #[error("cargo-style and the ticket extension come from different builds")]
    OtherBuild,
}

impl ReaderRequirements {
    pub(crate) fn check(&self) -> Result<(), ReaderRefusal> {
        if self.protocol != PROTOCOL_VERSION || self.ticket != store::PROTOCOL {
            return Err(ReaderRefusal::Protocol);
        }
        let [Ok(major), Ok(minor), Ok(patch)] = [
            env!("CARGO_PKG_VERSION_MAJOR"),
            env!("CARGO_PKG_VERSION_MINOR"),
            env!("CARGO_PKG_VERSION_PATCH"),
        ]
        .map(str::parse::<u64>) else {
            return Err(ReaderRefusal::OlderThanMinimum);
        };
        if [major, minor, patch] < self.minimum {
            return Err(ReaderRefusal::OlderThanMinimum);
        }
        if self.build != env!("CARGO_STYLE_PROGRAM_VERSION") {
            return Err(ReaderRefusal::OtherBuild);
        }
        Ok(())
    }
}

pub(crate) fn run(arguments: impl Iterator<Item = OsString>) -> ExitCode {
    match answer(&arguments.collect::<Vec<_>>()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::from(2)
        },
    }
}

fn answer(arguments: &[OsString]) -> Result<(), Box<dyn std::error::Error>> {
    if let [action, version] = arguments
        && (action == "decide-finding-renames" || action == "decide-finding-anchor")
    {
        if version != env!("CARGO_STYLE_PROGRAM_VERSION") {
            return Err(ReaderRefusal::OtherBuild.into());
        }
        let input = io::read_to_string(io::stdin().lock())?;
        let reply = if action == "decide-finding-renames" {
            reads::finding_renames(&input)?
        } else {
            finding_anchor::ticket_anchor(&input)?
        };
        println!("{reply}");
        return Ok(());
    }
    if arguments == ["--protocol", "--version"] {
        println!(
            "{} {}",
            store::PROTOCOL,
            env!("CARGO_STYLE_PROGRAM_VERSION")
        );
        return Ok(());
    }
    if arguments == ["--protocol"] {
        println!("{}", store::PROTOCOL);
        return Ok(());
    }
    let [action, repo_flag, repo, ledger_flag, ledger] = arguments else {
        return Err("expected ticket <action> --repo <worktree> --ledger <file>".into());
    };
    if repo_flag != "--repo" || ledger_flag != "--ledger" || !PathBuf::from(repo).is_dir() {
        return Err("ticket requires --repo <worktree> --ledger <file>".into());
    }
    let action = action.to_str().ok_or("invalid ticket action")?;
    let input = if action == "reserve-id" {
        String::new()
    } else {
        io::read_to_string(io::stdin().lock())?
    };
    if matches!(action, "yield-path" | "yield-findings" | "checkpoint")
        && let Some(input) = reads::requested(&input)?
    {
        let reply = read_snapshot(&PathBuf::from(ledger), &PathBuf::from(repo), action, input)
            .map_err(|error| crate::error_chain(error.as_ref()).replace(['\r', '\n'], " "))?;
        println!("{}", serde_json::to_string(&reply)?);
        return Ok(());
    }
    let mut connection = Connection::open_with_flags(ledger, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    connection.busy_timeout(WRITE_TIMEOUT)?;
    connection.pragma_update(None, "foreign_keys", true)?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let reply = store::write(&transaction, action, &input)?;
    let output = serde_json::to_string(&reply)?;
    transaction.commit()?;
    println!("{output}");
    Ok(())
}

#[cfg(test)]
#[path = "../../tests/support/ledger_schema.rs"]
mod ledger_schema;
#[cfg(test)]
#[path = "../../tests/support/ticket_fixture.rs"]
mod ticket_fixture;

#[cfg(test)]
mod tests {
    use std::error::Error;

    use rusqlite::Connection;

    use super::PROTOCOL_VERSION;
    use super::ReaderRefusal;
    use super::ReaderRequirements;
    use super::ledger_schema::SCHEMA;
    use super::store;
    use super::store::PROTOCOL;
    use super::store::Reply;
    use super::ticket_fixture::draft;

    #[test]
    fn reader_requirements_identify_the_refusal() {
        let build = env!("CARGO_STYLE_PROGRAM_VERSION");
        for (protocol, ticket, minimum, identity, expected) in [
            (PROTOCOL_VERSION, PROTOCOL, [0; 3], build, Ok(())),
            (
                PROTOCOL_VERSION ^ 1,
                PROTOCOL,
                [0; 3],
                build,
                Err(ReaderRefusal::Protocol),
            ),
            (
                PROTOCOL_VERSION,
                PROTOCOL ^ 1,
                [0; 3],
                build,
                Err(ReaderRefusal::Protocol),
            ),
            (
                PROTOCOL_VERSION,
                PROTOCOL,
                [u64::MAX; 3],
                build,
                Err(ReaderRefusal::OlderThanMinimum),
            ),
            (
                PROTOCOL_VERSION,
                PROTOCOL,
                [0; 3],
                "another build",
                Err(ReaderRefusal::OtherBuild),
            ),
        ] {
            let requirements = ReaderRequirements {
                build: identity.to_owned(),
                protocol,
                ticket,
                minimum,
            };
            assert_eq!(requirements.check(), expected);
        }
    }

    #[test]
    fn ticket_writes_respect_the_callers_savepoint() -> Result<(), Box<dyn Error>> {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch(SCHEMA)?;
        let mut transaction = db.transaction()?;
        let reserved = store::write(&transaction, "reserve-id", "{}")?;
        assert!(matches!(reserved, Reply::Reserved { id } if id == "1"));
        let mut savepoint = transaction.savepoint()?;
        let added = store::write(&savepoint, "add", &draft().to_string())?;
        assert!(matches!(added, Reply::Queued));
        let check = |connection: &Connection, count: i64, claim: &str| {
            connection.query_row(
                "SELECT (SELECT value FROM ticket_counter) = 1
                    AND (SELECT revision FROM ledger_revision) = ?1
                    AND (SELECT build_ticket FROM held_findings) = ?2
                    AND (SELECT count(*) FROM tickets) = ?1
                    AND (SELECT count(*) FROM ticket_proposals) = ?1
                    AND (SELECT count(*) FROM ticket_batch_owners) = ?1
                    AND (SELECT count(*) FROM rule_texts) = ?1",
                (count, claim),
                |row| row.get::<_, bool>(0),
            )
        };
        assert!(check(&savepoint, 1, "1")?);
        savepoint.rollback()?;
        savepoint.commit()?;
        transaction.commit()?;
        assert!(check(&db, 0, "")?);
        Ok(())
    }
}
