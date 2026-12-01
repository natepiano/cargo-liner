//! Describe the next outcome and the writes that produce it.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::Serialize;

use super::phase_data::PhaseData;
use super::sync::MainChanges;
use crate::declaration_reading::DeclarationAnswer;
use crate::finding_anchor::FindingAnchor;
use crate::queue::reply::Observation;
use crate::queue::reply::TicketWithSiteRules;
use crate::rule_snapshot::Family;

#[derive(Serialize)]
pub(super) struct Reply<'a> {
    pub(super) schema:   u32,
    pub(super) observed: Observation<'a>,
    pub(super) changed:  &'a MainChanges,
    #[serde(flatten)]
    pub(super) outcome:  NextOutcome,
    pub(super) effects:  Vec<Effect>,
    pub(super) notes:    Vec<Note>,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(super) enum NextOutcome {
    MergeWait {
        ticket:     String,
        checkpoint: String,
        reason:     String,
        families:   Vec<FamilyReason>,
    },
    SyncWait {
        count:    usize,
        reason:   String,
        families: Vec<FamilyReason>,
    },
    Resume {
        ticket: String,
    },
    Unavailable {
        prerequisite: Prerequisite,
    },
    UnitNeedsSyncedTip {
        unit_tip:   String,
        synced_tip: String,
        families:   Vec<FamilyReason>,
    },
    MergeStyleBranchFirst {
        cell_count:   usize,
        unit_tip:     String,
        style_branch: String,
        families:     Vec<FamilyReason>,
    },
    StructureWait {
        crates:   Vec<String>,
        count:    usize,
        families: Vec<FamilyReason>,
    },
    NoWork {
        families: Vec<FamilyReason>,
    },
    Selected {
        ticket: Box<SelectedTicket>,
    },
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum Prerequisite {
    Board { reason: String },
}

#[derive(Serialize)]
pub(super) struct SelectedTicket {
    pub(super) id:        String,
    #[serde(flatten)]
    pub(super) selection: TicketWithSiteRules,
    pub(super) base:      String,
    pub(super) origin:    TicketOrigin,
    pub(super) phase:     PhaseData,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum TicketOrigin {
    New,
    Retained,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum Effect {
    AdvanceTicketCounter {
        value: i64,
    },
    TicketDrop {
        ticket: String,
        reason: String,
    },
    TicketAssign {
        ticket: String,
        branch: String,
    },
    TicketAdd {
        row: NewTicket,
    },
    WaitForSync {
        unit: String,
    },
    ClearSyncWait {
        unit: String,
    },
    WritePendingSync {
        target: String,
    },
    DeletePendingSync,
    FollowDeclarations {
        finding_ids: Vec<String>,
        tip:         String,
        outcomes:    Vec<FollowedFinding>,
    },
    Waive {
        finding_ids: Vec<String>,
        reason:      String,
    },
    Close {
        issue:  PathBuf,
        reason: String,
    },
    Refresh {
        issue:  PathBuf,
        parent: String,
    },
    /// Mark a decision as being built (`proposal_issue.py start`).
    Start {
        issue: PathBuf,
    },
    Renumber,
}

#[derive(Clone, Serialize)]
pub(super) struct FollowedFinding {
    pub(super) finding_id:      String,
    pub(super) anchor:          FindingAnchor,
    #[serde(flatten)]
    pub(super) answer:          DeclarationAnswer,
    #[serde(skip)]
    pub(super) outside_refusal: Option<String>,
}

impl Effect {
    pub(super) const fn changes_findings(&self) -> bool {
        matches!(self, Self::FollowDeclarations { .. } | Self::Waive { .. })
    }
}

#[derive(Serialize)]
pub(super) struct NewTicket {
    pub(super) id:         String,
    pub(super) unit:       String,
    #[serde(flatten)]
    pub(super) selection:  TicketWithSiteRules,
    pub(super) rule_blobs: BTreeMap<String, String>,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum Note {
    RankWait {
        path:          String,
        higher_family: Family,
    },
    UnsyncedChange {
        ticket:     String,
        path:       String,
        commit:     String,
        synced_tip: String,
    },
    AssignmentWait {
        ticket: String,
        reason: String,
    },
    Follow {
        finding_id: String,
        path:       String,
        line:       usize,
        outcome:    Box<DeclarationAnswer>,
    },
    DecisionSkip {
        issue:  PathBuf,
        reason: String,
    },
    DecisionClose {
        issue:  PathBuf,
        reason: String,
    },
    DecisionWait {
        issue:  PathBuf,
        reason: String,
    },
    FindingWait {
        issue:  PathBuf,
        path:   String,
        count:  usize,
        reason: String,
    },
    DecisionWaive {
        issue:  PathBuf,
        count:  usize,
        reason: String,
    },
    MadeBeforeDecisions {
        ticket: String,
    },
}

#[derive(Serialize)]
pub(super) struct FamilyReason {
    family: Family,
    reason: String,
}

impl NextOutcome {
    pub(super) fn merge_wait(ticket: &str, checkpoint: &str, reason: String) -> Self {
        Self::MergeWait {
            ticket: ticket.to_owned(),
            checkpoint: checkpoint.to_owned(),
            reason,
            families: Vec::new(),
        }
    }

    pub(super) const fn sync_wait(count: usize, reason: String) -> Self {
        Self::SyncWait {
            count,
            reason,
            families: Vec::new(),
        }
    }

    pub(super) fn with_family_reasons(mut self, owned: &[Family]) -> Self {
        let reason = self.family_reason();
        let (Self::MergeWait { families, .. }
        | Self::SyncWait { families, .. }
        | Self::UnitNeedsSyncedTip { families, .. }
        | Self::MergeStyleBranchFirst { families, .. }
        | Self::StructureWait { families, .. }
        | Self::NoWork { families }) = &mut self
        else {
            return self;
        };
        *families = owned
            .iter()
            .map(|&family| FamilyReason {
                family,
                reason: reason.clone(),
            })
            .collect();
        self
    }

    fn family_reason(&self) -> String {
        match self {
            Self::SyncWait { reason, .. } => wait_reason("waiting for sync", reason),
            Self::MergeWait { reason, .. } => wait_reason("waiting for merge", reason),
            Self::StructureWait { crates, .. } => {
                format!("waiting for structure: {}", crates.join(", "))
            },
            Self::MergeStyleBranchFirst { .. } | Self::UnitNeedsSyncedTip { .. } => {
                "merge the style branch first".to_owned()
            },
            _ => "no available work".to_owned(),
        }
    }

    pub(super) fn take_family_reasons(&mut self) -> Vec<FamilyReason> {
        match self {
            Self::MergeWait { families, .. }
            | Self::SyncWait { families, .. }
            | Self::UnitNeedsSyncedTip { families, .. }
            | Self::MergeStyleBranchFirst { families, .. }
            | Self::StructureWait { families, .. }
            | Self::NoWork { families } => std::mem::take(families),
            _ => Vec::new(),
        }
    }
}

fn wait_reason(label: &str, reason: &str) -> String {
    if reason.is_empty() {
        label.to_owned()
    } else {
        format!("{label} ({reason})")
    }
}
