//! Handle the `finding` command and write its single JSON reply.

use std::collections::HashMap;
use std::collections::HashSet;
use std::ffi::OsString;
use std::io;
use std::io::Error;
use std::io::Write as _;
use std::path::Path;
use std::path::PathBuf;
use std::rc::Rc;

use rusqlite::Connection;
use serde::Serialize;
use serde_json::Value;

use super::constants::FINDING_LEDGER_FLAG;
use super::constants::FINDING_REPO_FLAG;
use super::withdrawal::FINDING_WITHDRAW_FLAG;
use super::withdrawal::WithdrawalReply;
use crate::binding::AppliedCompanions;
use crate::constants::FINDING_APPROVALS_FLAG;
use crate::constants::FINDING_BASE_FLAG;
use crate::constants::FINDING_PROOF_REPLY_SCHEMA;
use crate::constants::FINDING_RENAME_ONLY_FLAG;
use crate::constants::FINDING_RENAME_POLICY_FLAG;
use crate::constants::FINDING_RENAME_TARGET_FLAG;
use crate::constants::FINDING_REPLY_SCHEMA;
use crate::constants::FINDING_RULES_FLAG;
use crate::coverage::CoverageError;
use crate::declaration_reading::ApprovalFailure;
use crate::declaration_reading::ApprovalSnapshot;
use crate::declaration_reading::DeclarationAnswer;
use crate::declaration_reading::DeclarationFailure;
use crate::declaration_reading::DeclarationInput;
use crate::declaration_reading::DeclarationReader;
use crate::declaration_reading::FilingEligibility;
use crate::declaration_reading::refill;
use crate::finding_anchor::FindingAnchor;
use crate::finding_anchor::NeedsJudgmentReason;
use crate::finding_source::CommitResolution;
use crate::finding_source::FindingSource;
use crate::finding_source::FindingSourceFailure;
use crate::footprint::Footprint;
use crate::footprint::FootprintBase;
use crate::footprint::FootprintError;
use crate::footprint::FootprintReader;
use crate::ledger_read::BuiltRow;
use crate::ledger_read::FindingEdit;
use crate::ledger_read::FindingKind;
use crate::ledger_read::FindingLookup;
use crate::ledger_read::FindingSync;
use crate::ledger_read::HeldAnchor;
use crate::ledger_read::HeldRename;
use crate::ledger_read::HeldSite;
use crate::ledger_read::LedgerReadFailure;
use crate::ledger_read::LedgerRevision;
use crate::ledger_read::LedgerSnapshot;
use crate::ledger_read::RenameProofTarget;
use crate::original_site::OriginalSite;
use crate::original_site::SiteProofError;
use crate::original_site::SiteReader;
use crate::outside_rename::OutsideReader;
use crate::outside_rename::OutsideRename;
use crate::outside_rename::OutsideSourceFailure;
use crate::relocation_ledger::LinkedBuild;
use crate::rename_admission;
use crate::rename_admission::AdmissionError;
use crate::rename_admission::PolicyInput;
use crate::rename_admission::RenameAdmission;
use crate::rename_applied::AppliedError;
use crate::rename_applied::AppliedReader;
use crate::rename_applied::AppliedReading;
use crate::rename_applied::RenameApplied;
use crate::rule_snapshot::RuleSnapshot;
use crate::rule_snapshot::RuleSnapshotFailure;
use crate::same_declaration::NotReadCause;
use crate::same_declaration::RelocationFailure;
use crate::same_declaration::RelocationReader;
use crate::same_declaration::SameDeclaration;
use crate::sites::CatalogFailure;
use crate::stage_times;

/// The repository, ledger, and ordered IDs requested by `cargo style finding`.
pub(crate) struct FindingRequest {
    repo:   PathBuf,
    ledger: PathBuf,
    scope:  FindingScope,
    ids:    Vec<String>,
    policy: PolicyInput,
    base:   RequestedBase,
    target: RequestedRenameTarget,
}

enum FindingScope {
    Withdraw,
    RenameOnly,
    Anchor,
    OriginalSite {
        rules:     PathBuf,
        approvals: ApprovalSource,
    },
}

/// Where the user's answers on decision files come from.
enum ApprovalSource {
    File(PathBuf),
    NoFile,
}

