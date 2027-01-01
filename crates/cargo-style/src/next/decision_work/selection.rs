//! Select work from approved decisions after the declaration step.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::collections::HashSet;
use std::collections::btree_map::Entry;
use std::path::Path;
use std::path::PathBuf;

use rusqlite::Connection;

use super::evidence;
use super::evidence::DecisionEvidence;
use super::evidence::FindingAccess;
use super::evidence::FindingDisposition;
use super::evidence::FindingRank;
use super::evidence::SiteAdmission;
use super::evidence::SiteReading;
use crate::binding::BindingScan;
use crate::constants::SHORT_COMMIT_WIDTH;
use crate::declaration_reading::ApprovalSnapshot;
use crate::declaration_reading::FilingEligibility;
use crate::finding::FindingFailure;
use crate::finding::ProjectedSites;
use crate::finding::RuleFindingReader;
use crate::finding_source::CommitResolution;
use crate::finding_source::FindingSource;
use crate::finding_source::TreeBlobs;
use crate::footprint::FootprintBase;
use crate::footprint::FootprintReader;
use crate::footprint::TicketReservation;
use crate::ledger_read;
use crate::ledger_read::FindingLookup;
use crate::ledger_read::HeldSite;
use crate::ledger_read::LedgerSnapshot;
use crate::ledger_read::OpenFinding;
use crate::ledger_read::OpenFindingState;
use crate::ledger_read::decisions;
use crate::ledger_read::decisions::DecisionFinding;
use crate::ledger_read::decisions::DecisionFindingState;
use crate::ledger_read::decisions::DecisionRows;
use crate::ledger_read::decisions::JudgmentObservation;
use crate::ledger_read::held::HeldRow;
use crate::ledger_read::held::HeldState;
use crate::ledger_read::tickets::StoredTicket;
use crate::ledger_read::tickets::TicketState;
use crate::next::checkpoint::CheckpointWait;
use crate::next::checkpoint::OpenTicketFootprints;
use crate::next::constants::BUILT_IN;
use crate::next::constants::CLOSED_DECISION;
use crate::next::constants::LOST_APPROVAL;
use crate::next::constants::NOTHING_LEFT;
use crate::next::decisions::ApprovedDecision;
use crate::next::decisions::DecisionFiles;
use crate::next::decisions::DecisionRead;
use crate::next::follow;
use crate::next::follow::BuiltHistory;
use crate::next::follow::FollowInputs;
use crate::next::follow::FollowObservation;
use crate::next::follow::FollowRun;
use crate::next::reply::Effect;
use crate::next::reply::NextOutcome;
use crate::next::reply::Note;
use crate::next::state::NextState;
use crate::next::sync::MainChanges;
use crate::next::sync::TicketSyncWait;
use crate::queue::busy::BusyFiles;
use crate::queue::busy::FileAvailability;
use crate::queue::proposals::ProposalSource;
use crate::queue::ranking::RankAdmission;
use crate::queue::ranking::RankNotes;
use crate::queue::reply::TicketKind;
use crate::queue::request::QueueError;
use crate::queue::selection::SelectionWork;
use crate::relocation_ledger::LinkedBuild;
use crate::rename_classifiers::FileRenamePlan;
use crate::rename_classifiers::RenameIntent;
use crate::rule_snapshot;
use crate::rule_snapshot::Family;
use crate::rule_snapshot::RuleFamily;
use crate::rule_snapshot::RuleSnapshot;
use crate::sites::Catalog;
use crate::sites::Tier;

pub(in crate::next) struct DecisionSelection<'a, 'repo> {
    pub(in crate::next) connection: &'a Connection,
    pub(in crate::next) state:      &'a NextState,
    pub(in crate::next) catalog:    &'a Catalog,
    pub(in crate::next) source:     &'a mut FindingSource<'repo>,
    pub(in crate::next) repo:       &'a Path,
    pub(in crate::next) main:       &'a CommitResolution,
    pub(in crate::next) peers:      &'a OpenTicketFootprints,
    pub(in crate::next) busy:       &'a BusyFiles<'a>,
    pub(in crate::next) work:       &'a SelectionWork,
    pub(in crate::next) pins:       &'a RuleSnapshot,
    pub(in crate::next) changed:    &'a MainChanges,
    pub(in crate::next) unsynced:   &'a HashMap<String, String>,
    pub(in crate::next) synced:     &'a str,
    pub(in crate::next) unit:       &'a CommitResolution,
    pub(in crate::next) dropped:    &'a HashSet<String>,
    pub(in crate::next) effects:    &'a mut Vec<Effect>,
    pub(in crate::next) notes:      &'a mut Vec<Note>,
    pub(in crate::next) decisions:  &'a mut DecisionProjection,
}

#[derive(Default)]
pub(in crate::next) struct QueuedHolds {
    pub(in crate::next) tickets:   HashSet<String>,
    pub(in crate::next) decisions: BTreeSet<PathBuf>,
}

pub(in crate::next) struct DecisionProjection {
    files:           DecisionFiles,
    pub(super) rows: DecisionRows,
    held:            HashMap<String, HeldSite>,
    built:           BuiltHistory,
    closed:          BTreeSet<PathBuf>,

    pub(in crate::next) holds: QueuedHolds,
}

#[derive(Default)]
pub(in crate::next) struct DecisionWork {
    pub(in crate::next) pending:   HashSet<String>,
    pub(in crate::next) structure: HashSet<String>,
    follow:                        FollowRun,
    members:                       Vec<DecisionMembers>,
    rank_members:                  Vec<RankMember>,
}

struct DecisionMembers {
    decision: ApprovedDecision,
    ids:      Vec<String>,
}

/// A decision finding at the path that the rank check reads.
struct RankMember {
    family: Family,
    id:     String,
    path:   String,
}

