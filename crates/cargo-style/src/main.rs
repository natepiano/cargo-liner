//! `cargo-style` reads facts from Rust blobs in Git commits for the style refill.
//!
//! It reads one JSON request on stdin: `{"repository": <path>, "commits": [<full ids>], "facts":
//! [<kinds>]}`. It writes one JSON line on stdout for each blob and fact kind, in blob id order:
//! `{"blob": <id>, "fact": <kind>, "value": <value>}`, or `"unreadable": "not_utf8"` in place of
//! the value. Each fact matches the Python reader in `scripts/style` that it ports.
//! `RAYON_NUM_THREADS` sets the thread count; the default is one thread for each CPU.

mod applied_tickets;
mod binding;
mod blob_reader;
mod cache_constants;
mod commit_ancestry;
mod constants;
mod coverage;
mod declaration_reading;
mod declaration_source;
mod declarations;
mod enclosing_items;
mod error;
mod fact_store;
mod facts;
mod finding;
mod finding_anchor;
mod finding_source;
mod footprint;
mod git_objects;
mod history_reader;
mod home_path;
mod ledger_read;
mod lint_records;
mod machine_config;
mod module_scan;
mod module_sites;
mod name_sites;
mod next;
mod original_site;
mod outside_bindings;
mod outside_mapping;
mod outside_reads;
mod outside_rename;
mod proposal_withdrawal;
mod queue;
mod relocation_ledger;
mod rename_admission;
mod rename_applied;
mod rename_classifiers;
mod request;
mod retained_reads;
mod rule_snapshot;
mod same_declaration;
mod site_ledger;
mod sites;
mod source_lines;
mod source_sites;
mod sqlite_read;
mod stage_times;
mod stage_times_constants;
mod state_directory;
mod ticket;
mod ticket_work;
mod tip_reads;
mod tip_view;
mod tokenizer;
mod trait_identity;
mod tree_changes;
mod tree_inventory;
mod unicode_tables;
mod word_syntax;

use std::error::Error;
use std::ffi::OsStr;
use std::ffi::OsString;
use std::process::ExitCode;
use std::vec::IntoIter;

use libc::LC_CTYPE;

use crate::constants::PROTOCOL_VERSION;
use crate::constants::STYLE_SUBCOMMAND;
use crate::constants::VERSION_FLAG;
use crate::finding::FINDING_SUBCOMMAND;
use crate::finding::FindingRequest;
use crate::request::Request;
use crate::sites::SITES_SUBCOMMAND;

/// The operation selected by a direct call or the Cargo subcommand.
enum ReaderCommand {
    Coverage(IntoIter<OsString>),
    Facts,
    Finding(IntoIter<OsString>),
    LintRecords(IntoIter<OsString>),
    Next(IntoIter<OsString>),
    ProposalWithdrawal(IntoIter<OsString>),
    Queue(IntoIter<OsString>),
    Sites(IntoIter<OsString>),
    Ticket(IntoIter<OsString>),
    TicketWork(IntoIter<OsString>),
    Version,
}

impl From<Vec<OsString>> for ReaderCommand {
    fn from(arguments: Vec<OsString>) -> Self {
        let mut arguments = arguments.into_iter();
        let first = arguments.next();
        let operation = if first.as_deref() == Some(OsStr::new(STYLE_SUBCOMMAND)) {
            arguments.next()
        } else {
            first
        };
        match operation.as_deref() {
            Some(argument) if argument == OsStr::new(constants::COVERAGE_SUBCOMMAND) => {
                Self::Coverage(arguments)
            },
            Some(argument) if argument == OsStr::new(VERSION_FLAG) => Self::Version,
            Some(argument) if argument == OsStr::new(FINDING_SUBCOMMAND) => {
                Self::Finding(arguments)
            },
            Some(argument) if argument == OsStr::new(lint_records::SUBCOMMAND) => {
                Self::LintRecords(arguments)
            },
            Some(argument) if argument == OsStr::new(next::SUBCOMMAND) => Self::Next(arguments),
            Some(argument) if argument == OsStr::new(proposal_withdrawal::SUBCOMMAND) => {
                Self::ProposalWithdrawal(arguments)
            },
            Some(argument) if argument == OsStr::new(queue::SUBCOMMAND) => Self::Queue(arguments),
            Some(argument) if argument == OsStr::new(SITES_SUBCOMMAND) => Self::Sites(arguments),
            Some(argument) if argument == OsStr::new(ticket::SUBCOMMAND) => Self::Ticket(arguments),
            Some(argument) if argument == OsStr::new(ticket_work::SUBCOMMAND) => {
                Self::TicketWork(arguments)
            },
            _ => Self::Facts,
        }
    }
}

#[allow(
    unsafe_code,
    reason = "The process selects the host locale before it starts reader threads."
)]
fn main() -> ExitCode {
    match ReaderCommand::from(std::env::args_os().skip(1).collect::<Vec<_>>()) {
        ReaderCommand::Coverage(arguments) => return coverage::run(arguments),
        ReaderCommand::LintRecords(arguments) => return lint_records::run(arguments),
        ReaderCommand::Next(arguments) => return stage_times::record(|| next::run(arguments)),
        ReaderCommand::ProposalWithdrawal(arguments) => return proposal_withdrawal::run(arguments),
        ReaderCommand::Queue(arguments) => return queue::run(arguments),
        ReaderCommand::Ticket(arguments) => return ticket::run(arguments),
        ReaderCommand::TicketWork(arguments) => return ticket_work::run(arguments),
        ReaderCommand::Version => {
            println!(
                "cargo-style {} protocol {PROTOCOL_VERSION}",
                env!("CARGO_PKG_VERSION")
            );
            return ExitCode::SUCCESS;
        },
        ReaderCommand::Finding(arguments) => {
            return match FindingRequest::parse(arguments).and_then(FindingRequest::answer) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!(
                        "cargo-style: {}",
                        error_chain(&error).replace(['\r', '\n'], " ")
                    );
                    ExitCode::FAILURE
                },
            };
        },
        ReaderCommand::Facts => {},
        ReaderCommand::Sites(arguments) => {
            return match sites::SitesRequest::parse(arguments).and_then(sites::SitesRequest::answer)
            {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!(
                        "cargo-style: {}",
                        error_chain(&error).replace(['\r', '\n'], " ")
                    );
                    ExitCode::FAILURE
                },
            };
        },
    }

    // SAFETY: The locale changes before the reader starts any worker threads.
    unsafe {
        libc::setlocale(LC_CTYPE, c"".as_ptr());
    }

    match Request::read().and_then(Request::answer) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("cargo-style: {}", error_chain(&error));
            ExitCode::FAILURE
        },
    }
}

fn error_chain(error: &(dyn Error + 'static)) -> String {
    std::iter::successors(Some(error), |&cause| cause.source())
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(": ")
}
