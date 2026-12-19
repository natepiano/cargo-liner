//! Describe the next outcome and the writes that produce it.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;

use serde::Deserialize;
use serde::Serialize;
use serde::Serializer;
use serde::ser::Error as _;

use super::decisions::DecisionRead;
use super::phase_data::PhaseData;
use super::sync::MainChanges;
use crate::declaration_reading::DeclarationAnswer;
use crate::fact_store::FollowSpan;
use crate::fact_store::FollowSpool;
use crate::finding_anchor::FindingAnchor;
use crate::outside_rename::OutsideEvidenceLine;
use crate::outside_rename::OutsideRefusal;
use crate::outside_rename::OutsideRename;
use crate::outside_rename::RenameEvidence;
use crate::queue::reply::Observation;
use crate::queue::reply::TicketWithSiteRules;
use crate::rule_snapshot::Family;

#[derive(Serialize)]
pub(super) struct Reply<'a> {
    pub(super) schema:         u32,
    pub(super) observed:       Observation<'a>,
    pub(super) decisions_read: Vec<DecisionRead>,
    pub(super) changed:        &'a MainChanges,
    #[serde(flatten)]
    pub(super) outcome:        NextOutcome,
    pub(super) effects:        Vec<Effect>,
    pub(super) notes:          Vec<Note>,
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
        outcomes:    Vec<FollowOutcome>,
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

#[derive(Serialize)]
pub(super) struct FollowOutcome {
    pub(super) finding_id: String,
    pub(super) anchor:     FindingAnchor,
    #[serde(flatten)]
    pub(super) answer:     DeclarationAnswer,
}

/// The result of one follow, in the memo's stored form.
#[derive(Serialize, Deserialize)]
pub(super) struct FollowResult {
    pub(super) anchor:          FindingAnchor,
    pub(super) answer:          DeclarationAnswer,
    pub(super) outside_refusal: FollowOutsideRefusal,
}

/// The refusal proof for one note. Read the proof only when serializing the note.
pub(super) enum FollowNoteRefusal {
    None,
    Staged {
        spool: Rc<FollowSpool>,
        span:  FollowSpan,
    },
}

impl Serialize for FollowNoteRefusal {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use crate::stage_times::{measure, Stage};
        let refusal = match self {
            Self::None => FollowOutsideRefusal::None,
            Self::Staged { spool, span } => {
                let data = measure(Stage::SpoolRead, || spool.read(*span)).map_err(S::Error::custom)?;
                let decoded = measure(Stage::SpoolDecode, || {
                    serde_json::from_slice::<FollowResult>(&data).map(|result| result.outside_refusal)
                }).map_err(S::Error::custom)?;
                measure(Stage::DropSpool, || drop(data));
                decoded
            },
        };
        let result = refusal.serialize_note(serializer);
        measure(Stage::DropSpool, || drop(refusal));
        result
    }
}

/// The reference evidence that a follow note needs to explain a refused rename.
#[derive(Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(super) enum FollowOutsideRefusal {
    None,
    Refused { proof: Box<OutsideRefusal> },
}

impl From<OutsideRename> for FollowOutsideRefusal {
    fn from(outside: OutsideRename) -> Self {
        let OutsideRename::Read(evidence) = outside else {
            return Self::None;
        };
        match *evidence {
            RenameEvidence::Refused(proof) => Self::Refused {
                proof: Box::new(proof),
            },
            RenameEvidence::Proven(_) => Self::None,
        }
    }
}

impl FollowOutsideRefusal {
    pub(super) fn summary(&self) -> Option<String> {
        match self {
            Self::None => None,
            Self::Refused { proof } => Some(proof.evidence_line().summary()),
        }
    }

    fn serialize_note<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        #[serde(tag = "status", rename_all = "snake_case")]
        enum RefusalNote<'a> {
            None,
            Refused {
                proof:   OutsideEvidenceLine<'a>,
                summary: String,
            },
        }

        match self {
            Self::None => RefusalNote::None,
            Self::Refused { proof } => {
                let proof = crate::stage_times::measure(crate::stage_times::Stage::Evidence, || proof.evidence_line());
                let summary = proof.summary();
                RefusalNote::Refused { proof, summary }
            },
        }
        .serialize(serializer)
    }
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
        finding_id:      String,
        rule:            String,
        path:            String,
        line:            usize,
        tip:             String,
        outcome:         Box<DeclarationAnswer>,
        outside_refusal: FollowNoteRefusal,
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

#[cfg(test)]
mod tests {
    use serde_json::Error;
    use serde_json::Value;
    use serde_json::json;
    use serde_json::value::Serializer;

    use super::FollowOutsideRefusal;

    fn refusal_with_duplicate_checks() -> Value {
        let candidate = |checks| {
            json!({
                "path": "src/lib.rs",
                "declaration": {"keyword": "fn", "name": "new", "owner": {"kind": "module_item"}},
                "line": 3,
                "unchanged": 1,
                "old_nonblank_count": 2,
                "checks": checks,
            })
        };
        json!({
            "status": "refused",
            "proof": {
                "status": "not_proven",
                "mapped": {"kind": "mapped_no_declaration", "path": "src/lib.rs", "line": 1},
                "candidates": {
                    "kind": "examined_candidates",
                    "items": [
                        candidate(vec!["body check failed", "body check failed", "owner differs"]),
                        candidate(vec!["body check failed"]),
                        candidate(vec![]),
                    ],
                },
                "reasons": ["several passing files"],
            },
        })
    }

    #[test]
    fn follow_note_counts_checks_and_keeps_the_full_memo() -> Result<(), Error> {
        let stored = refusal_with_duplicate_checks();
        let refusal: FollowOutsideRefusal = serde_json::from_value(stored.clone())?;
        let note = refusal.serialize_note(Serializer)?;
        let mut expected_proof = stored["proof"].clone();
        expected_proof["candidates"] = json!({
            "kind": "examined_candidates",
            "total": 3,
            "passed": 1,
            "check_counts": {"body check failed": 2, "owner differs": 1},
            "no_checks": 1,
        });
        assert_eq!(note["proof"], expected_proof);
        assert_eq!(serde_json::to_value(refusal)?, stored);
        Ok(())
    }

    #[test]
    fn follow_note_summary_counts_each_check_once_per_candidate() -> Result<(), Error> {
        let refusal: FollowOutsideRefusal =
            serde_json::from_value(refusal_with_duplicate_checks())?;
        let note = refusal.serialize_note(Serializer)?;
        assert_eq!(
            note["proof"]["candidates"]["check_counts"]["body check failed"],
            2
        );
        assert_eq!(
            note["summary"],
            "outside rename not proved: several passing files; candidates: 3 (passed: 1, \
             body check failed: 2, owner differs: 1); mapped site src/lib.rs:1 declares no declaration"
        );
        assert_eq!(refusal.summary().as_deref(), note["summary"].as_str());
        Ok(())
    }
}