pub(in crate::next) struct DecisionLoop {
    pub(in crate::next) candidates: Vec<DecisionCandidate>,
    pub(in crate::next) wait:       DecisionWait,
    pub(in crate::next) renumber:   RenumberAfterClose,
}

pub(in crate::next) enum QueuedProposal {
    Assignable,
    Drop(&'static str),
    Hold(PathBuf),
}

pub(in crate::next) enum QueuedRenamePlan {
    Valid(Vec<FileRenamePlan>),
    Refused { reason: String },
    ReadFailure(QueueError),
}

#[derive(Default)]
pub(in crate::next) enum DecisionWait {
    #[default]
    None,
    Merge(CheckpointWait),
    Sync(TicketSyncWait),
}

impl DecisionWait {
    pub(in crate::next) fn into_outcome(self) -> Option<NextOutcome> {
        match self {
            Self::None => None,
            Self::Merge(wait) => Some(wait.into()),
            Self::Sync(wait) => Some(wait.into()),
        }
    }
}

pub(in crate::next) enum RenumberAfterClose {
    Required,
    Unchanged,
}

enum DecisionReading {
    Available(DecisionReadings),
    FollowRefused,
    ApprovalLost,
}

/// The work order of one approved decision, for the queued tickets it can come before.
pub(in crate::next) struct DecisionPriority {
    pub(in crate::next) kind:   TicketKind,
    pub(in crate::next) family: Family,
    pub(in crate::next) member: String,
}

pub(in crate::next) struct DecisionCandidate {
    pub(in crate::next) kind:   TicketKind,
    pub(in crate::next) family: Family,
    pub(in crate::next) member: String,
    /// The decision and its catalog rule.
    pub(super) issue:           PathBuf,
    pub(super) rule:            String,
    /// The buildable finding ids of `member`, in path order.
    pub(super) findings:        Vec<(String, PlannedChange)>,
}

pub(super) enum PlannedChange {
    File {
        plan:  FileRenamePlan,
        files: Vec<String>,
    },
    Qualified {
        owner: String,
        old:   String,
        new:   String,
        files: Vec<String>,
    },
    Binding {
        path:  String,
        old:   String,
        new:   String,
        files: Vec<String>,
    },
    Edit(Vec<String>),
}

impl DecisionProjection {
    pub(in crate::next) fn into_reads(self) -> Result<Vec<DecisionRead>, QueueError> {
        self.files.into_reads()
    }

    pub(in crate::next) fn new(files: DecisionFiles, rows: DecisionRows) -> Self {
        Self {
            rows,
            files,
            held: HashMap::new(),
            built: BuiltHistory::default(),
            closed: BTreeSet::new(),
            holds: QueuedHolds::default(),
        }
    }

    /// Give each held row the path, line and state that this turn's follow and waive effects
    /// leave in the ledger, as Python reads the phase inputs after it writes the effects.
    pub(in crate::next) fn project_held(&self, rows: &mut [HeldRow]) {
        let positions = self.rows.positions();
        for row in rows {
            let Some(finding) = positions
                .get(row.finding_id.as_str())
                .map(|&position| &self.rows.findings[position])
            else {
                continue;
            };
            row.path.clone_from(&finding.path);
            row.line = finding.line;
            row.state = match &finding.state {
                DecisionFindingState::Unfiled => HeldState::Unfiled,
                DecisionFindingState::Filed => HeldState::Filed {
                    proposal: finding.proposal.to_string_lossy().into_owned(),
                },
                DecisionFindingState::Built => HeldState::Built,
                DecisionFindingState::Waived => HeldState::Waived,
                DecisionFindingState::Withdrawn(_) => HeldState::Withdrawn,
            };
        }
    }

    pub(in crate::next) fn release(&mut self, ticket: &str) {
        for row in &mut self.rows.findings {
            if row.build_ticket == ticket && row.state == DecisionFindingState::Filed {
                row.build_ticket.clear();
                if let Some(site) = self.held.get_mut(&row.id) {
                    site.relocation.build = LinkedBuild::NoOpenBuild;
                }
                if !row.followed_at.is_empty() {
                    row.observation = JudgmentObservation::UpdatedInRefill;
                }
            }
        }
    }

    pub(in crate::next) fn open_findings(&self) -> Vec<OpenFinding> {
        self.rows
            .findings
            .iter()
            .filter_map(|row| {
                let state = match row.state {
                    DecisionFindingState::Unfiled => OpenFindingState::Unfiled,
                    DecisionFindingState::Filed => OpenFindingState::Filed(row.proposal.clone()),
                    _ => return None,
                };
                Some(OpenFinding {
                    id: row.id.clone(),
                    rule: row.rule.clone(),
                    path: row.path.clone(),
                    pin: row.rule_blob.clone(),
                    state,
                })
            })
            .collect()
    }

    pub(in crate::next) fn projected_sites(&mut self) -> ProjectedSites<'_> {
        let positions = self.rows.positions();
        ProjectedSites::new(&self.held, self.built.projected(&positions))
    }

    pub(in crate::next) fn assignment_needs(
        &self,
        connection: &Connection,
        ticket: &StoredTicket,
    ) -> Result<HashSet<String>, QueueError> {
        let mut needs = HashSet::new();
        if ticket.kind == TicketKind::Proposal {
            for id in self.rows.named(&ticket.finding_ids)? {
                if let Some(site) = self.held.get(&id) {
                    needs.extend(site.finding.needs.iter().cloned());
                } else {
                    needs.extend(ledger_read::read_needs(connection, &id)?);
                }
            }
        }
        Ok(needs)
    }

