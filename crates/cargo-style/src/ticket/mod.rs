//! Read and write tickets in an existing style ledger.

mod assignment;
mod create;
mod edits;
mod maintenance;
mod merge;
mod publication;
mod reads;
mod store;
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

pub(crate) const SUBCOMMAND: &str = "ticket";
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);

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
        let mut connection = Connection::open_with_flags(ledger, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        connection.busy_timeout(WRITE_TIMEOUT)?;
        let reply = reads::read(&mut connection, &PathBuf::from(repo), action, &input)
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
