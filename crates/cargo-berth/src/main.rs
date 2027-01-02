//! `cargo-berth` — a git-worktree reservation engine.

macro_rules! declare_wire_enum {
    (
        $(#[$enum_metadata:meta])*
        $visibility:vis enum $name:ident {
            $(
                $(#[$variant_metadata:meta])*
                $variant:ident => $wire_name:literal;
            )+
        }
    ) => {
        $(#[$enum_metadata])*
        $visibility enum $name {
            $($(#[$variant_metadata])* $variant,)+
        }

    };
}

mod alert;
mod answer;
mod board;
mod cli;
mod config;
mod constants;
mod coordination_identity;
mod drift;
mod edge;
mod exit;
mod feedback_effect;
#[cfg(test)]
#[path = "../tests/support/fixtures/unit.rs"]
mod fixtures;
mod gate;
mod gate_timing;
mod git;
mod holder_times;
mod hook;
mod ids;
mod kept_work;
mod ledger;
mod output;
#[cfg(test)]
mod output_contract;
mod pass_times;
mod presentation;
mod reconcile;
mod record_times;
mod recovery;
mod reservation;
mod scope;
mod session;
mod slow_call;
mod target_upstreams;
#[cfg(test)]
mod test_work;
mod told_incursion;
mod unconfirmed_merge;
mod uncovered_work;
mod unread_holder;
mod verb;
mod worktree;

use std::process::ExitCode;

fn main() -> ExitCode { cli::Cli::parse_arguments().run() }