    fn members(&self, catalog: &Catalog) -> Vec<DecisionMembers> {
        self.files
            .approved
            .iter()
            .filter(|decision| !self.closed.contains(&decision.path))
            .filter(|decision| !self.holds.decisions.contains(&decision.path))
            .map(|decision| DecisionMembers {
                ids:      self
                    .rows
                    .findings
                    .iter()
                    .filter(|row| belongs(row, decision, catalog))
                    .map(|row| row.id.clone())
                    .collect(),
                decision: decision.clone(),
            })
            .collect()
    }

    pub(super) fn finding(&self, id: &str) -> Result<&DecisionFinding, QueueError> {
        self.rows
            .findings
            .iter()
            .find(|row| row.id == id)
            .ok_or_else(|| QueueError::MissingDecisionFinding(id.to_owned()))
    }

    fn any_finding<'a>(
        &self,
        ids: impl IntoIterator<Item = &'a String>,
        mut test: impl FnMut(&DecisionFinding) -> bool,
    ) -> Result<bool, QueueError> {
        for id in ids {
            if test(self.finding(id)?) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn rank_members(&self, members: &[DecisionMembers]) -> Vec<RankMember> {
        let positions = self.rows.positions();
        let mut ranked = Vec::new();
        for DecisionMembers { decision, ids } in members {
            for id in ids {
                if let Some(&position) = positions.get(id.as_str()) {
                    ranked.push(RankMember {
                        family: decision.family,
                        id:     id.clone(),
                        path:   self.rows.findings[position].path.clone(),
                    });
                }
            }
        }
        ranked
    }

    fn member_paths(&self, members: &[DecisionMembers]) -> HashSet<String> {
        let ids: HashSet<&str> = members
            .iter()
            .flat_map(|members| &members.ids)
            .map(String::as_str)
            .collect();
        self.rows
            .findings
            .iter()
            .filter(|row| ids.contains(row.id.as_str()))
            .map(|row| row.path.clone())
            .collect()
    }

    fn site_reading(&self, follow: &FollowRun, id: &str) -> SiteReading<'_> {
        let Some(held) = self.held.get(id) else {
            return SiteReading::Unobserved;
        };
        match follow.observations.get(id) {
            None | Some(FollowObservation::Unread) => SiteReading::UnreadDeclaration(held),
            Some(_) => SiteReading::ReadDeclaration(held),
        }
    }
}

impl DecisionSelection<'_, '_> {
    pub(in crate::next) fn prepare_decisions(
        &mut self,
        queued: &[&StoredTicket],
    ) -> Result<DecisionWork, QueueError> {
        let members = self.decisions.members(self.catalog);
        let rank_members = self.decisions.rank_members(&members);
        let mut ids = Vec::new();
        let mut seen = HashSet::new();
        for id in members.iter().flat_map(|members| &members.ids) {
            if seen.insert(id.clone()) {
                ids.push(id.clone());
            }
        }
        for ticket in queued {
            for id in self.decisions.rows.named(&ticket.finding_ids)? {
                if seen.insert(id.clone()) {
                    ids.push(id);
                }
            }
        }
        let follow = if self
            .decisions
            .any_finding(&ids, |row| row.state == DecisionFindingState::Filed)?
        {
            FollowInputs {
                repo:    self.repo,
                global:  self.catalog.global_rule_root(),
                rows:    &mut self.decisions.rows,
                files:   &mut self.decisions.files,
                held:    &mut self.decisions.held,
                built:   &mut self.decisions.built,
                closed:  &mut self.decisions.closed,
                exclude: &self.decisions.holds.decisions,
                effects: self.effects,
                notes:   self.notes,
            }
            .run(self.connection, self.source, self.pins, self.synced, ids)?
        } else {
            FollowRun::default()
        };
        let pending = self
            .decisions
            .member_paths(&self.decisions.members(self.catalog));
        let mut structure = HashSet::new();
        if !pending.is_empty()
            || queued
                .iter()
                .any(|ticket| ticket.kind == TicketKind::Proposal)
        {
            for id in decisions::open_structure_tickets(self.connection)? {
                if !self.dropped.contains(&id) {
                    let ticket = StoredTicket::by_id(self.connection, &id)?;
                    let paths = if ticket.state == TicketState::Queued {
                        ticket.assignment_paths(self.connection)?
                    } else {
                        TicketReservation::read(self.connection, &id)?.reserved_paths()
                    };
                    structure.extend(paths);
                }
            }
        }
        Ok(DecisionWork {
            pending,
            structure,
            follow,
            members,
            rank_members,
        })
    }

    pub(in crate::next) fn decision_loop(
        &mut self,
        work: &DecisionWork,
        sites: &mut RuleFindingReader,
    ) -> Result<DecisionLoop, QueueError> {
        let mut result = DecisionLoop {
            candidates: Vec::new(),
            wait:       DecisionWait::None,
            renumber:   RenumberAfterClose::Unchanged,
        };
        if work.members.iter().all(|members| members.ids.is_empty()) {
            return Ok(result);
        }
        let mut evidence = DecisionEvidence::new(self.connection, self.synced, self.pins, sites)?;
        let mut edits =
            FootprintReader::new(self.repo, self.synced.to_owned(), footprint_base(self.unit))
                .map_err(crate::finding::FindingFailure::from)?;
        let mut main_edits = if self.changed.moved() {
            Some(
                FootprintReader::new(self.repo, self.synced.to_owned(), footprint_base(self.main))
                    .map_err(crate::finding::FindingFailure::from)?,
            )
        } else {
            None
        };
        for members in &work.members {
            if members.ids.is_empty() || work.follow.closed.contains(&members.decision.path) {
                continue;
            }
            let readings = match self.decision_readings(members, &work.follow)? {
                DecisionReading::Available(readings) => readings,
                DecisionReading::FollowRefused => {
                    decision_wait(
                        self.notes,
                        &members.decision.path,
                        "skipped by the declaration step".to_owned(),
                    );
                    continue;
                },
                DecisionReading::ApprovalLost => {
                    decision_wait(
                        self.notes,
                        &members.decision.path,
                        "no longer approved".to_owned(),
                    );
                    continue;
                },
            };
            let SettledDecision::Open(files) =
                self.settle_decision(members, work, &readings, &mut evidence)?
            else {
                result.renumber = RenumberAfterClose::Required;
                continue;
            };
            self.check_decision_files(
                &members.decision,
                work,
                files,
                &mut edits,
                main_edits.as_mut(),
                &mut result,
            )?;
        }
        Ok(result)
    }

