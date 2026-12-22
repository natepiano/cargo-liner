//! Read a finding's declaration at the synced tip.

use std::cell::OnceCell;
use std::path::Path;

use serde::Deserialize;
use serde::Serialize;

use super::approvals::ApprovalSnapshot;
use super::approvals::ReadAnswer;
use super::approvals::ReadAnswers;
use super::branches::Branches;
use super::branches::Stop;
use super::built;
use super::built::BuiltFailure;
use super::built::BuiltRename;
use super::outcome::DeclarationOutcome;
use super::outcome::FilingEligibility;
use super::outcome::FilingEvidence;
use super::outcome::OutsideEvidence;
use super::outcome::RemovedDeclaration;
use crate::finding_anchor::FindingAnchor;
use crate::finding_source::FindingSource;
use crate::finding_source::FindingSourceFailure;
use crate::ledger_read::BuiltRow;
use crate::ledger_read::FindingFollow;
use crate::ledger_read::FindingKind;
use crate::ledger_read::HeldSite;
use crate::original_site::OriginalSite;
use crate::original_site::SourceCoordinate;
use crate::outside_rename::OutsideReader;
use crate::outside_rename::OutsideRename;
use crate::outside_rename::OutsideSourceFailure;
use crate::relocation_ledger::JudgingState;
use crate::relocation_ledger::RelocationFindingState;
use crate::rename_applied::AppliedError;
use crate::rename_classifiers::FileRenamePlan;
use crate::same_declaration::InPlaceBasis;
use crate::same_declaration::NotReadCause;
use crate::same_declaration::RelocationReader;
use crate::same_declaration::SameDeclaration;
use crate::tip_reads;
use crate::tip_reads::CapturedReads;

/// One reply's approvals and built findings.
pub(crate) struct DeclarationReader {
    approvals: ApprovalSnapshot,
    rows:      Vec<BuiltRow>,
    /// The built renames, read at the first finding that needs them.
    renames:   OnceCell<(Vec<BuiltRename>, CapturedReads)>,
}

/// The proofs of one finding that its declaration reading starts from.
pub(crate) struct DeclarationInput<'a> {
    pub(crate) held:          &'a HeldSite,
    pub(crate) anchor:        &'a FindingAnchor,
    pub(crate) original_site: &'a OriginalSite,
    pub(crate) same:          &'a SameDeclaration,
    pub(crate) removed_file:  Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct DeclarationAnswer {
    pub(crate) declaration: DeclarationOutcome,
    site_evidence:          FilingEvidence,
    approvals:              Vec<ReadAnswer>,
}

impl DeclarationAnswer {
    pub(crate) const fn unchanged_site(&self) -> Option<&SourceCoordinate> {
        match &self.site_evidence {
            FilingEvidence::Site(OriginalSite::Unchanged { site, .. })
                if matches!(self.declaration, DeclarationOutcome::FindingSite) =>
            {
                Some(site)
            },
            _ => None,
        }
    }

