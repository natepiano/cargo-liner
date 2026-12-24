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
mod quiet;
mod reads;
mod recheck;
mod store;
mod test_files;
mod unfold;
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
mod tests {
    use super::PROTOCOL_VERSION;
    use super::ReaderRefusal;
    use super::ReaderRequirements;
    use super::store::PROTOCOL;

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
}