    fn decision_readings(
        &mut self,
        members: &DecisionMembers,
        follow: &FollowRun,
    ) -> Result<DecisionReading, QueueError> {
        let issue = &members.decision.path;
        if follow.skipped.contains(issue) {
            return Ok(DecisionReading::FollowRefused);
        }
        if members.ids.iter().any(|id| {
            matches!(
                follow.observations.get(id),
                Some(FollowObservation::ApprovalLost)
            )
        }) {
            return Ok(DecisionReading::ApprovalLost);
        }
        let mut state = DecisionReadings::default();
        let mut waits = BTreeMap::new();
        for id in &members.ids {
            match follow.observations.get(id) {
                Some(FollowObservation::Left(reason)) => {
                    let path = &self.decisions.finding(id)?.path;
                    *waits.entry((path.clone(), reason.clone())).or_insert(0) += 1;
                    let _ = state.left.insert(id.clone());
                },
                Some(FollowObservation::Resolved) => state.resolution = FollowResolution::Resolved,
                _ => {},
            }
        }
        finding_waits(self.notes, issue, waits);
        Ok(DecisionReading::Available(state))
    }

    fn settle_decision(
        &mut self,
        members: &DecisionMembers,
        work: &DecisionWork,
        readings: &DecisionReadings,
        evidence: &mut DecisionEvidence<'_, '_>,
    ) -> Result<SettledDecision, QueueError> {
        let decision = &members.decision;
        let tip = self.source.tip(self.synced)?;
        let rule = self
            .catalog
            .rule(rule_snapshot::base_rule(&decision.rule))?;
        let mut files = BTreeMap::<String, Vec<String>>::new();
        let mut gone = BTreeMap::<String, Vec<String>>::new();
        let mut waits = BTreeMap::new();
        for id in &members.ids {
            let row = self.decisions.finding(id)?;
            if row.state != DecisionFindingState::Filed || readings.left.contains(id) {
                continue;
            }
            let member = tip.crate_of(&row.path);
            let blocked = !self.state.queue.in_pilot_scope(member)
                || !matches!(self.busy.availability(&row.path), FileAvailability::Free)
                || work.structure.contains(&row.path)
                || self.unsynced.contains_key(&row.path);
            let admission = SiteAdmission {
                site:   self.decisions.site_reading(&work.follow, id),
                rank:   if self.lower_rank(decision.family, member) {
                    FindingRank::Lower
                } else {
                    FindingRank::Unopposed
                },
                access: if blocked {
                    FindingAccess::Blocked
                } else {
                    FindingAccess::Free
                },
            };
            let disposition = evidence.disposition(self.source, row, &admission, rule)?;
            match disposition {
                FindingDisposition::Available => {
                    if matches!(admission.access, FindingAccess::Free)
                        && let Some(site) = self.decisions.held.get(id)
                        && let intent @ (RenameIntent::Binding { .. } | RenameIntent::Qualified(_)) =
                            RenameIntent::read(&row.path, &site.finding.edit)
                        && let Some(entry) = tip.entry(&row.path)
                        && entry.is_regular_file()
                        && let Ok(scan) =
                            BindingScan::read(self.source.text(&entry.object)?.to_owned())
                        && let Err(reason) = scan.check_rename(&intent, row.line, &row.text)
                    {
                        let reason = format!("{reason}. Read {id} again.");
                        *waits.entry((row.path.clone(), reason)).or_insert(0) += 1;
                        continue;
                    }
                    files.entry(row.path.clone()).or_default().push(id.clone());
                },
                FindingDisposition::Waive(reason) => {
                    gone.entry(reason).or_default().push(id.clone());
                },
                FindingDisposition::Wait(reason) => {
                    *waits.entry((row.path.clone(), reason)).or_insert(0) += 1;
                },
            }
        }
        finding_waits(self.notes, &decision.path, waits);
        for (reason, ids) in &gone {
            self.notes.push(Note::DecisionWaive {
                issue:  decision.path.clone(),
                count:  ids.len(),
                reason: reason.clone(),
            });
            self.effects.push(Effect::Waive {
                finding_ids: ids.clone(),
                reason:      reason.clone(),
            });
            for row in &mut self.decisions.rows.findings {
                if ids.contains(&row.id) {
                    row.state = DecisionFindingState::Waived;
                    if let Some(site) = self.decisions.held.get_mut(&row.id) {
                        site.resolve();
                    }
                }
            }
        }
        if (!gone.is_empty() || matches!(readings.resolution, FollowResolution::Resolved))
            && self.close_finished(&decision.path)?
        {
            return Ok(SettledDecision::Closed);
        }
        Ok(SettledDecision::Open(files))
    }