    pub(crate) const fn filing_eligibility(&self) -> FilingEligibility {
        match self.site_evidence {
            FilingEvidence::Site(OriginalSite::Unchanged { .. })
            | FilingEvidence::WithoutHistory { .. } => FilingEligibility::Eligible,
            _ => FilingEligibility::Refused,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum DeclarationFailure {
    #[error(transparent)]
    Source(FindingSourceFailure),
    #[error(transparent)]
    Applied(AppliedError),
    #[error(transparent)]
    Outside(#[from] OutsideSourceFailure),
    #[error("cannot read built finding {id} at {path} against {tip}")]
    Built {
        id:     String,
        path:   String,
        tip:    String,
        source: Box<FindingSourceFailure>,
    },
}

impl DeclarationReader {
    pub(crate) const fn new(approvals: ApprovalSnapshot, rows: Vec<BuiltRow>) -> Self {
        Self {
            approvals,
            rows,
            renames: OnceCell::new(),
        }
    }

    pub(crate) fn prepare_endpoints(
        &mut self,
        source: &mut FindingSource<'_>,
        relocation: &mut RelocationReader,
        tip: &str,
    ) -> Result<serde_json::Value, DeclarationFailure> {
        let (declarations, _) = relocation.source_readers();
        let mut endpoints = serde_json::Map::new();
        let mut renames = Vec::new();
        for row in &self.rows {
            let (result, reads) = super::refill::capture(tip, || {
                built::read_renames(std::slice::from_ref(row), source, declarations)
            });
            let items = result.map_err(|failure| DeclarationFailure::Built {
                id:     failure.id,
                path:   failure.path,
                tip:    tip.to_owned(),
                source: Box::new(failure.source),
            })?;
            endpoints.insert(row.id.clone(), super::refill::endpoints(reads, &items));
            renames.extend(items);
        }
        self.renames
            .get_or_init(|| (renames, CapturedReads::Unknown));
        Ok(serde_json::Value::Object(endpoints))
    }

    pub(crate) fn missing_rename_source(
        source: &mut FindingSource<'_>,
        tip: &str,
        held: &HeldSite,
    ) -> Result<Option<String>, FindingSourceFailure> {
        let finding = &held.finding;
        let relocation = &held.relocation;
        if !matches!(finding.edit.kind, FindingKind::Rename)
            || matches!(relocation.finding, RelocationFindingState::Closed)
            || matches!(relocation.finding, RelocationFindingState::Unfiled)
                && matches!(relocation.judging, JudgingState::AssignedOrCheckpointed)
            || Path::new(&finding.anchor.path)
                .extension()
                .is_none_or(|extension| extension != "rs")
        {
            return Ok(None);
        }
        let judged_path = match &finding.follow {
            FindingFollow::Followed { from_path, .. } if !from_path.is_empty() => from_path,
            FindingFollow::Followed { .. } | FindingFollow::NotFollowed {} => &finding.anchor.path,
        };
        let tip = source.tip(tip)?;
        Ok(FileRenamePlan::missing_source(
            judged_path,
            &finding.edit,
            |path| tip.blob(path).is_some(),
        ))
    }

    pub(crate) fn read(
        &mut self,
        source: &mut FindingSource<'_>,
        relocation: &mut RelocationReader,
        outside: &mut OutsideReader,
        tip: &str,
        input: &DeclarationInput<'_>,
    ) -> Result<(OutsideRename, DeclarationAnswer), DeclarationFailure> {
        let mut answers = ReadAnswers::default();
        let (outside, outcome) = if let Some(path) = &input.removed_file {
            (
                OutsideRename::NotApplicable,
                Ok(DeclarationOutcome::Removed {
                    declaration: RemovedDeclaration::File(path.clone()),
                    evidence:    OutsideEvidence::None,
                }),
            )
        } else {
            self.outcome(source, relocation, outside, tip, input, &mut answers)?
        };
        let declaration = match outcome {
            Ok(outcome) => outcome,
            Err(Stop::Unobserved(path)) => DeclarationOutcome::ApprovalUnobserved { path },
            Err(Stop::Source(failure)) => return Err(DeclarationFailure::Source(failure)),
            Err(Stop::Outside(failure)) => return Err(DeclarationFailure::Outside(failure)),
            Err(Stop::Applied(failure)) => return Err(DeclarationFailure::Applied(failure)),
            Err(Stop::Built(BuiltFailure { id, path, source })) => {
                return Err(DeclarationFailure::Built {
                    id,
                    path,
                    tip: tip.to_owned(),
                    source: Box::new(source),
                });
            },
        };
        let site_evidence = FilingEvidence::from((&declaration, input));
        Ok((
            outside,
            DeclarationAnswer {
                declaration,
                site_evidence,
                approvals: answers.into_answers(),
            },
        ))
    }

    fn outcome(
        &mut self,
        source: &mut FindingSource<'_>,
        relocation: &mut RelocationReader,
        outside: &mut OutsideReader,
        tip: &str,
        input: &DeclarationInput<'_>,
        answers: &mut ReadAnswers,
    ) -> Result<(OutsideRename, Result<DeclarationOutcome, Stop>), OutsideSourceFailure> {
        let not_proven = OutsideEvidence::OutsideRenameNotProven;
        let finding = &input.held.finding;
        let declaration = match input.same {
            SameDeclaration::NotRead {
                cause: NotReadCause::Unread,
            } => DeclarationOutcome::NotRead,
            SameDeclaration::NotRead {
                cause: NotReadCause::UnnamedLine,
            } => after_refusal(DeclarationOutcome::NotRead, input.original_site),
            SameDeclaration::InPlace {
                basis: InPlaceBasis::UnchangedPath,
            } => DeclarationOutcome::InPlace,
            SameDeclaration::InPlace {
                basis: InPlaceBasis::MatchingItem,
            } => after_refusal(DeclarationOutcome::InPlace, input.original_site),
            SameDeclaration::Moved {
                declaration,
                path,
                line,
            } => DeclarationOutcome::Moved {
                declaration: declaration.clone(),
                path:        path.clone(),
                line:        *line,
            },
            SameDeclaration::SeveralDestinations { declaration, paths } => {
                DeclarationOutcome::SeveralFiles {
                    declaration: declaration.clone(),
                    paths:       paths.clone(),
                    evidence:    not_proven,
                }
            },
            SameDeclaration::AnotherCrate { declaration, path } => {
                DeclarationOutcome::AnotherCrate {
                    declaration: declaration.clone(),
                    path:        path.clone(),
                    evidence:    not_proven,
                }
            },
            SameDeclaration::TraitIdentityUncertain { declaration } => {
                DeclarationOutcome::TraitIdentityUncertain {
                    declaration: declaration.clone(),
                }
            },
            SameDeclaration::OpenBuild { ticket } => DeclarationOutcome::KeptForOpenBuild {
                ticket: ticket.clone(),
            },
            SameDeclaration::StatementNotFollowed {
                declaration,
                path,
                reason,
            } => DeclarationOutcome::StatementNotFollowed {
                declaration: declaration.clone(),
                path:        path.clone(),
                reason:      *reason,
            },
            SameDeclaration::NoDestination {
                declaration,
                original,
            } => {
                let mut evidence = OutsideRename::NotApplicable;
                let read = original.read();
                let outcome = (|| {
                    let Self {
                        approvals,
                        rows,
                        renames,
                    } = self;
                    let renames = read_renames(renames, rows, source, relocation)?;
                    let branches = Branches {
                        tip: source.tip(tip)?,
                        changed: source.changed_paths(read, tip)?,
                        source,
                        relocation,
                        approvals,
                        answers,
                        renames,
                        rows,
                        finding,
                        state: &input.held.relocation.finding,
                        read,
                        tip_commit: tip,
                    };
                    branches.outcome(original, declaration, outside, &mut evidence)
                })();
                return Ok((evidence, outcome));
            },
        };
        let proof = outside.prove(
            source,
            relocation,
            tip,
            &finding.anchor,
            input.anchor,
            input.same,
        )?;
        Ok((proof, Ok(declaration)))
    }
}

fn read_renames<'r>(
    renames: &'r OnceCell<(Vec<BuiltRename>, CapturedReads)>,
    rows: &[BuiltRow],
    source: &mut FindingSource<'_>,
    relocation: &mut RelocationReader,
) -> Result<&'r [BuiltRename], Stop> {
    if let Some((read, reads)) = renames.get() {
        tip_reads::replay(reads);
        return Ok(read);
    }
    let (declarations, _) = relocation.source_readers();
    let (read, reads) = tip_reads::capture(|| {
        super::refill::separate(|| built::read_renames(rows, source, declarations))
    });
    let read = read.map_err(Stop::Built)?;
    Ok(&renames.get_or_init(|| (read, reads)).0)
}

/// A refused declaration proof keeps the finding's original site when that site is unchanged.
fn after_refusal(outcome: DeclarationOutcome, site: &OriginalSite) -> DeclarationOutcome {
    if matches!(site, OriginalSite::Unchanged { .. }) {
        return DeclarationOutcome::FindingSite;
    }
    outcome
}
