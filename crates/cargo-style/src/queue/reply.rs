//! Write the ordered tickets and exclusions for one unit.

use std::collections::BTreeMap;

use serde::Serialize;
use serde::Serializer;

use crate::finding_source::CommitResolution;
use crate::ledger_read::LedgerRevision;
use crate::rule_snapshot::Family;
use crate::sites::ListedCoordinate;

#[derive(Serialize)]
pub(super) struct Reply<'a> {
    pub(super) schema:   u32,
    pub(super) observed: Observation<'a>,
    #[serde(flatten)]
    pub(super) outcome:  Outcome<'a>,
}

#[derive(Serialize)]
pub(super) struct Observation<'a> {
    pub(super) main_tip:        ObservedTip<'a>,
    pub(super) synced_tip:      ObservedTip<'a>,
    pub(super) unit_tip:        ObservedTip<'a>,
    pub(super) rule_pins:       BTreeMap<&'a str, &'a str>,
    pub(super) ledger_revision: LedgerRevision,
}

#[derive(Serialize)]
#[serde(untagged)]
pub(super) enum ObservedTip<'a> {
    Commit(&'a str),
    Unavailable,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(super) enum Outcome<'a> {
    Queue {
        tickets:    Vec<Ticket>,
        exclusions: Vec<Exclusion>,
    },
    Unavailable {
        prerequisite: Prerequisite<'a>,
    },
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum Prerequisite<'a> {
    Board { reason: &'a str },
}

pub(super) struct Ticket {
    pub(super) family: Family,
    pub(super) member: String,
    pub(super) files:  Vec<String>,
    pub(super) work:   TicketWork,
}

pub(super) enum TicketWork {
    Read {
        rules: Vec<String>,
    },
    Listed {
        rule:  String,
        sites: Vec<ListedCoordinate>,
    },
    Structure {
        rules: Vec<String>,
        sites: Vec<ListedCoordinate>,
        cells: Vec<(String, String)>,
    },
}

#[derive(Serialize)]
struct TicketReply<'a> {
    kind:   TicketKind,
    family: Family,
    #[serde(rename = "crate")]
    member: &'a str,
    files:  &'a [String],
    rules:  &'a [String],
    rule:   &'a str,
    sites:  &'a [ListedCoordinate],
    cells:  &'a [(String, String)],
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum TicketKind {
    Read,
    Listed,
    Structure,
}

#[derive(Serialize)]
pub(super) struct Exclusion {
    pub(super) rule:   String,
    pub(super) path:   String,
    pub(super) reason: ExclusionReason,
}

#[derive(Clone, Copy, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum ExclusionReason {
    HeldUnchangedSite,
    JudgedAtBase,
    AbsentAtBase,
    AbsentAtSyncedTip,
    RankWait { higher_family: Family },
    Busy { holder: HolderKind },
    BlockedByStructure,
    CrateOutOfScope,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum HolderKind {
    BoardReservation,
    Worktree,
    OpenTicket,
}

impl<'a> From<&'a CommitResolution> for ObservedTip<'a> {
    fn from(tip: &'a CommitResolution) -> Self {
        match tip {
            CommitResolution::Resolved(commit) => Self::Commit(commit),
            CommitResolution::Unresolved => Self::Unavailable,
        }
    }
}

impl Serialize for Ticket {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut reply = TicketReply {
            kind:   TicketKind::Read,
            family: self.family,
            member: &self.member,
            files:  &self.files,
            rules:  &[],
            rule:   "",
            sites:  &[],
            cells:  &[],
        };
        match &self.work {
            TicketWork::Read { rules } => reply.rules = rules,
            TicketWork::Listed { rule, sites } => {
                reply.kind = TicketKind::Listed;
                reply.rules = std::slice::from_ref(rule);
                reply.rule = rule;
                reply.sites = sites;
            },
            TicketWork::Structure {
                rules,
                sites,
                cells,
            } => {
                reply.kind = TicketKind::Structure;
                reply.rules = rules;
                reply.sites = sites;
                reply.cells = cells;
            },
        }
        reply.serialize(serializer)
    }
}