    fn close_finished(&mut self, issue: &Path) -> Result<bool, QueueError> {
        if self.decisions.closed.contains(issue)
            || !self
                .decisions
                .files
                .document(issue)
                .is_some_and(|doc| doc.open_decision() && doc.approved())
        {
            return Ok(false);
        }
        let rows: Vec<_> = self
            .decisions
            .rows
            .findings
            .iter()
            .filter(|row| {
                row.proposal == issue && !matches!(row.state, DecisionFindingState::Withdrawn(_))
            })
            .collect();
        if rows.is_empty()
            || rows.iter().any(|row| {
                !matches!(
                    row.state,
                    DecisionFindingState::Built | DecisionFindingState::Waived
                )
            })
        {
            return Ok(false);
        }
        let tickets = decisions::merged_proposals(self.connection, issue)?;
        let reason = if tickets.is_empty() {
            let mut removed = BTreeSet::new();
            for row in &rows {
                if self.source.blob(self.synced, &row.path)?.is_none() {
                    let _ = removed.insert(row.path.as_str());
                }
            }
            if !removed.is_empty() {
                let paths = removed.into_iter().collect::<Vec<_>>().join(", ");
                format!("{NOTHING_LEFT}{paths} not in synced commit {}", self.synced)
            } else if rows
                .iter()
                .any(|row| row.state == DecisionFindingState::Built)
            {
                format!("{BUILT_IN}synced commit {}", self.synced)
            } else {
                format!("{NOTHING_LEFT}every finding is waived")
            }
        } else {
            format!("{BUILT_IN}{}", tickets.join(", "))
        };
        follow::close(self.effects, self.notes, issue, reason);
        let _ = self.decisions.closed.insert(issue.to_owned());
        Ok(true)
    }

    fn lower_rank(&self, family: Family, member: &str) -> bool {
        self.state
            .queue
            .family_pilot_scopes
            .iter()
            .any(|(&higher, scope)| {
                family != Family::Modules && higher < family && scope.includes(member)
            })
    }

    pub(in crate::next) fn approved_priorities(
        &mut self,
        work: &DecisionWork,
    ) -> Result<Vec<DecisionPriority>, QueueError> {
        if work.members.is_empty() {
            return Ok(Vec::new());
        }
        let tip = self.source.tip(self.synced)?;
        let mut priorities = Vec::new();
        for members in &work.members {
            let Some(first) = members.ids.first() else {
                continue;
            };
            let first = self.decisions.finding(first)?;
            let rule = self
                .catalog
                .rule(rule_snapshot::base_rule(&members.decision.rule))?;
            priorities.push(DecisionPriority {
                kind:   if rule.policy.tier == Tier::D {
                    TicketKind::Structure
                } else {
                    TicketKind::Proposal
                },
                family: members.decision.family,
                member: tip.crate_of(&first.path).to_owned(),
            });
        }
        Ok(priorities)
    }

    pub(in crate::next) fn queued_proposal(&mut self, ticket: &StoredTicket) -> QueuedProposal {
        let mut result = QueuedProposal::Assignable;
        // The reply needs every decision file, even after a hold.
        for issue in ticket.issues() {
            let closed = self.decision_closed(&issue);
            let document = self.decisions.files.document(&issue);
            result = match (result, document.filter(|doc| doc.open_decision())) {
                (hold @ QueuedProposal::Hold(_), _) => hold,
                _ if closed => QueuedProposal::Drop(CLOSED_DECISION),
                (_, None) => QueuedProposal::Hold(issue),
                (QueuedProposal::Assignable, Some(doc)) if !doc.approved() => {
                    QueuedProposal::Drop(LOST_APPROVAL)
                },
                (current, _) => current,
            };
        }
        result
    }

    /// A saved file can say closed after the decision moves to the List.
    fn decision_closed(&self, issue: &Path) -> bool {
        let proposals = &self.state.queue.proposals;
        self.decisions.closed.contains(issue)
            || matches!(proposals, ProposalSource::Supplied(_))
                && proposals
                    .read(issue)
                    .is_ok_and(|record| record.header().values("status") == ["closed"])
    }

    pub(in crate::next) fn queued_names(
        &self,
        ticket: &StoredTicket,
    ) -> Result<BTreeSet<String>, QueueError> {
        Ok(self.decisions.rows.named(&ticket.finding_ids)?)
    }

    pub(in crate::next) fn queued_rename_plan(&self, ids: &BTreeSet<String>) -> QueuedRenamePlan {
        let mut plans = Vec::new();
        for id in ids {
            let read;
            let site = if let Some(site) = self.decisions.held.get(id) {
                site
            } else {
                read = match LedgerSnapshot::read_site_rows_in(
                    self.connection,
                    self.synced,
                    std::slice::from_ref(id),
                ) {
                    Ok(read) => read,
                    Err(error) => return QueuedRenamePlan::ReadFailure(error.into()),
                };
                let [FindingLookup::Held(site)] = read.as_slice() else {
                    return QueuedRenamePlan::ReadFailure(QueueError::MissingDecisionFinding(
                        id.clone(),
                    ));
                };
                site
            };
            let path = &site.finding.anchor.path;
            match RenameIntent::read(path, &site.finding.edit) {
                RenameIntent::FileMoves(plan) => plans.push(plan),
                RenameIntent::Unparsed => {
                    return QueuedRenamePlan::Refused {
                        reason: format!("{id}: cannot parse all file renames in {path}"),
                    };
                },
                RenameIntent::Qualified(_)
                | RenameIntent::Binding { .. }
                | RenameIntent::OtherKind => {},
            }
        }
        let reused = FileRenamePlan::reused_paths(&plans)
            .into_iter()
            .collect::<Vec<_>>();
        if reused.is_empty() {
            QueuedRenamePlan::Valid(plans)
        } else {
            QueuedRenamePlan::Refused {
                reason: format!(
                    "paths used in more than one file rename: {}",
                    reused.join(", ")
                ),
            }
        }
    }

