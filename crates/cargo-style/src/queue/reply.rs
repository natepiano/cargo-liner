//! Write the ordered tickets and exclusions for one unit.

use std::collections::BTreeMap;
use std::io;
use std::io::Write as _;
use std::path::PathBuf;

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
pub(crate) struct Observation<'a> {
    pub(crate) main_tip:        ObservedTip<'a>,
    pub(crate) synced_tip:      ObservedTip<'a>,
    pub(crate) unit_tip:        ObservedTip<'a>,
    pub(crate) rule_pins:       BTreeMap<&'a str, &'a str>,
    pub(crate) ledger_revision: LedgerRevision,
}

#[derive(Serialize)]
#[serde(untagged)]
pub(crate) enum ObservedTip<'a> {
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

#[derive(Clone)]
pub(crate) struct Ticket {
    pub(crate) family: Family,
    pub(crate) member: String,
    pub(crate) files:  Vec<String>,
    pub(crate) work:   TicketWork,
}

#[derive(Clone)]
pub(crate) enum TicketWork {
    Read {
        rules: Vec<String>,
    },
    Listed {
        rule:  String,
        rules: Vec<String>,
        sites: Vec<ListedCoordinate>,
    },
    Structure {
        rules: Vec<String>,
        sites: Vec<RuleCoordinate>,
        cells: Vec<(String, String)>,
    },
    Proposal {
        rules:     Vec<String>,
        decisions: ProposalDecisions,
    },
}

/// The approved decisions a `TicketWork::Proposal` builds, as the `tickets.proposal`,
/// `ticket_proposals` and `tickets.finding_ids` columns store them.
#[derive(Clone, Serialize)]
pub(crate) struct ProposalDecisions {
    pub(crate) proposal:    PathBuf,
    pub(crate) proposals:   Vec<PathBuf>,
    pub(crate) finding_ids: Vec<String>,
}

#[derive(Clone, serde::Deserialize)]
pub(crate) struct RuleCoordinate {
    pub(super) rule:       String,
    #[serde(flatten)]
    pub(crate) coordinate: ListedCoordinate,
}

#[derive(Serialize)]
struct SiteReply<'a> {
    #[serde(skip_serializing_if = "str::is_empty")]
    rule:       &'a str,
    #[serde(flatten)]
    coordinate: &'a ListedCoordinate,
}

#[derive(Serialize)]
struct TicketReply<'a> {
    kind:      TicketKind,
    family:    Family,
    #[serde(rename = "crate")]
    member:    &'a str,
    files:     &'a [String],
    rules:     &'a [String],
    rule:      &'a str,
    sites:     Vec<SiteReply<'a>>,
    cells:     &'a [(String, String)],
    #[serde(flatten)]
    decisions: Option<&'a ProposalDecisions>,
}

#[derive(Clone, Copy, Eq, PartialEq, serde::Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TicketKind {
    Read,
    Listed,
    Structure,
    Proposal,
}

impl TicketKind {
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Listed => "listed",
            Self::Structure => "structure",
            Self::Proposal => "proposal",
        }
    }
}

impl TicketWork {
    pub(crate) const fn kind(&self) -> TicketKind {
        match self {
            Self::Read { .. } => TicketKind::Read,
            Self::Listed { .. } => TicketKind::Listed,
            Self::Structure { .. } => TicketKind::Structure,
            Self::Proposal { .. } => TicketKind::Proposal,
        }
    }

    pub(crate) fn rules(&self) -> &[String] {
        match self {
            Self::Read { rules }
            | Self::Listed { rules, .. }
            | Self::Structure { rules, .. }
            | Self::Proposal { rules, .. } => rules,
        }
    }

    pub(crate) fn listed_rule(&self) -> &str {
        match self {
            Self::Listed { rule, .. } => rule,
            _ => "",
        }
    }
}

#[derive(Serialize)]
pub(crate) struct Exclusion {
    pub(super) rule:   String,
    pub(super) path:   String,
    pub(super) reason: ExclusionReason,
}

#[derive(Clone, Copy, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum ExclusionReason {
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
pub(crate) enum HolderKind {
    BoardReservation,
    Worktree,
    OpenTicket,
    QueuedStructure,
}

impl<'a> From<&'a CommitResolution> for ObservedTip<'a> {
    fn from(tip: &'a CommitResolution) -> Self {
        match tip {
            CommitResolution::Resolved(commit) => Self::Commit(commit),
            CommitResolution::Unresolved => Self::Unavailable,
        }
    }
}

pub(crate) struct TicketWithSiteRules(pub(crate) Ticket);

#[derive(Clone, Copy)]
enum SiteFields {
    Coordinate,
    WithRule,
}

impl Ticket {
    fn reply(&self, fields: SiteFields) -> TicketReply<'_> {
        let site = |rule, coordinate| SiteReply {
            rule: match fields {
                SiteFields::Coordinate => "",
                SiteFields::WithRule => rule,
            },
            coordinate,
        };
        let (sites, cells) = match &self.work {
            TicketWork::Read { .. } | TicketWork::Proposal { .. } => (Vec::new(), [].as_slice()),
            TicketWork::Listed { rule, sites, .. } => (
                sites
                    .iter()
                    .map(|coordinate| site(rule.as_str(), coordinate))
                    .collect(),
                [].as_slice(),
            ),
            TicketWork::Structure { sites, cells, .. } => (
                sites
                    .iter()
                    .map(|item| site(item.rule.as_str(), &item.coordinate))
                    .collect(),
                cells.as_slice(),
            ),
        };
        TicketReply {
            kind: self.work.kind(),
            family: self.family,
            member: &self.member,
            files: &self.files,
            rules: self.work.rules(),
            rule: self.work.listed_rule(),
            sites,
            cells,
            decisions: match &self.work {
                TicketWork::Proposal { decisions, .. } => Some(decisions),
                TicketWork::Read { .. }
                | TicketWork::Listed { .. }
                | TicketWork::Structure { .. } => None,
            },
        }
    }
}

impl Serialize for Ticket {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.reply(SiteFields::Coordinate).serialize(serializer)
    }
}

impl Serialize for TicketWithSiteRules {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.reply(SiteFields::WithRule).serialize(serializer)
    }
}

pub(crate) fn write_line(line: &[u8]) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    stdout.write_all(line)?;
    stdout.write_all(b"\n")?;
    Ok(())
}
