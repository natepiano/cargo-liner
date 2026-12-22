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
use serde_json::Value;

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

impl ReaderRequirements {
    pub(crate) fn check(&self) -> Result<(), String> {
        let number = |part: &str| part.parse::<u64>().map_err(|error| error.to_string());
        let version = [
            number(env!("CARGO_PKG_VERSION_MAJOR"))?,
            number(env!("CARGO_PKG_VERSION_MINOR"))?,
            number(env!("CARGO_PKG_VERSION_PATCH"))?,
        ];
        if self.protocol != PROTOCOL_VERSION || self.ticket != store::PROTOCOL {
            return Err("cargo-style protocol mismatch".into());
        }
        if version < self.minimum {
            return Err("cargo-style is older than the minimum version".into());
        }
        if self.build != env!("CARGO_STYLE_PROGRAM_VERSION") {
            return Err("cargo-style and the ticket extension come from different builds".into());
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
    if matches!(action, "yield-path" | "yield-findings" | "checkpoint") && reads::requested(&input)?
    {
        let request: Value = serde_json::from_str(&input)?;
        let input = if request["operation"] == "checked_read" {
            let requirements: ReaderRequirements =
                serde_json::from_value(request["requirements"].clone())?;
            requirements.check()?;
            request["request"].as_str().ok_or("missing ticket read")?
        } else {
            input.as_str()
        };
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