    pub(in crate::next) fn queued_rank_reason(
        &mut self,
        ticket: &StoredTicket,
        ids: &BTreeSet<String>,
        work: &DecisionWork,
        sites: &mut RuleFindingReader,
    ) -> Result<Option<String>, QueueError> {
        if self
            .decisions
            .any_finding(ids, |row| work.follow.skipped.contains(&row.proposal))?
        {
            return Ok(Some("skipped by the declaration step".to_owned()));
        }
        if self
            .decisions
            .any_finding(ids, |row| row.state != DecisionFindingState::Filed)?
        {
            return Ok(Some("a queued finding is no longer filed".to_owned()));
        }
        for path in &ticket.files {
            if let RankAdmission::WaitFor(higher) = self.work.ranked.admits(ticket.family, path) {
                let mut admission = if ids.is_empty() {
                    RankAdmission::WaitFor(higher)
                } else {
                    RankAdmission::Ready
                };
                for id in ids {
                    let row = self.decisions.finding(id)?;
                    if row.path == *path && !self.finding_exempts(ticket.family, id)? {
                        admission = RankAdmission::WaitFor(higher);
                        break;
                    }
                }
                if let RankAdmission::WaitFor(higher) = admission {
                    return Ok(Some(format!(
                        "{path} has open {} work",
                        super::super::take::family_name(higher)
                    )));
                }
            }
        }
        if self.lower_rank(ticket.family, &ticket.member) {
            for id in ids {
                if let Some(held) = self.decisions.held.get(id)
                    && matches!(
                        sites.filing_eligibility(held, self.synced, self.source)?,
                        FilingEligibility::Refused
                    )
                {
                    let row = self.decisions.finding(id)?;
                    return Ok(Some(format!(
                        "{id} {} changed since it was judged",
                        row.path
                    )));
                }
            }
        }
        Ok(None)
    }

    pub(in crate::next) fn stored_site_reader(&mut self) -> RuleFindingReader {
        RuleFindingReader::new(
            self.pins.clone(),
            ApprovalSnapshot::default(),
            self.decisions.projected_sites().built().to_vec(),
        )
    }

    pub(in crate::next) fn finding_exempts(
        &mut self,
        family: Family,
        id: &str,
    ) -> Result<bool, QueueError> {
        let Some(held) = self.decisions.held.get(id) else {
            return Ok(false);
        };
        evidence::rank_exempts(
            self.source,
            self.synced,
            self.catalog,
            family,
            self.decisions.finding(id)?,
            held,
            &self.decisions.rows.findings,
        )
    }

    pub(in crate::next) fn decision_rank_notes(
        &mut self,
        work: &DecisionWork,
        notes: &mut RankNotes,
    ) -> Result<(), QueueError> {
        for RankMember { family, id, path } in &work.rank_members {
            if let RankAdmission::WaitFor(higher) = self.work.note_ranks.admits(*family, path)
                && let RankAdmission::WaitFor(_) = self.work.ranked.admits(*family, path)
                && let Entry::Vacant(note) = notes.entry((path.clone(), *family))
                && self.decisions.finding(id)?.state == DecisionFindingState::Filed
                && !self.finding_exempts(*family, id)?
            {
                let _ = note.insert(higher);
            }
        }
        Ok(())
    }

    pub(in crate::next) fn reload_members(&self, work: &mut DecisionWork) {
        work.members = self.decisions.members(self.catalog);
        work.rank_members = self.decisions.rank_members(&work.members);
    }
}

#[derive(Default)]
struct DecisionReadings {
    left:       HashSet<String>,
    resolution: FollowResolution,
}

#[derive(Default)]
enum FollowResolution {
    #[default]
    Unchanged,
    Resolved,
}

enum SettledDecision {
    Open(BTreeMap<String, Vec<String>>),
    Closed,
}

fn belongs(row: &DecisionFinding, decision: &ApprovedDecision, catalog: &Catalog) -> bool {
    row.state == DecisionFindingState::Filed
        && row.build_ticket.is_empty()
        && row.proposal == decision.path
        && catalog
            .rule(rule_snapshot::base_rule(&row.rule))
            .is_ok_and(|rule| rule.policy.family == RuleFamily::Known(decision.family))
}

fn occupied_destination(
    source: &mut FindingSource<'_>,
    synced: &str,
    unit: &CommitResolution,
    plan: &FileRenamePlan,
    id: &str,
) -> Result<Option<String>, QueueError> {
    let head = match unit {
        CommitResolution::Resolved(head) if head != synced => Some(head.as_str()),
        _ => None,
    };
    for commit in std::iter::once(synced).chain(head) {
        let TreeBlobs::Listed(entries) = source.tree(commit)? else {
            return Ok(Some(format!("cannot read destination at {commit}")));
        };
        for item in plan.moves() {
            if !entries
                .get(&item.old)
                .is_some_and(crate::finding_source::TreeEntry::is_regular_file)
            {
                return Ok(Some(format!("rename source {} is missing", item.old)));
            }
            for path in [
                item.new.as_str(),
                item.old.strip_suffix(".rs").unwrap_or(&item.old),
                item.new.strip_suffix(".rs").unwrap_or(&item.new),
            ] {
                if entries.contains_key(path) {
                    return Ok(Some(format!(
                        "rename path {path} already exists. Read {id} again, unless an approved rename moves it away."
                    )));
                }
            }
        }
    }
    Ok(None)
}

fn footprint_base(base: &CommitResolution) -> FootprintBase {
    match base {
        CommitResolution::Resolved(commit) => FootprintBase::WithBase(commit.clone()),
        CommitResolution::Unresolved => FootprintBase::SyncedOnly,
    }
}

fn decision_wait(notes: &mut Vec<Note>, issue: &Path, reason: String) {
    notes.push(Note::DecisionWait {
        issue: issue.to_owned(),
        reason,
    });
}

