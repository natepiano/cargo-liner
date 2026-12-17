//! Check the candidate before the ticket owner prepares publication under its lock.

use std::collections::BTreeSet;

use serde::Deserialize;
use serde::Serialize;

use super::RequestError;
use super::verify::VerifyInput;
use super::verify::VerifyPlan;
use super::verify::VerifyStep;
use crate::finding_source;
use crate::finding_source::CommitResolution;
use crate::finding_source::FindingSource;

/// The ticket owner supplies the pipeline footprint for an isolated candidate.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum View {
    Isolated { paths: BTreeSet<String> },
    Worktree,
}

#[derive(Deserialize)]
pub(super) struct Checkpoint {
    parent:       String,
    view:         View,
    verification: VerifyInput,
    progress:     Progress,
}

#[derive(Deserialize)]
#[serde(tag = "stage", rename_all = "snake_case")]
enum Progress {
    Gate,
    Verify {
        gate_status:   i32,
        completed:     Vec<StepResult>,
        documentation: Option<Documentation>,
    },
}

#[derive(Deserialize)]
struct StepResult {
    step:   VerifyStep,
    status: i32,
    tree:   Option<String>,
}

/// The caller takes the final snapshot under the publication lock after it runs doc.
#[derive(Deserialize)]
struct Documentation {
    status:  i32,
    current: Option<String>,
}

#[derive(Serialize)]
#[serde(tag = "next", rename_all = "snake_case")]
pub(super) enum Action {
    Gate {
        source_base: String,
    },
    Verify {
        step: VerifyStep,
    },
    Doc {
        read_tree: Option<String>,
    },
    Prepare {
        branch: String,
        parent: String,
        tree:   String,
        paths:  BTreeSet<String>,
    },
    Failed {
        status: i32,
    },
    Repeat {
        reason: &'static str,
    },
}

impl Checkpoint {
    pub(super) fn next(&self) -> Result<Action, RequestError> {
        let Progress::Verify {
            gate_status,
            completed,
            documentation,
        } = &self.progress
        else {
            let source_base = match self.view {
                View::Isolated { .. } => self.parent.clone(),
                View::Worktree => String::new(),
            };
            return Ok(Action::Gate { source_base });
        };
        if *gate_status != 0 {
            return Ok(Action::Failed {
                status: *gate_status,
            });
        }
        let plan = VerifyPlan::read(&self.verification)?;
        let mut steps = plan.steps.into_iter();
        for result in completed {
            if steps.next().as_ref() != Some(&result.step) {
                return Ok(Action::Repeat {
                    reason: "unexpected verification step",
                });
            }
            if result.status != 0 {
                return Ok(Action::Failed {
                    status: result.status,
                });
            }
            if result.tree.as_deref() != Some(plan.tree.as_str()) {
                return Ok(Action::Repeat {
                    reason: "tree changed during verification",
                });
            }
        }
        if let Some(step) = steps.next() {
            return Ok(Action::Verify { step });
        }
        let Some(doc) = documentation else {
            let read_tree = match self.view {
                View::Worktree => Some(self.verification.snapshot.clone()),
                View::Isolated { .. } => None,
            };
            return Ok(Action::Doc { read_tree });
        };
        if doc.status != 0 {
            return Ok(Action::Failed { status: doc.status });
        }
        self.prepare(plan.tree, doc.current.as_deref())
    }

    fn prepare(&self, tree: String, current: Option<&str>) -> Result<Action, RequestError> {
        let repo = &self.verification.repo;
        let mut source = FindingSource::open(repo)?;
        let changed = Action::Repeat {
            reason: "ticket source changed during verification",
        };
        let Some(current) = current else {
            return Ok(changed);
        };
        if !matches!(source.resolve_commit("HEAD")?, CommitResolution::Resolved(head) if head == &self.parent)
            || source.tree_id(current)? != tree
        {
            return Ok(changed);
        }
        let paths = match &self.view {
            View::Isolated { paths } => paths.clone(),
            View::Worktree => source
                .changed_paths(&self.parent, &self.verification.snapshot)?
                .iter()
                .cloned()
                .collect(),
        };
        let output = finding_source::git(repo, "symbolic-ref", &["HEAD"])?;
        let bytes = finding_source::successful("symbolic-ref", output)?;
        let branch = finding_source::git_text("symbolic-ref", &bytes)?
            .trim()
            .to_owned();
        Ok(Action::Prepare {
            branch,
            parent: self.parent.clone(),
            tree,
            paths,
        })
    }
}

/// Item 1691 supplies the pending publication and records each completed checkpoint.
#[derive(Deserialize)]
pub(super) struct Recovery {
    head:        String,
    parent:      String,
    commit:      String,
    reservation: Reservation,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Reservation {
    Active,
    Pending,
    Released,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Operation {
    MoveHead,
    UpdateIndex,
    MarkCommitted,
    Checkpoint,
    Release,
    RequireReleased,
    DeletePublicationRef,
    Finish,
}

#[derive(Serialize)]
#[serde(tag = "next", rename_all = "snake_case")]
pub(super) enum RecoveryPlan {
    Refuse,
    Resume { operations: Vec<Operation> },
}

impl Recovery {
    pub(super) fn plan(&self) -> RecoveryPlan {
        let mut operations = Vec::new();
        if self.head == self.parent {
            operations.push(Operation::MoveHead);
        } else if self.head != self.commit {
            return RecoveryPlan::Refuse;
        }
        operations.push(Operation::UpdateIndex);
        if matches!(self.reservation, Reservation::Active) {
            operations.push(Operation::MarkCommitted);
        }
        operations.push(Operation::Checkpoint);
        if matches!(self.reservation, Reservation::Active | Reservation::Pending) {
            operations.extend([Operation::Release, Operation::RequireReleased]);
        }
        operations.extend([Operation::DeletePublicationRef, Operation::Finish]);
        RecoveryPlan::Resume { operations }
    }
}