enum RequestedBase {
    SyncedOnly,
    Revision(String),
}

enum RequestedRenameTarget {
    SyncedTip,
    Revision(String),
}

impl RequestedRenameTarget {
    fn resolve(self, source: &mut FindingSource<'_>) -> Result<RenameProofTarget, FindingFailure> {
        match self {
            Self::SyncedTip => Ok(RenameProofTarget::SyncedTip),
            Self::Revision(revision) => match source.resolve_commit(&revision)? {
                CommitResolution::Resolved(commit) => Ok(RenameProofTarget::Commit(commit.clone())),
                CommitResolution::Unresolved => {
                    Err(FindingFailure::UnresolvedRenameTarget(revision))
                },
            },
        }
    }
}

impl RequestedBase {
    fn reader<'a>(
        self,
        repo: &'a Path,
        tip: &str,
        source: &mut FindingSource<'_>,
    ) -> Result<FootprintReader<'a>, FindingFailure> {
        let base = match self {
            Self::SyncedOnly => FootprintBase::SyncedOnly,
            Self::Revision(revision) => match source.resolve_commit(&revision)? {
                CommitResolution::Resolved(commit) => FootprintBase::WithBase(commit.clone()),
                CommitResolution::Unresolved => {
                    return Err(FindingFailure::UnresolvedBase(revision));
                },
            },
        };
        Ok(FootprintReader::new(repo, tip.to_owned(), base)?)
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum FindingFailure {
    #[error(
        "usage: cargo style finding --repo <path> --ledger <ledger.sqlite> {{ --withdraw | [--rules <rules.json> [--approvals <approvals.json>]] [--rename-policy <rename_policy.toml>] [--base <commit> | --rename-only] [--rename-target <commit>] <finding id>... }}"
    )]
    Usage,
    #[error("cannot resolve finding base {0:?} to a commit")]
    UnresolvedBase(String),
    #[error("cannot resolve finding rename target {0:?} to a commit")]
    UnresolvedRenameTarget(String),
    #[error(transparent)]
    Ledger(#[from] LedgerReadFailure),
    #[error(transparent)]
    Source(#[from] FindingSourceFailure),
    #[error(transparent)]
    Rules(#[from] RuleSnapshotFailure),
    #[error(transparent)]
    Catalog(#[from] CatalogFailure),
    #[error(transparent)]
    SupersedingJudgment(#[from] CoverageError),
    #[error(transparent)]
    Site(#[from] SiteProofError),
    #[error(transparent)]
    Approvals(#[from] ApprovalFailure),
    #[error("cannot read declaration for {path} from {commit} to {synced_tip}")]
    Declaration {
        path:       String,
        commit:     String,
        synced_tip: String,
        source:     Box<DeclarationFailure>,
    },
    #[error(transparent)]
    Built(Box<DeclarationFailure>),
    #[error("cannot prove declaration relocation for {path} from {commit} to {synced_tip}")]
    Relocation {
        path:       String,
        commit:     String,
        synced_tip: String,
        source:     Box<RelocationFailure>,
    },
    #[error("cannot prove outside rename for {path} from {commit} to {synced_tip}")]
    OutsideRename {
        path:       String,
        commit:     String,
        synced_tip: String,
        source:     Box<OutsideSourceFailure>,
    },
    #[error(transparent)]
    Footprint(#[from] FootprintError),
    #[error("cannot prove rename admission for finding {id} at {path} against {tip}")]
    Rename {
        id:     String,
        path:   String,
        tip:    String,
        source: Box<AdmissionError>,
    },
    #[error("cannot prove rename applied for finding {id} at {path} against {tip}")]
    Applied {
        id:     String,
        path:   String,
        tip:    String,
        source: Box<AppliedError>,
    },
    #[error("cannot write the finding reply")]
    Reply(#[from] serde_json::Error),
    #[error("cannot finish the finding reply")]
    Write(#[from] Error),
}

impl FindingRequest {
    pub(crate) fn parse(
        mut arguments: impl Iterator<Item = OsString>,
    ) -> Result<Self, FindingFailure> {
        let mut repo = None;
        let mut ledger = None;
        let mut rules = None;
        let mut approvals = None;
        let mut policy = PolicyInput::ErrorOnMissingFlag;
        let mut base = RequestedBase::SyncedOnly;
        let mut target = RequestedRenameTarget::SyncedTip;
        let mut rename_only = false;
        let mut withdraw = false;
        let mut ids = Vec::new();
        while let Some(argument) = arguments.next() {
            match argument.to_str() {
                Some(FINDING_REPO_FLAG) if repo.is_none() => {
                    repo = arguments.next().map(PathBuf::from);
                },
                Some(FINDING_LEDGER_FLAG) if ledger.is_none() => {
                    ledger = arguments.next().map(PathBuf::from);
                },
                Some(FINDING_RULES_FLAG) if rules.is_none() => {
                    rules = Some(
                        arguments
                            .next()
                            .map(PathBuf::from)
                            .ok_or(FindingFailure::Usage)?,
                    );
                },
                Some(FINDING_APPROVALS_FLAG) if approvals.is_none() => {
                    approvals = Some(
                        arguments
                            .next()
                            .map(PathBuf::from)
                            .ok_or(FindingFailure::Usage)?,
                    );
                },
                Some(FINDING_RENAME_POLICY_FLAG)
                    if matches!(policy, PolicyInput::ErrorOnMissingFlag) =>
                {
                    let path = arguments
                        .next()
                        .map(PathBuf::from)
                        .ok_or(FindingFailure::Usage)?;
                    policy = PolicyInput::from(path);
                },
                Some(FINDING_BASE_FLAG) if matches!(base, RequestedBase::SyncedOnly) => {
                    base = RequestedBase::Revision(revision_argument(arguments.next())?);
                },
                Some(FINDING_RENAME_ONLY_FLAG) if !rename_only => rename_only = true,
                Some(FINDING_WITHDRAW_FLAG) if !withdraw => withdraw = true,
                Some(FINDING_RENAME_TARGET_FLAG)
                    if matches!(target, RequestedRenameTarget::SyncedTip) =>
                {
                    target = RequestedRenameTarget::Revision(revision_argument(arguments.next())?);
                },
                Some(id) if !id.is_empty() && !id.starts_with('-') => ids.push(id.to_owned()),
                _ => return Err(FindingFailure::Usage),
            }
        }
        let scope = match (withdraw, rename_only, rules, approvals) {
            (true, false, None, None)
                if matches!(base, RequestedBase::SyncedOnly)
                    && matches!(target, RequestedRenameTarget::SyncedTip)
                    && matches!(policy, PolicyInput::ErrorOnMissingFlag) =>
            {
                FindingScope::Withdraw
            },
            (false, true, None, None) if matches!(base, RequestedBase::SyncedOnly) => {
                FindingScope::RenameOnly
            },
            (false, false, None, None) => FindingScope::Anchor,
            (false, false, Some(rules), approvals) => FindingScope::OriginalSite {
                rules,
                approvals: approvals.map_or(ApprovalSource::NoFile, ApprovalSource::File),
            },
            _ => return Err(FindingFailure::Usage),
        };
        match (repo, ledger) {
            (Some(repo), Some(ledger)) if ids.is_empty() == withdraw => Ok(Self {
                repo,
                ledger,
                scope,
                ids,
                policy,
                base,
                target,
            }),
            _ => Err(FindingFailure::Usage),
        }
    }

    pub(crate) fn rename_proofs(
        source: &mut FindingSource<'_>,
        db: &Connection,
        ids: Vec<String>,
        policy: Option<PathBuf>,
        commit: Option<String>,
    ) -> Result<impl Serialize + use<>, FindingFailure> {
        let policy = policy.map_or(PolicyInput::ErrorOnMissingFlag, PolicyInput::from);
        let target = match commit {
            Some(revision) => {
                RequestedRenameTarget::Revision(revision_argument(Some(revision.into()))?)
            },
            None => RequestedRenameTarget::SyncedTip,
        };
        let target = target.resolve(source)?;
        let snapshot = stage_times::proof("snapshot", || {
            LedgerSnapshot::read_renames_in(db, &ids, &target)
        })?;
        rename_reply(source, ids, snapshot, &target, &policy)
    }

    pub(crate) fn answer(self) -> Result<(), FindingFailure> {
        let proof = match self.scope {
            FindingScope::Withdraw => {
                return write_reply(&WithdrawalReply::read(&self.repo, &self.ledger)?);
            },
            FindingScope::RenameOnly => FindingProof::RenameOnly,
            FindingScope::Anchor => FindingProof::Anchor,
            FindingScope::OriginalSite { rules, approvals } => {
                let approvals = match approvals {
                    ApprovalSource::File(path) => ApprovalSnapshot::read(&path)?,
                    ApprovalSource::NoFile => ApprovalSnapshot::default(),
                };
                FindingProof::WithSite(SiteReader::new(RuleSnapshot::read(&rules)?), approvals)
            },
        };
        let reply = proof.read(
            &self.repo,
            &self.ledger,
            self.ids,
            &self.policy,
            self.base,
            self.target,
        )?;
        write_reply(&reply)
    }
}

fn write_reply(reply: &impl Serialize) -> Result<(), FindingFailure> {
    let mut stdout = io::stdout().lock();
    serde_json::to_writer(&mut stdout, reply)?;
    writeln!(stdout)?;
    Ok(())
}

fn revision_argument(argument: Option<OsString>) -> Result<String, FindingFailure> {
    argument
        .and_then(|argument| argument.into_string().ok())
        .filter(|revision| !revision.is_empty() && !revision.starts_with('-'))
        .ok_or(FindingFailure::Usage)
}

enum FindingProof {
    RenameOnly,
    Anchor,
    WithSite(SiteReader, ApprovalSnapshot),
}

fn rename_reply(
    source: &mut FindingSource<'_>,
    ids: Vec<String>,
    snapshot: LedgerSnapshot<HeldRename, (), FindingSync>,
    target: &RenameProofTarget,
    policy: &PolicyInput,
) -> Result<FindingReply, FindingFailure> {
    let commit = target
        .commit(snapshot.synced_tip.context(target)?)
        .to_owned();
    let mut renames = RenameProofReader::new(policy);
    reply(FINDING_REPLY_SCHEMA, ids, snapshot, |id, finding| {
        let anchor =
            stage_times::proof("anchor", || FindingAnchor::prove(&finding.anchor, source))?;
        let rename = renames.prove(&id, &finding, &anchor, &commit, source)?;
        Ok(FindingAnswer::RenameOnly { id, anchor, rename })
    })
}

impl FindingProof {
    fn read(
        self,
        repo: &Path,
        ledger: &Path,
        ids: Vec<String>,
        policy: &PolicyInput,
        base: RequestedBase,
        target: RequestedRenameTarget,
    ) -> Result<FindingReply, FindingFailure> {
        let mut source = FindingSource::open(repo)?;
        let target = target.resolve(&mut source)?;
        match self {
            Self::RenameOnly => {
                let snapshot = LedgerSnapshot::read_renames(ledger, &ids, &target)?;
                rename_reply(&mut source, ids, snapshot, &target, policy)
            },
            Self::Anchor => {
                let snapshot = LedgerSnapshot::read_renames(ledger, &ids, &target)?;
                let tip = snapshot.synced_tip.context(&target)?;
                let commit = target.commit(tip).to_owned();
                let mut footprints = base.reader(repo, tip, &mut source)?;
                let mut renames = RenameProofReader::new(policy);
                reply(FINDING_REPLY_SCHEMA, ids, snapshot, |id, finding| {
                    let anchor = FindingAnchor::prove(&finding.anchor, &mut source)?;
                    let rename = renames.prove(&id, &finding, &anchor, &commit, &mut source)?;
                    let footprint = Rc::new(footprints.read(&finding, &mut source)?);
                    Ok(FindingAnswer::Known {
                        id,
                        anchor,
                        edits: FindingEditAnswers { rename, footprint },
                    })
                })
            },
            Self::WithSite(reader, approvals) => {
                let mut snapshot = LedgerSnapshot::read_sites(ledger, &ids, &target)?;
                let built = std::mem::take(&mut snapshot.beside);
                let policy = match policy {
                    PolicyInput::ErrorOnMissingFlag => &PolicyInput::RefuseMissingFlag,
                    policy => policy,
                };
                let mut footprints = base.reader(repo, &snapshot.synced_tip, &mut source)?;
                let mut repeated = RestructureFootprints::default();
                let mut renames = RenameProofReader::new(policy);
                let mut rules = RuleFindingReader {
                    site:         reader,
                    relocation:   RelocationReader::default(),
                    outside:      OutsideReader::default(),
                    declarations: DeclarationReader::new(approvals, built),
                };
                let tip = snapshot.synced_tip.clone();
                reply(FINDING_PROOF_REPLY_SCHEMA, ids, snapshot, |id, finding| {
                    let (anchor, site) = rules.prove(&finding, &tip, &mut source)?;
                    let rename = renames.prove(
                        &id,
                        &finding.finding,
                        &anchor,
                        target.commit(&tip),
                        &mut source,
                    )?;
                    Ok(FindingAnswer::WithSite {
                        id,
                        anchor,
                        site: Box::new(site),
                        edits: FindingEditAnswers {
                            rename,
                            footprint: repeated.read(
                                &finding.finding.anchor.path,
                                &finding.finding.edit,
                                &finding.finding.needs,
                                || footprints.read(&finding.finding, &mut source),
                            )?,
                        },
                    })
                })
            },
        }
    }
}

pub(crate) struct RuleFindingReader {
    site:         SiteReader,
    relocation:   RelocationReader,
    outside:      OutsideReader,
    declarations: DeclarationReader,
}

#[derive(Clone, Copy)]
pub(crate) enum FilingSites<'a> {
    Ledger,
    Projected(ProjectedSites<'a>),
}

#[derive(Clone, Copy)]
pub(crate) struct ProjectedSites<'a> {
    held:  &'a HashMap<String, HeldSite>,
    built: &'a [BuiltRow],
}

impl<'a> ProjectedSites<'a> {
    pub(crate) const fn new(held: &'a HashMap<String, HeldSite>, built: &'a [BuiltRow]) -> Self {
        Self { held, built }
    }

    pub(crate) const fn built(self) -> &'a [BuiltRow] { self.built }
}

impl<'a> FilingSites<'a> {
    fn projected(self, id: &str) -> Option<&'a HeldSite> {
        match self {
            Self::Ledger => None,
            Self::Projected(sites) => sites.held.get(id),
        }
    }
}

pub(crate) fn eligible_filing_sites(
    connection: &Connection,
    source: &mut FindingSource<'_>,
    tip: &str,
    ids: &[String],
    rules: &RuleSnapshot,
    sites: FilingSites<'_>,
) -> Result<HashSet<String>, FindingFailure> {
    if ids.is_empty() {
        return Ok(HashSet::new());
    }
    let (findings, built) = match sites {
        FilingSites::Ledger => LedgerSnapshot::read_sites_in(connection, tip, ids)?,
        FilingSites::Projected(sites) => {
            let missing: Vec<_> = ids
                .iter()
                .filter(|id| !sites.held.contains_key(*id))
                .cloned()
                .collect();
            let findings = if missing.is_empty() {
                Vec::new()
            } else {
                LedgerSnapshot::read_site_rows_in(connection, tip, &missing)?
            };
            (findings, sites.built.to_vec())
        },
    };
    let mut reader = RuleFindingReader::new(rules.clone(), ApprovalSnapshot::default(), built);
    let mut stored = findings.iter();
    let mut eligible = HashSet::new();
    for id in ids {
        let held = sites.projected(id).or_else(|| match stored.next() {
            Some(FindingLookup::Held(held)) => Some(held),
            _ => None,
        });
        if let Some(held) = held
            && matches!(
                reader.filing_eligibility(held, tip, source)?,
                FilingEligibility::Eligible
            )
        {
            let _ = eligible.insert(id.clone());
        }
    }
    Ok(eligible)
}

impl RuleFindingReader {
    pub(crate) fn prepare_endpoints(
        &mut self,
        source: &mut FindingSource<'_>,
        tip: &str,
    ) -> Result<Value, DeclarationFailure> {
        self.declarations
            .prepare_endpoints(source, &mut self.relocation, tip)
    }

    pub(crate) fn new(
        rules: RuleSnapshot,
        approvals: ApprovalSnapshot,
        built: Vec<BuiltRow>,
    ) -> Self {
        Self {
            site:         SiteReader::new(rules),
            relocation:   RelocationReader::default(),
            outside:      OutsideReader::default(),
            declarations: DeclarationReader::new(approvals, built),
        }
    }

    pub(crate) fn outside_proof(
        &mut self,
        held: &HeldSite,
        tip: &str,
        source: &mut FindingSource<'_>,
    ) -> Result<impl Serialize + use<>, FindingFailure> {
        let (anchor, proof) = self.prove(held, tip, source)?;
        Ok(OutsideProof {
            anchor,
            original_site: proof.original_site,
            same_declaration: proof.same_declaration,
            outside_rename: proof.outside_rename,
        })
    }

    pub(crate) fn declaration(
        &mut self,
        held: &HeldSite,
        tip: &str,
        source: &mut FindingSource<'_>,
    ) -> Result<(FindingAnchor, DeclarationAnswer, OutsideRename), FindingFailure> {
        let (anchor, proof) = self.prove(held, tip, source)?;
        Ok((anchor, proof.declaration, proof.outside_rename))
    }

    pub(crate) fn filing_eligibility(
        &mut self,
        held: &HeldSite,
        tip: &str,
        source: &mut FindingSource<'_>,
    ) -> Result<FilingEligibility, FindingFailure> {
        let (_, answer, _) = self.declaration(held, tip, source)?;
        Ok(answer.filing_eligibility())
    }

    pub(crate) fn prove_anchor(
        finding: &HeldAnchor,
        source: &mut FindingSource<'_>,
    ) -> Result<FindingAnchor, FindingSourceFailure> {
        match FindingAnchor::prove(finding, source) {
            Err(FindingSourceFailure::GitText {
                command: "diff", ..
            }) => Ok(FindingAnchor::NeedsJudgment {
                reason: NeedsJudgmentReason::UnreadableProof,
            }),
            result => result,
        }
    }

    fn prove(
        &mut self,
        held: &HeldSite,
        tip: &str,
        source: &mut FindingSource<'_>,
    ) -> Result<(FindingAnchor, RuleFindingAnswers), FindingFailure> {
        let synced = SiteReader::read_synced_tip(source, tip)?;
        let finding = &held.finding.anchor;
        let anchor = Self::prove_anchor(finding, source)?;
        let (site, site_reads) = refill::site(|| {
            self.site
                .prove(source, &synced, finding, &anchor, &held.site)
        });
        let original_site = site?;
        let read = match &anchor {
            FindingAnchor::Anchored(anchor) => anchor.commit.as_str(),
            FindingAnchor::NeedsJudgment { .. } => tip,
        };
        let mut removed_file = DeclarationReader::missing_rename_source(source, tip, held)
            .map_err(RelocationFailure::from)
            .map_err(relocation_failure(finding, read, tip))?;
        let same_declaration = if removed_file.is_some() {
            match &held.relocation.build {
                LinkedBuild::NoOpenBuild => Ok(SameDeclaration::NotRead {
                    cause: NotReadCause::Unread,
                }),
                LinkedBuild::Open { ticket } => {
                    removed_file = None;
                    Ok(SameDeclaration::OpenBuild {
                        ticket: ticket.clone(),
                    })
                },
                LinkedBuild::Missing { ticket } => {
                    Err(RelocationFailure::UnknownBuild(ticket.clone()))
                },
            }
        } else {
            self.relocation
                .prove(source, tip, finding, &anchor, &held.relocation)
        }
        .map_err(relocation_failure(finding, read, tip))?;
        let input = DeclarationInput {
            held,
            anchor: &anchor,
            original_site: &original_site,
            same: &same_declaration,
            removed_file,
        };
        let (outside_rename, declaration) = self
            .declarations
            .read(source, &mut self.relocation, &mut self.outside, tip, &input)
            .map_err(|failure| match failure {
                DeclarationFailure::Built { .. } => FindingFailure::Built(Box::new(failure)),
                DeclarationFailure::Outside(source) => FindingFailure::OutsideRename {
                    path:       source.path.clone(),
                    commit:     read.to_owned(),
                    synced_tip: tip.to_owned(),
                    source:     Box::new(source),
                },
                DeclarationFailure::Source(_) | DeclarationFailure::Applied(_) => {
                    FindingFailure::Declaration {
                        path:       finding.path.clone(),
                        commit:     read.to_owned(),
                        synced_tip: tip.to_owned(),
                        source:     Box::new(failure),
                    }
                },
            })?;
        if matches!(
            declaration.declaration,
            crate::declaration_reading::DeclarationOutcome::FindingSite
                | crate::declaration_reading::DeclarationOutcome::InPlace
                | crate::declaration_reading::DeclarationOutcome::NotRead
        ) {
            refill::include_site(site_reads);
        }
        let answers = RuleFindingAnswers {
            original_site,
            same_declaration: Box::new(same_declaration),
            outside_rename,
            declaration,
        };
        Ok((anchor, answers))
    }
}

fn relocation_failure<'a>(
    finding: &'a HeldAnchor,
    read: &'a str,
    tip: &'a str,
) -> impl FnOnce(RelocationFailure) -> FindingFailure + 'a {
    move |source| FindingFailure::Relocation {
        path:       finding.path.clone(),
        commit:     read.to_owned(),
        synced_tip: tip.to_owned(),
        source:     Box::new(source),
    }
}

struct RenameProofReader<'a> {
    applied: AppliedReader,
    policy:  &'a PolicyInput,
}

impl<'a> RenameProofReader<'a> {
    fn new(policy: &'a PolicyInput) -> Self {
        Self {
            applied: AppliedReader::default(),
            policy,
        }
    }

    fn prove(
        &mut self,
        id: &str,
        finding: &HeldRename,
        anchor: &FindingAnchor,
        target: &str,
        source: &mut FindingSource<'_>,
    ) -> Result<RenameAnswers, FindingFailure> {
        let applied = stage_times::proof("applied", || {
            prove_applied(&mut self.applied, id, finding, target, source, self.policy)
        })?;
        let admission = stage_times::proof("admission", || {
            prove_rename(
                id,
                finding,
                anchor,
                target,
                source,
                self.policy,
                &applied.companions,
            )
        })?;
        Ok(RenameAnswers {
            rename_admission: admission,
            rename_applied:   applied.outcome,
        })
    }
}

fn prove_rename(
    id: &str,
    finding: &HeldRename,
    anchor: &FindingAnchor,
    tip: &str,
    source: &mut FindingSource<'_>,
    policy: &PolicyInput,
    companions: &AppliedCompanions<'_>,
) -> Result<RenameAdmission, FindingFailure> {
    rename_admission::admit(id, finding, anchor, tip, source, policy, companions).map_err(
        |source| FindingFailure::Rename {
            id:     id.to_owned(),
            path:   finding.anchor.path.clone(),
            tip:    tip.to_owned(),
            source: Box::new(source),
        },
    )
}

fn prove_applied<'a>(
    reader: &'a mut AppliedReader,
    id: &str,
    finding: &HeldRename,
    tip: &str,
    source: &mut FindingSource<'_>,
    policy: &PolicyInput,
) -> Result<AppliedReading<'a>, FindingFailure> {
    reader
        .check(finding, tip, source, policy)
        .map_err(|source| FindingFailure::Applied {
            id:     id.to_owned(),
            path:   finding.anchor.path.clone(),
            tip:    tip.to_owned(),
            source: Box::new(source),
        })
}

fn reply<T, B, S: Into<FindingSync>>(
    schema: u32,
    ids: Vec<String>,
    snapshot: LedgerSnapshot<T, B, S>,
    mut prove: impl FnMut(String, T) -> Result<FindingAnswer, FindingFailure>,
) -> Result<FindingReply, FindingFailure> {
    let findings = ids
        .into_iter()
        .zip(snapshot.findings)
        .map(|(id, lookup)| match lookup {
            FindingLookup::Held(finding) => prove(id, finding),
            FindingLookup::Unknown => Ok(FindingAnswer::Unknown {
                id,
                status: UnknownStatus::Finding,
            }),
        })
        .collect::<Result<_, _>>()?;
    Ok(FindingReply {
        schema,
        observed: ObservedLedger {
            synced_tip:      snapshot.synced_tip.into(),
            ledger_revision: snapshot.ledger_revision,
        },
        findings,
    })
}

#[derive(Serialize)]
struct FindingReply {
    schema:   u32,
    observed: ObservedLedger,
    findings: Vec<FindingAnswer>,
}

#[derive(Serialize)]
pub(super) struct ObservedLedger {
    pub(super) synced_tip:      FindingSync,
    pub(super) ledger_revision: LedgerRevision,
}

#[derive(Serialize)]
#[serde(untagged)]
enum FindingAnswer {
    RenameOnly {
        id:     String,
        #[serde(flatten)]
        anchor: FindingAnchor,
        #[serde(flatten)]
        rename: RenameAnswers,
    },
    Known {
        id:     String,
        #[serde(flatten)]
        anchor: FindingAnchor,
        #[serde(flatten)]
        edits:  FindingEditAnswers,
    },
    WithSite {
        id:     String,
        #[serde(flatten)]
        anchor: FindingAnchor,
        #[serde(flatten)]
        site:   Box<RuleFindingAnswers>,
        #[serde(flatten)]
        edits:  FindingEditAnswers,
    },
    Unknown {
        id:     String,
        status: UnknownStatus,
    },
}

#[derive(Serialize)]
struct OutsideProof {
    #[serde(flatten)]
    anchor:           FindingAnchor,
    original_site:    OriginalSite,
    same_declaration: Box<SameDeclaration>,
    outside_rename:   OutsideRename,
}

#[derive(Serialize)]
struct RuleFindingAnswers {
    original_site:    OriginalSite,
    same_declaration: Box<SameDeclaration>,
    outside_rename:   OutsideRename,
    #[serde(flatten)]
    declaration:      DeclarationAnswer,
}

#[derive(Serialize)]
struct FindingEditAnswers {
    #[serde(flatten)]
    rename:    RenameAnswers,
    #[serde(serialize_with = "Footprint::serialize")]
    footprint: Rc<Footprint>,
}

#[derive(Serialize)]
struct RenameAnswers {
    rename_admission: RenameAdmission,
    rename_applied:   RenameApplied,
}

#[derive(Serialize)]
enum UnknownStatus {
    #[serde(rename = "unknown_finding")]
    Finding,
}

/// One request fixes the checkout, tip and base. For a restructure, only the
/// path, split instructions and ordered needs affect the footprint.
#[derive(Default)]
struct RestructureFootprints {
    paths: HashMap<(String, String, Vec<String>), Rc<Footprint>>,
}

impl RestructureFootprints {
    fn read(
        &mut self,
        path: &str,
        edit: &FindingEdit,
        needs: &[String],
        compute: impl FnOnce() -> Result<Footprint, FootprintError>,
    ) -> Result<Rc<Footprint>, FootprintError> {
        if !matches!(edit.kind, FindingKind::Restructure) {
            return compute().map(Rc::new);
        }
        let key = (path.to_owned(), edit.after.clone(), needs.to_vec());
        if let Some(found) = self.paths.get(&key) {
            return Ok(Rc::clone(found));
        }
        let footprint = Rc::new(compute()?);
        self.paths.insert(key, Rc::clone(&footprint));
        Ok(footprint)
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use cargo_berth_test_support::fixture_tempdir;

    use super::*;

    #[test]
    fn one_footprint_read_for_repeated_restructures() -> Result<(), Box<dyn Error>> {
        let folder = fixture_tempdir("cargo-style-footprints-");
        let _repository = gix::init(folder.path())?;
        let mut source = FindingSource::open(folder.path())?;
        let mut reader =
            FootprintReader::new(folder.path(), String::new(), FootprintBase::SyncedOnly)?;
        let mut footprints = RestructureFootprints::default();
        let mut reads = 0;
        let mut prove = |path: &str, before: &str, after: &str, needs: &[String]| {
            let edit = FindingEdit {
                kind:   FindingKind::Restructure,
                before: before.to_owned(),
                after:  after.to_owned(),
            };
            footprints.read(path, &edit, needs, || {
                reads += 1;
                reader.edit_paths(path, &edit, needs, &mut source)
            })
        };
        let first = prove("a.md", "one", "move", &[])?;
        let second = prove("a.md", "two", "move", &[])?;
        assert!(Rc::ptr_eq(&first, &second));
        let _ = prove("b.md", "one", "move", &[])?;
        let _ = prove("a.md", "one", "split", &[])?;
        let _ = prove("a.md", "one", "move", &["b.md".to_owned()])?;
        assert_eq!(reads, 4);
        Ok(())
    }
}