fn finding_waits(notes: &mut Vec<Note>, issue: &Path, waits: BTreeMap<(String, String), usize>) {
    notes.extend(
        waits
            .into_iter()
            .map(|((path, reason), count)| Note::FindingWait {
                issue: issue.to_owned(),
                path,
                count,
                reason,
            }),
    );
}

enum FileCheck {
    Outside,
    Structure,
    Held,
    Unsynced,
    Available,
}

enum ScopeCoverage {
    Inside,
    IncludesOutside,
}

enum MainFootprint {
    Certain,
    Uncertain,
}

impl DecisionSelection<'_, '_> {
    fn check_decision_files(
        &mut self,
        decision: &ApprovedDecision,
        work: &DecisionWork,
        files: BTreeMap<String, Vec<String>>,
        edits: &mut FootprintReader<'_>,
        mut main_edits: Option<&mut FootprintReader<'_>>,
        result: &mut DecisionLoop,
    ) -> Result<(), QueueError> {
        let free = self.check_file_access(decision, work, files)?;
        let tip = self.source.tip(self.synced)?;
        let kind = if self
            .catalog
            .rule(rule_snapshot::base_rule(&decision.rule))?
            .policy
            .tier
            == Tier::D
        {
            TicketKind::Structure
        } else {
            TicketKind::Proposal
        };
        let mut waits = BTreeMap::new();
        let mut available: Vec<DecisionCandidate> = Vec::new();
        let mut footprints = Vec::new();
        for (path, ids) in free {
            let footprint = self.decision_footprint(work, &path, &ids, edits, &mut waits)?;
            if !footprint.findings.is_empty() {
                footprints.push((path, footprint));
            }
        }
        finding_waits(self.notes, &decision.path, waits);
        for (path, mut footprint) in footprints {
            let member = tip.crate_of(&path);
            let wait = self.decision_ticket_wait(
                decision,
                member,
                &mut footprint,
                main_edits.as_deref_mut(),
            )?;
            if matches!(wait, DecisionWait::None) {
                if let Some(candidate) = available
                    .iter_mut()
                    .find(|candidate| candidate.member == member)
                {
                    candidate.findings.extend(footprint.findings);
                } else {
                    available.push(DecisionCandidate {
                        kind,
                        family: decision.family,
                        member: member.to_owned(),
                        issue: decision.path.clone(),
                        rule: rule_snapshot::base_rule(&decision.rule).to_owned(),
                        findings: footprint.findings,
                    });
                }
            } else if matches!(result.wait, DecisionWait::None) {
                result.wait = wait;
            }
        }
        result.candidates.extend(available);
        Ok(())
    }

    fn check_file_access(
        &mut self,
        decision: &ApprovedDecision,
        work: &DecisionWork,
        files: BTreeMap<String, Vec<String>>,
    ) -> Result<BTreeMap<String, Vec<String>>, QueueError> {
        let tip = self.source.tip(self.synced)?;
        let mut structure = Vec::new();
        let mut busy = Vec::new();
        let mut changed = Vec::new();
        let mut coverage = ScopeCoverage::Inside;
        let mut free = BTreeMap::new();
        for (path, mut ids) in files {
            match self.file_admission(decision, work, &path, tip.crate_of(&path), &mut ids)? {
                FileCheck::Outside => coverage = ScopeCoverage::IncludesOutside,
                FileCheck::Structure => {
                    structure.push(format!("{path} has pending or open structure work"));
                },
                FileCheck::Held => {
                    if matches!(
                        self.work.ranked.admits(decision.family, &path),
                        RankAdmission::Ready
                    ) {
                        busy.push(format!("{path} busy"));
                    }
                },
                FileCheck::Unsynced => {
                    let commit = self.unsynced[&path].as_str();
                    let tip = self.synced;
                    changed.push(format!(
                        "{path} changed in {}, not in the synced tip {}",
                        commit.get(..SHORT_COMMIT_WIDTH).unwrap_or(commit),
                        tip.get(..SHORT_COMMIT_WIDTH).unwrap_or(tip)
                    ));
                },
                FileCheck::Available => {
                    let _ = free.insert(path, ids);
                },
            }
        }
        if matches!(coverage, ScopeCoverage::IncludesOutside) {
            decision_wait(self.notes, &decision.path, "outside pilot scope".to_owned());
        }
        for reason in structure.into_iter().chain(busy).chain(changed) {
            decision_wait(self.notes, &decision.path, reason);
        }
        Ok(free)
    }

    fn file_admission(
        &mut self,
        decision: &ApprovedDecision,
        work: &DecisionWork,
        path: &str,
        member: &str,
        ids: &mut Vec<String>,
    ) -> Result<FileCheck, QueueError> {
        if !self.state.queue.in_pilot_scope(member) {
            return Ok(FileCheck::Outside);
        }
        if work.structure.contains(path) {
            return Ok(FileCheck::Structure);
        }
        if !matches!(self.busy.availability(path), FileAvailability::Free) {
            return Ok(FileCheck::Held);
        }
        if self.unsynced.contains_key(path) {
            return Ok(FileCheck::Unsynced);
        }
        if let RankAdmission::WaitFor(_) = self.work.ranked.admits(decision.family, path) {
            let mut exempt = Vec::new();
            for id in std::mem::take(ids) {
                let row = self.decisions.finding(&id)?;
                if let Some(held) = self.decisions.held.get(&id)
                    && evidence::rank_exempts(
                        self.source,
                        self.synced,
                        self.catalog,
                        decision.family,
                        row,
                        held,
                        &self.decisions.rows.findings,
                    )?
                {
                    exempt.push(id);
                }
            }
            *ids = exempt;
        }
        Ok(if ids.is_empty() {
            FileCheck::Held
        } else {
            FileCheck::Available
        })
    }

    fn decision_footprint(
        &mut self,
        work: &DecisionWork,
        path: &str,
        ids: &[String],
        edits: &mut FootprintReader<'_>,
        waits: &mut BTreeMap<(String, String), usize>,
    ) -> Result<DecisionFootprint, QueueError> {
        let mut result = DecisionFootprint::default();
        for id in ids {
            let Some(site) = self.decisions.held.get(id) else {
                continue;
            };
            let finding = &site.finding;
            let footprint = edits
                .read(finding, self.source)
                .map_err(FindingFailure::from)?;
            let reason = footprint
                .uncertain()
                .first()
                .map(|uncertain| {
                    format!("{uncertain} has a path attribute the rename gate cannot read")
                })
                .or_else(|| {
                    footprint
                        .files()
                        .iter()
                        .find(|file| work.structure.contains(*file))
                        .map(|structure| format!("edits {structure}, waiting for structure"))
                })
                .or_else(|| {
                    footprint
                        .files()
                        .iter()
                        .find(|file| {
                            !matches!(self.busy.availability(file), FileAvailability::Free)
                        })
                        .map(|file| format!("edits {file}, busy"))
                });
            if let Some(reason) = reason {
                *waits.entry((path.to_owned(), reason)).or_insert(0) += 1;
                continue;
            }
            let change = match self.queued_rename_plan(&BTreeSet::from([id.clone()])) {
                QueuedRenamePlan::Valid(mut plans) => {
                    if let Some(plan) = plans.pop() {
                        if let Some(reason) =
                            occupied_destination(self.source, self.synced, self.unit, &plan, id)?
                        {
                            *waits.entry((path.to_owned(), reason)).or_insert(0) += 1;
                            continue;
                        }
                        PlannedChange::File {
                            plan,
                            files: footprint.files().to_vec(),
                        }
                    } else {
                        let files = footprint.files().to_vec();
                        match RenameIntent::read(path, &finding.edit) {
                            RenameIntent::Qualified(rename) => PlannedChange::Qualified {
                                owner: rename.owner.to_owned(),
                                old: rename.old.to_owned(),
                                new: rename.new.to_owned(),
                                files,
                            },
                            RenameIntent::Binding { old, new } => PlannedChange::Binding {
                                path: path.to_owned(),
                                old: old.into(),
                                new: new.into(),
                                files,
                            },
                            _ => PlannedChange::Edit(files),
                        }
                    }
                },
                QueuedRenamePlan::Refused { reason } => {
                    *waits.entry((path.to_owned(), reason)).or_insert(0) += 1;
                    continue;
                },
                QueuedRenamePlan::ReadFailure(error) => return Err(error),
            };
            result.findings.push((id.clone(), change));
            result.paths.extend(footprint.files().iter().cloned());
        }
        Ok(result)
    }

    fn decision_ticket_wait(
        &mut self,
        decision: &ApprovedDecision,
        member: &str,
        footprint: &mut DecisionFootprint,
        main_edits: Option<&mut FootprintReader<'_>>,
    ) -> Result<DecisionWait, QueueError> {
        let mut certainty = MainFootprint::Certain;
        if let Some(edits) = main_edits {
            for (id, change) in &mut footprint.findings {
                let Some(site) = self.decisions.held.get(id) else {
                    continue;
                };
                let at_main = edits
                    .read(&site.finding, self.source)
                    .map_err(FindingFailure::from)?;
                if !at_main.uncertain().is_empty() {
                    certainty = MainFootprint::Uncertain;
                }
                let files = match change {
                    PlannedChange::File { files, .. }
                    | PlannedChange::Qualified { files, .. }
                    | PlannedChange::Binding { files, .. }
                    | PlannedChange::Edit(files) => files,
                };
                files.extend(at_main.files().iter().cloned());
                footprint.paths.extend(at_main.files().iter().cloned());
            }
        }
        if matches!(certainty, MainFootprint::Uncertain)
            && let Some(peer) = self.peers.first()
        {
            return Ok(DecisionWait::Merge(peer.block(
                "footprint unknown: selected footprint at main is uncertain".to_owned(),
            )));
        }
        let files: Vec<_> = footprint.paths.drain().collect();
        if let Some(wait) = self.peers.check(&files)? {
            return Ok(DecisionWait::Merge(wait));
        }
        Ok(self
            .changed
            .ticket_wait(TicketKind::Proposal, member, &decision.rule, &files)
            .map_or(DecisionWait::None, DecisionWait::Sync))
    }

    pub(in crate::next) fn queued_edit_paths(
        &mut self,
        ids: &BTreeSet<String>,
        base: &CommitResolution,
    ) -> Result<QueuedEditPaths, QueueError> {
        let mut reader =
            FootprintReader::new(self.repo, self.synced.to_owned(), footprint_base(base))
                .map_err(FindingFailure::from)?;
        let mut edits = QueuedEditPaths::default();
        for id in ids {
            let Some(site) = self.decisions.held.get(id) else {
                continue;
            };
            let footprint = reader
                .read(&site.finding, self.source)
                .map_err(FindingFailure::from)?;
            edits.files.extend(footprint.files().iter().cloned());
            edits
                .uncertain
                .extend(footprint.uncertain().iter().cloned());
        }
        Ok(edits)
    }
}

#[derive(Default)]
struct DecisionFootprint {
    findings: Vec<(String, PlannedChange)>,
    paths:    HashSet<String>,
}

#[derive(Default)]
pub(in crate::next) struct QueuedEditPaths {
    pub(in crate::next) files:     Vec<String>,
    pub(in crate::next) uncertain: Vec<String>,
}
