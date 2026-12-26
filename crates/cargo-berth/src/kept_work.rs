//! Judge the commits that only a cargo-berth ref can hold, and tell their owner one time.
//!
//! `crate::git` keeps each commit of an ended reservation until a proof permits the deletion of its
//! ref. A `board` or a `release` by hand gives that proof here. A `claim` gives none. A hook only
//! delivers a message that waits for its session.
//!
//! The record file is disposable: without it, a commit gets one more proof and an owner can get one
//! more message. The refs do not depend on it.

use std::collections::BTreeMap;
use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::fs;
use std::io::Write as _;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;
use std::time::SystemTime;

use serde::Deserialize;
use serde::Serialize;

use crate::config::BerthConfig;
use crate::config::ConfigError;
use crate::config::Enrollment;
use crate::constants::KEPT_WORK_RECORD_FILE_NAME;
use crate::constants::MAXIMUM_KEPT_WORK_PROOFS;
use crate::git;
use crate::git::HeldCommits;
use crate::git::OperationObjectReader;
use crate::git::Reachability;
use crate::git::RepositorySnapshot;
use crate::ids::GitObjectId;
use crate::ids::ReservationId;
use crate::ledger::IntegrationTarget;
use crate::ledger::JournalEvent;
use crate::ledger::Ledger;
use crate::ledger::LedgerError;
use crate::ledger::MUTATING_VERB_CONTENTION_TOLERANCE;
use crate::ledger::WorktreeContext;
use crate::ledger::publication;
use crate::output::EngineAnswerOccasion;
use crate::reservation;
use crate::reservation::KeptWork;
use crate::reservation::KeptWorkRelease;
use crate::reservation::ReleaseDisposition;
use crate::reservation::Reservation;
use crate::reservation::ReservationLifecycle;
use crate::reservation::RetainedReservationSet;
use crate::reservation::phase_boundary;
use crate::reservation::phase_boundary::CommitProof;
use crate::session;
use crate::session::HarnessSessionId;
use crate::session::HarnessSessionIdentity;
use crate::worktree::WorktreeHead;
use crate::worktree::WorktreeRegistry;
use crate::worktree::liveness::WorktreeRegistryError;

#[derive(Deserialize, Serialize)]
struct KeptReservation {
    /// The branch that judged the commits. It judges them also after the journal forgets the
    /// reservation.
    target:    IntegrationTarget,
    message:   OwnerMessage,
    judgments: Vec<Judgment>,
    proved:    ProvedCommits,
}

/// The commits in the ranges of a reservation that have a proof.
///
/// The history of `target_commit` has their changes. Each later commit of the target keeps that
/// history, so it needs no new proof. A target without `target_commit` in its history does.
#[derive(Clone, Deserialize, Serialize)]
struct ProvedCommits {
    target_commit: GitObjectId,
    commits:       Vec<GitObjectId>,
}

impl ProvedCommits {
    fn none(target_commit: &GitObjectId) -> Self {
        Self {
            target_commit: target_commit.clone(),
            commits:       Vec::new(),
        }
    }
}

/// The one message about the kept commits of a reservation.
#[derive(Deserialize, Serialize)]
enum OwnerMessage {
    NotIssued,
    /// The next hook or full pass of this session gives the message.
    Waiting {
        session: HarnessSessionId,
        commits: Vec<NamedCommit>,
    },
    Issued,
}

/// A commit in a message, with the full name of each ref that holds it.
#[derive(Deserialize, Serialize)]
struct NamedCommit {
    commit:     GitObjectId,
    references: Vec<String>,
}

/// The last proof attempt for one commit.
#[derive(Deserialize, Serialize)]
struct Judgment {
    commit:    GitObjectId,
    judged_at: SystemTime,
    result:    JudgmentResult,
}

#[derive(Clone, Deserialize, Serialize)]
enum JudgmentResult {
    /// The pass had no proof left for the other commits of the range, or it could not remove the
    /// refs of a proved commit. The next attempt continues after the [`ProvedCommits`].
    Incomplete,
    /// The result stays valid until one of these commits changes.
    Unproved {
        target_commit:   GitObjectId,
        holder_tip:      Option<GitObjectId>,
        /// The quoted name that prevents each comparison of the content.
        #[serde(default)]
        unholdable_file: Option<String>,
    },
    /// Git could not read the evidence.
    Unavailable,
}

/// The judgments and the messages of all reservations with kept commits.
#[derive(Default, Deserialize, Serialize)]
#[serde(transparent)]
struct KeptWorkRecord {
    reservations: BTreeMap<ReservationId, KeptReservation>,
}

impl KeptWorkRecord {
    fn path(worktree_context: &WorktreeContext) -> PathBuf {
        worktree_context
            .ledger_directory()
            .join(KEPT_WORK_RECORD_FILE_NAME)
    }

    fn read(path: &Path) -> Self {
        fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn publish(&self, path: &Path) {
        if self.reservations.is_empty() {
            std::mem::drop(fs::remove_file(path));
        } else {
            publication::publish_record(path, self);
        }
    }

    fn judgment(&self, kept: &KeptCommit) -> Option<&Judgment> {
        self.reservations
            .get(&kept.reservation_id)?
            .judgments
            .iter()
            .find(|judgment| judgment.commit == kept.commit)
    }

    /// Select the commits of one pass: first each commit without a judgment, then the commits with
    /// the oldest judgments.
    fn due<'record, 'kept>(
        &'record self,
        kept: &'kept [KeptCommit],
        limit: usize,
    ) -> Vec<(Option<&'record Judgment>, &'kept KeptCommit)> {
        let mut due = kept
            .iter()
            .map(|kept| (self.judgment(kept), kept))
            .filter(|(last, kept)| kept.is_due(*last))
            .collect::<Vec<_>>();
        due.sort_by_key(|(last, _)| last.map(|judgment| judgment.judged_at));
        due.truncate(limit);
        due
    }

    /// The commits that need no new proof for the target commit of `kept`.
    fn proved_commits(&self, repository: &RepositorySnapshot, kept: &KeptCommit) -> ProvedCommits {
        let repository_root = repository.repository_root();
        let has_proved_target = |proved: &ProvedCommits| {
            matches!(
                repository.trunk_history_has(
                    repository_root,
                    &kept.target_commit,
                    &proved.target_commit,
                ),
                Ok(true)
            ) || matches!(
                // The read above gives no answer for a shallow clone or a replace ref.
                git::reachability(repository_root, &proved.target_commit, &kept.target_commit),
                Ok(Reachability::Ancestor)
            )
        };
        let mut current = ProvedCommits::none(&kept.target_commit);
        if let Some(reservation) = self.reservations.get(&kept.reservation_id)
            && has_proved_target(&reservation.proved)
        {
            current.commits.clone_from(&reservation.proved.commits);
        }
        current
    }

    fn insert(&mut self, kept: &KeptCommit, result: JudgmentResult) {
        let reservation = self
            .reservations
            .entry(kept.reservation_id)
            .or_insert_with(|| KeptReservation {
                target:    kept.target.clone(),
                message:   OwnerMessage::NotIssued,
                judgments: Vec::new(),
                proved:    ProvedCommits::none(&kept.target_commit),
            });
        reservation.target.clone_from(&kept.target);
        reservation
            .judgments
            .retain(|judgment| judgment.commit != kept.commit);
        reservation.judgments.push(Judgment {
            commit: kept.commit.clone(),
            judged_at: SystemTime::now(),
            result,
        });
    }

    /// Save the proofs of a pass. A reservation without a judgment has no range to continue.
    fn save_proofs(&mut self, proved: &BTreeMap<ReservationId, ProvedCommits>) {
        for (id, proved) in proved {
            if let Some(reservation) = self.reservations.get_mut(id) {
                reservation.proved.clone_from(proved);
            }
        }
    }

    /// Whether a ref holds each commit of the record, and each waiting message has the present
    /// names of the refs.
    fn names_only(&self, held: &BTreeMap<ReservationId, HeldCommits>) -> bool {
        self.reservations.iter().all(|(id, reservation)| {
            let message_is_current = match &reservation.message {
                OwnerMessage::Waiting { commits, .. } => commits
                    .iter()
                    .all(|named| named.references == references(held, *id, &named.commit)),
                OwnerMessage::NotIssued | OwnerMessage::Issued => true,
            };
            message_is_current
                && reservation
                    .judgments
                    .iter()
                    .all(|judgment| !references(held, *id, &judgment.commit).is_empty())
        })
    }

    /// Forget each commit that no ref holds, and each reservation without a commit. Give each
    /// waiting message the present names of the refs.
    fn retain_held(&mut self, held: &BTreeMap<ReservationId, HeldCommits>) {
        self.reservations.retain(|id, reservation| {
            reservation
                .judgments
                .retain(|judgment| !references(held, *id, &judgment.commit).is_empty());
            if let OwnerMessage::Waiting { commits, .. } = &mut reservation.message {
                commits.retain_mut(|named| {
                    named.references = references(held, *id, &named.commit);
                    !named.references.is_empty()
                });
                if commits.is_empty() {
                    reservation.message = OwnerMessage::Issued;
                }
            }
            !reservation.judgments.is_empty()
        });
    }

    /// Give each reservation of `unreported` its one message.
    ///
    /// The message goes to the owner session. The command that ended the reservation also prints
    /// it.
    fn issue_messages(
        &mut self,
        unreported: &BTreeMap<ReservationId, Vec<&KeptCommit>>,
        held: &BTreeMap<ReservationId, HeldCommits>,
        events: &[JournalEvent],
        ended: &[ReservationId],
    ) -> Vec<String> {
        let session = current_session();
        let owners = events
            .iter()
            .filter_map(phase_boundary::reservation_session)
            .collect::<BTreeMap<_, _>>();
        let mut messages = Vec::new();
        for (&id, kept) in unreported {
            let Some(reservation) = self.reservations.get_mut(&id) else {
                continue;
            };
            let commits = kept
                .iter()
                .map(|kept| NamedCommit {
                    commit:     kept.commit.clone(),
                    references: references(held, id, &kept.commit),
                })
                .filter(|named| !named.references.is_empty())
                .collect::<Vec<_>>();
            // Another command can remove the refs or give the message before this one has the lock.
            if commits.is_empty() || !matches!(reservation.message, OwnerMessage::NotIssued) {
                continue;
            }
            let text = message_text(id, reservation, &commits);
            reservation.message = match owners.get(&id) {
                Some(owner) if session.as_ref() != Some(*owner) => {
                    if ended.contains(&id) {
                        messages.push(text);
                    }
                    OwnerMessage::Waiting {
                        session: (*owner).clone(),
                        commits,
                    }
                },
                Some(_) | None => {
                    messages.push(text);
                    OwnerMessage::Issued
                },
            };
        }
        if let Some(session) = &session {
            messages.extend(self.take_messages(session));
        }
        messages
    }

    fn has_message_for(&self, session: &HarnessSessionId) -> bool {
        self.reservations.values().any(
            |reservation| matches!(&reservation.message, OwnerMessage::Waiting { session: owner, .. } if owner == session),
        )
    }

    /// Take the messages that wait for `session`, so that no other reader gives them again.
    fn take_messages(&mut self, session: &HarnessSessionId) -> Vec<String> {
        self.reservations
            .iter_mut()
            .filter_map(|(id, reservation)| match &reservation.message {
                OwnerMessage::Waiting {
                    session: owner,
                    commits,
                } if owner == session => {
                    let text = message_text(*id, reservation, commits);
                    reservation.message = OwnerMessage::Issued;
                    Some(text)
                },
                OwnerMessage::Waiting { .. } | OwnerMessage::NotIssued | OwnerMessage::Issued => {
                    None
                },
            })
            .collect()
    }
}

/// Whether the owner gets a message about a commit without a proof.
#[derive(Clone, Copy, Eq, PartialEq)]
enum MessagePolicy {
    Permitted,
    /// The reservation is open, its owner ended it with `--keep-work`, or the journal does not
    /// have it.
    Withheld,
}

/// The commit of a reservation that another cargo-berth rule keeps.
enum HolderTip<'reservation> {
    /// The recorded HEAD keeps its ref without a proof.
    Recorded(&'reservation GitObjectId),
    /// `release --keep-work` keeps this commit until the target has it.
    KeptOnBranch(&'reservation GitObjectId),
    Absent,
}

/// One commit that needs a proof before its refs can go.
#[derive(Eq, PartialEq)]
struct KeptCommit {
    reservation_id: ReservationId,
    commit:         GitObjectId,
    /// A different commit of the same reservation that has its own ref.
    holder_tip:     Option<GitObjectId>,
    target:         IntegrationTarget,
    target_commit:  GitObjectId,
    message:        MessagePolicy,
}

/// What one full pass found before it takes the lock.
struct ReviewResult<'kept> {
    proved:     Vec<&'kept KeptCommit>,
    judged:     Vec<(&'kept KeptCommit, JudgmentResult)>,
    /// The commits with a proof in each range that the pass read.
    ranges:     BTreeMap<ReservationId, ProvedCommits>,
    /// The commits of each reservation that needs its message.
    unreported: BTreeMap<ReservationId, Vec<&'kept KeptCommit>>,
}

impl ReviewResult<'_> {
    /// Remove the proved refs, save the judgments, and return the messages.
    ///
    /// Another command can change the record and the refs before this one has the lock, so both are
    /// read again. If this one cannot get the lock, the next pass does not repeat the proofs.
    fn apply(
        &self,
        ledger: &Ledger,
        repository: &RepositorySnapshot,
        events: &[JournalEvent],
        ended: &[ReservationId],
        lock_wait: Duration,
    ) -> Result<Vec<String>, ReviewError> {
        let repository_root = repository.repository_root();
        let record_path = KeptWorkRecord::path(repository.context());
        ledger
            .under_mutation_lock(lock_wait, || {
                let mut record = KeptWorkRecord::read(&record_path);
                let held = git::held_commits(repository_root)?;
                let references = self
                    .proved
                    .iter()
                    .flat_map(|kept| references(&held, kept.reservation_id, &kept.commit))
                    .collect();
                git::remove_references(repository_root, references);
                self.save_judgments(&mut record);
                let held = git::held_commits(repository_root)?;
                record.retain_held(&held);
                let messages = record.issue_messages(&self.unreported, &held, events, ended);
                record.publish(&record_path);
                Ok(messages)
            })
            .map_err(|error| {
                self.save_without_lock(&record_path);
                ReviewError::from(error)
            })
    }

    fn save_judgments(&self, record: &mut KeptWorkRecord) {
        for (kept, result) in &self.judged {
            record.insert(kept, result.clone());
        }
        record.save_proofs(&self.ranges);
    }

    /// Save the results of the proofs, but remove no ref and issue no message.
    ///
    /// A command that has the lock can write the record at the same time. One of the two writes is
    /// then lost, so a later pass can repeat its proofs and its messages.
    fn save_without_lock(&self, record_path: &Path) {
        if self.proved.is_empty() && self.judged.is_empty() {
            return;
        }
        let mut record = KeptWorkRecord::read(record_path);
        for kept in &self.proved {
            record.insert(kept, JudgmentResult::Incomplete);
        }
        self.save_judgments(&mut record);
        record.publish(record_path);
    }
}

/// What one full pass can use.
#[derive(Clone, Copy)]
struct PassLimits {
    proofs:    usize,
    /// How long the pass waits for the lock after its proofs.
    lock_wait: Duration,
}

/// The proofs of one full pass.
struct ProofPass<'pass> {
    repository:  &'pass RepositorySnapshot,
    record:      &'pass KeptWorkRecord,
    /// One number for all kept commits, so a long range cannot make the command slow.
    proofs_left: usize,
    ranges:      BTreeMap<ReservationId, ProvedCommits>,
}

impl ProofPass<'_> {
    /// Prove the change of one commit in the range of `kept`, or tell why it has no proof.
    fn prove(&mut self, kept: &KeptCommit, commit: &GitObjectId) -> Result<(), JudgmentResult> {
        let proved = self
            .ranges
            .entry(kept.reservation_id)
            .or_insert_with(|| self.record.proved_commits(self.repository, kept));
        if proved.commits.contains(commit) {
            return Ok(());
        }
        let Some(proofs_left) = self.proofs_left.checked_sub(1) else {
            return Err(JudgmentResult::Incomplete);
        };
        self.proofs_left = proofs_left;
        match phase_boundary::commit_proof_on(
            self.repository,
            kept.reservation_id,
            commit,
            &kept.target_commit,
        ) {
            CommitProof::Proved => {
                proved.commits.push(commit.clone());
                Ok(())
            },
            CommitProof::Unproved => Err(kept.unproved(None)),
            CommitProof::UnholdableFile(file) => Err(kept.unproved(Some(file))),
            CommitProof::Unavailable => Err(JudgmentResult::Unavailable),
        }
    }
}

/// A read that stopped the review of the kept commits.
enum ReviewError {
    Ledger(LedgerError),
    Worktrees(WorktreeRegistryError),
}

impl Display for ReviewError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ledger(error) => error.fmt(formatter),
            Self::Worktrees(error) => error.fmt(formatter),
        }
    }
}

impl From<LedgerError> for ReviewError {
    fn from(error: LedgerError) -> Self { Self::Ledger(error) }
}

impl From<WorktreeRegistryError> for ReviewError {
    fn from(error: WorktreeRegistryError) -> Self { Self::Worktrees(error) }
}

impl<'reservation> From<&'reservation Reservation> for HolderTip<'reservation> {
    fn from(reservation: &'reservation Reservation) -> Self {
        let recorded = || Self::Recorded(phase_boundary::recorded_claim_tip(reservation));
        match reservation.lifecycle() {
            ReservationLifecycle::Active | ReservationLifecycle::Outstanding { .. } => recorded(),
            ReservationLifecycle::Released {
                disposition: ReleaseDisposition::KeptOnBranch(KeptWorkRelease { work, .. }),
            } => match work {
                KeptWork::Known(tip) => Self::KeptOnBranch(tip),
                KeptWork::HoldTransfer => Self::Absent,
                KeptWork::Unknown => recorded(),
            },
            ReservationLifecycle::Released { .. } => Self::Absent,
        }
    }
}

impl From<&Reservation> for MessagePolicy {
    fn from(reservation: &Reservation) -> Self {
        match reservation.lifecycle() {
            ReservationLifecycle::Active
            | ReservationLifecycle::Outstanding { .. }
            | ReservationLifecycle::Released {
                disposition: ReleaseDisposition::KeptOnBranch(_),
            } => Self::Withheld,
            ReservationLifecycle::Released { .. } => Self::Permitted,
        }
    }
}

impl KeptCommit {
    /// Whether the commits of the last judgment changed, so that a new proof can have a new result.
    fn is_due(&self, last: Option<&Judgment>) -> bool {
        !last.is_some_and(|judgment| {
            matches!(
                &judgment.result,
                JudgmentResult::Unproved { target_commit, holder_tip, .. }
                    if *target_commit == self.target_commit && *holder_tip == self.holder_tip
            )
        })
    }

    /// Whether the last attempt still tells the owner that this commit has no proof. A read that
    /// failed also counts, because its commit can stay without evidence.
    fn is_judged(&self, last: Option<&Judgment>) -> bool {
        last.is_some_and(|judgment| matches!(judgment.result, JudgmentResult::Unavailable))
            || !self.is_due(last)
    }

    fn unproved(&self, unholdable_file: Option<String>) -> JudgmentResult {
        JudgmentResult::Unproved {
            target_commit: self.target_commit.clone(),
            holder_tip: self.holder_tip.clone(),
            unholdable_file,
        }
    }

    /// Prove that the refs of this commit can go, or tell why it has no proof.
    ///
    /// Another ref of its reservation can reach the commit, or the target can have it in its
    /// history. If not, the target needs the change of each commit in the range that only this
    /// commit holds. The first commit without a proof stops the search.
    fn prove(
        &self,
        pass: &mut ProofPass<'_>,
        last: Option<&Judgment>,
    ) -> Result<(), JudgmentResult> {
        let repository = pass.repository;
        let repository_root = repository.repository_root();
        if let Some(holder_tip) = &self.holder_tip
            && matches!(
                git::reachability(repository_root, &self.commit, holder_tip),
                Ok(Reachability::Ancestor)
            )
        {
            return Ok(());
        }
        // Only the holder tip moved, so the target gives the same answer.
        if let Some(Judgment {
            result:
                JudgmentResult::Unproved {
                    target_commit,
                    unholdable_file,
                    ..
                },
            ..
        }) = last
            && *target_commit == self.target_commit
        {
            return Err(self.unproved(unholdable_file.clone()));
        }
        // A target that has the commit in its history keeps it. The read starts no Git process.
        if matches!(
            repository.trunk_history_has(repository_root, &self.target_commit, &self.commit),
            Ok(true)
        ) {
            return Ok(());
        }
        // The last commit is first, because its proof usually fails if the work did not land.
        pass.prove(self, &self.commit)?;
        git::newly_reachable_commits(repository_root, &self.target_commit, &self.commit)
            .map_err(|_| JudgmentResult::Unavailable)?
            .iter()
            .try_for_each(|commit| pass.prove(self, commit))
    }
}

/// Judge the kept commits after a full pass, and return the messages for the reader of the command.
///
/// `ended` names the reservations that this command ended or tried to end. `observed` is the
/// reservation set of its reconciliation. A hook judges nothing.
pub(crate) fn review(
    invocation_directory: &Path,
    ended: &[ReservationId],
    observed: &RetainedReservationSet,
) -> Vec<String> {
    match EngineAnswerOccasion::current() {
        EngineAnswerOccasion::DirectInvocation => {
            review_kept_commits(
                invocation_directory,
                ended,
                observed,
                PassLimits {
                    proofs:    MAXIMUM_KEPT_WORK_PROOFS,
                    lock_wait: MUTATING_VERB_CONTENTION_TOLERANCE,
                },
            )
            .unwrap_or_else(|error| {
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "cargo-berth could not check its kept commits: {error}. Their refs stay. The next `cargo-berth board` or `cargo-berth release` checks them again."
                );
                Vec::new()
            })
        },
        EngineAnswerOccasion::CompletedBashCall | EngineAnswerOccasion::OpeningSession => {
            Vec::new()
        },
    }
}

/// Take the messages that wait for the session of this hook. The read starts no Git process.
///
/// When another process holds the lock, the next hook gives the messages.
pub(crate) fn take_messages() -> Vec<String> {
    let (Some(session), Ok(directory)) = (current_session(), std::env::current_dir()) else {
        return Vec::new();
    };
    let Ok(worktree_context) = WorktreeContext::discover(&directory) else {
        return Vec::new();
    };
    let record_path = KeptWorkRecord::path(&worktree_context);
    if !KeptWorkRecord::read(&record_path).has_message_for(&session) {
        return Vec::new();
    }
    Ledger::open_from_discovered_worktree(&worktree_context)
        .and_then(|ledger| {
            ledger.under_mutation_lock(Duration::ZERO, || {
                let mut record = KeptWorkRecord::read(&record_path);
                let messages = record.take_messages(&session);
                record.publish(&record_path);
                Ok(messages)
            })
        })
        .unwrap_or_default()
}

fn current_session() -> Option<HarnessSessionId> {
    match session::current_process_harness_session() {
        HarnessSessionIdentity::Available {
            harness_session_id, ..
        } => Some(harness_session_id),
        HarnessSessionIdentity::Unavailable => None,
    }
}

fn review_kept_commits(
    invocation_directory: &Path,
    ended: &[ReservationId],
    observed: &RetainedReservationSet,
    limits: PassLimits,
) -> Result<Vec<String>, ReviewError> {
    let repository = RepositorySnapshot::discover(invocation_directory)?;
    let mut record = KeptWorkRecord::read(&KeptWorkRecord::path(repository.context()));
    let held = git::held_commits(repository.repository_root())?;
    if record.reservations.is_empty() && !held.values().any(HeldCommits::has_unproved_commits) {
        return Ok(Vec::new());
    }
    let configuration = BerthConfig::read(&repository.context().configuration_lookup())
        .map_err(LedgerError::from)?;
    let Enrollment::Enrolled(configuration) = configuration else {
        return Ok(Vec::new());
    };
    let trunk = configuration
        .repository_trunk()
        .map_err(ConfigError::InvalidTrunk)
        .map_err(LedgerError::from)?;
    let record_is_current = record.names_only(&held)
        && current_session().is_none_or(|session| !record.has_message_for(&session));
    if describes_refs(observed, &held, ended) {
        let kept = kept_commits(&repository, &record, &held, observed, &trunk);
        if record.due(&kept, limits.proofs).is_empty() {
            let unreported = unreported_commits(&repository, &record, &kept)?;
            if record_is_current && unreported.is_empty() {
                return Ok(Vec::new());
            }
            let ledger = Ledger::open_from_discovered_worktree(repository.context())?;
            let (events, _) = ledger.read_validated_journal()?.into_parts();
            let result = ReviewResult {
                proved: Vec::new(),
                judged: Vec::new(),
                ranges: BTreeMap::new(),
                unreported,
            };
            return result.apply(&ledger, &repository, &events, ended, limits.lock_wait);
        }
    }
    let ledger = Ledger::open_from_discovered_worktree(repository.context())?;
    let (events, reservations) = ledger.read_validated_journal()?.into_parts();
    let reservations = reservations
        .map_err(|error| LedgerError::ReservationReplay(ledger.journal_path().to_owned(), error))?;
    let kept = kept_commits(&repository, &record, &held, &reservations, &trunk);
    let mut proved = Vec::new();
    let mut judged = Vec::new();
    let mut pass = ProofPass {
        repository:  &repository,
        record:      &record,
        proofs_left: limits.proofs,
        ranges:      BTreeMap::new(),
    };
    for (last, kept) in record.due(&kept, limits.proofs) {
        match kept.prove(&mut pass, last) {
            Ok(()) => proved.push(kept),
            Err(result) => judged.push((kept, result)),
        }
    }
    let ranges = pass.ranges;
    // This copy finds the commits for a message, so that Git reads the branches before the lock.
    for (kept, result) in &judged {
        record.insert(kept, result.clone());
    }
    let unreported = unreported_commits(
        &repository,
        &record,
        kept.iter().filter(|kept| !proved.contains(kept)),
    )
    .unwrap_or_else(|error| {
        // The proofs are complete, so the pass still saves them.
        let _ = writeln!(
            std::io::stderr().lock(),
            "cargo-berth could not find the branches of its kept commits: {error}. The next `cargo-berth board` or `cargo-berth release` gives the messages."
        );
        BTreeMap::new()
    });
    if record_is_current && proved.is_empty() && judged.is_empty() && unreported.is_empty() {
        return Ok(Vec::new());
    }
    let result = ReviewResult {
        proved,
        judged,
        ranges,
        unreported,
    };
    result.apply(&ledger, &repository, &events, ended, limits.lock_wait)
}

/// The full name of each ref that holds `commit` for reservation `id`.
fn references(
    held: &BTreeMap<ReservationId, HeldCommits>,
    id: ReservationId,
    commit: &GitObjectId,
) -> Vec<String> {
    held.get(&id)
        .into_iter()
        .flat_map(|held| held.references(id, commit))
        .collect()
}

/// Tell which ref holds `commit` for reservation `id`. Without such a ref there is no answer.
pub(crate) fn commit_location(
    repository_root: &Path,
    id: ReservationId,
    commit: &GitObjectId,
) -> Option<String> {
    let held = git::held_commits(repository_root).ok()?;
    let reference = references(&held, id, commit).into_iter().next()?;
    Some(format!("cargo-berth keeps commit {commit} at {reference}"))
}

/// Whether `reservations` tells how each reservation with unproved commits ended.
///
/// The command can end a reservation of `ended` after it read `reservations`.
fn describes_refs(
    reservations: &RetainedReservationSet,
    held: &BTreeMap<ReservationId, HeldCommits>,
    ended: &[ReservationId],
) -> bool {
    held.iter()
        .filter(|(_, held)| held.has_unproved_commits())
        .all(|(id, held)| {
            !reservations.is_unloaded_settled(*id)
                && (!ended.contains(id)
                    || !held.show_an_end()
                    || reservations.reservation(*id).is_ok_and(|reservation| {
                        matches!(
                            reservation.lifecycle(),
                            ReservationLifecycle::Released { .. }
                        )
                    }))
        })
}

/// List each commit that needs a proof. A target that Git cannot read gives no commit.
fn kept_commits(
    repository: &RepositorySnapshot,
    record: &KeptWorkRecord,
    held: &BTreeMap<ReservationId, HeldCommits>,
    reservations: &RetainedReservationSet,
    trunk: &IntegrationTarget,
) -> Vec<KeptCommit> {
    let objects: OperationObjectReader = repository.object_reader();
    let reservations = reservations
        .iter()
        .map(|reservation| (reservation.id(), reservation))
        .collect::<BTreeMap<_, _>>();
    let mut target_commits = BTreeMap::new();
    let mut kept = Vec::new();
    for (&reservation_id, held) in held.iter().filter(|(_, held)| held.has_unproved_commits()) {
        let reservation = reservations.get(&reservation_id).copied();
        let recorded = match (reservation, record.reservations.get(&reservation_id)) {
            (Some(reservation), _) => reservation.target().or_trunk(trunk),
            (None, Some(recorded)) => &recorded.target,
            (None, None) => trunk,
        };
        let Ok(judging) = recorded.judging_branch(repository.repository_root(), trunk) else {
            continue;
        };
        let target = judging.target();
        let Some(target_commit) = target_commits
            .entry(target.clone())
            .or_insert_with(|| reservation::current_trunk(&objects, target.short_name()).ok())
            .clone()
        else {
            continue;
        };
        let holder_tip = reservation.map_or(HolderTip::Absent, HolderTip::from);
        let message = reservation.map_or(MessagePolicy::Withheld, MessagePolicy::from);
        // The journal names the tip also after a person dropped or moved its ref. The tip then
        // holds no commit.
        let (excluded, holder_tip) = match holder_tip {
            HolderTip::Recorded(tip) => (
                Some(tip),
                held.commits().any(|commit| commit == tip).then_some(tip),
            ),
            HolderTip::KeptOnBranch(tip) => (None, held.release_ref_holds(tip).then_some(tip)),
            HolderTip::Absent => (None, None),
        };
        kept.extend(
            held.commits()
                .filter(|commit| excluded != Some(*commit))
                .map(|commit| KeptCommit {
                    reservation_id,
                    commit: commit.clone(),
                    holder_tip: holder_tip.filter(|tip| *tip != commit).cloned(),
                    target: target.clone(),
                    target_commit: target_commit.clone(),
                    message,
                }),
        );
    }
    kept
}

/// Find the commits that need a message: the reservation has none yet, and no branch has the
/// commit.
///
/// One message names all the commits of a reservation, so it waits until each has a judgment. One
/// Git process reads the branches for all reservations.
fn unreported_commits<'kept>(
    repository: &RepositorySnapshot,
    record: &KeptWorkRecord,
    kept: impl IntoIterator<Item = &'kept KeptCommit>,
) -> Result<BTreeMap<ReservationId, Vec<&'kept KeptCommit>>, ReviewError> {
    let mut unreported = BTreeMap::<ReservationId, Vec<&KeptCommit>>::new();
    for kept in kept {
        if matches!(kept.message, MessagePolicy::Permitted) {
            unreported
                .entry(kept.reservation_id)
                .or_default()
                .push(kept);
        }
    }
    unreported.retain(|id, kept| {
        record
            .reservations
            .get(id)
            .is_some_and(|reservation| matches!(reservation.message, OwnerMessage::NotIssued))
            && kept
                .iter()
                .all(|kept| kept.is_judged(record.judgment(kept)))
    });
    if unreported.is_empty() {
        return Ok(unreported);
    }
    let worktree_heads = WorktreeRegistry::read_heads(repository)?
        .into_values()
        .filter_map(|head| match head {
            WorktreeHead::Resolved(head) => Some(head),
            WorktreeHead::Unavailable => None,
        })
        .collect::<Vec<_>>();
    let commits = unreported
        .values()
        .flatten()
        .map(|kept| kept.commit.clone())
        .collect();
    let repository_root = repository.repository_root();
    let without_branch = git::commits_without_branch(repository_root, commits, &worktree_heads)
        .map_err(|error| {
            LedgerError::reference(
                "find the branches of the kept commits in",
                repository_root,
                git::GIT_LOCAL_BRANCH_REF_PREFIX.to_owned(),
                error,
            )
        })?;
    unreported.retain(|_, kept| {
        kept.retain(|kept| without_branch.contains(&kept.commit));
        !kept.is_empty()
    });
    Ok(unreported)
}

/// The message for the commits of one reservation.
fn message_text(id: ReservationId, kept: &KeptReservation, commits: &[NamedCommit]) -> String {
    let target = kept.target.short_name();
    let causes = kept
        .judgments
        .iter()
        .filter(|judgment| commits.iter().any(|named| named.commit == judgment.commit))
        .filter_map(|judgment| match &judgment.result {
            JudgmentResult::Unproved {
                unholdable_file: Some(file),
                ..
            } => Some(format!(
                " cargo-berth cannot compare the work of commit {}, because no reservation can hold the file name {file}.",
                judgment.commit
            )),
            _ => None,
        })
        .collect::<Vec<_>>()
        .concat();
    let commands = commits
        .iter()
        .flat_map(|named| &named.references)
        .map(|reference| format!("`git update-ref -d {reference}`"))
        .collect::<Vec<_>>()
        .join(" and ");
    if let [NamedCommit { commit, .. }] = commits {
        format!(
            "Reservation {id} ended, but {target} has no proof of commit {commit}.{causes} cargo-berth keeps the commit. To continue the work, run `git branch <name> {commit}`. If you do not need it, run {commands}."
        )
    } else {
        let commits = commits
            .iter()
            .map(|named| named.commit.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "Reservation {id} ended, but {target} has no proof of commits {commits}.{causes} cargo-berth keeps the commits. To continue the work, run `git branch <name> <commit>` for each commit. If you do not need them, run {commands}."
        )
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::error::Error;
    use std::fs;
    use std::path::Path;
    use std::time::Duration;
    use std::time::SystemTime;

    use tempfile::TempDir;

    use super::HeldCommits;
    use super::JudgmentResult;
    use super::KeptCommit;
    use super::KeptWorkRecord;
    use super::MessagePolicy;
    use super::NamedCommit;
    use super::OwnerMessage;
    use super::PassLimits;
    use crate::constants::KEPT_WORK_RECORD_FILE_NAME;
    use crate::constants::MAXIMUM_KEPT_WORK_PROOFS;
    use crate::git;
    use crate::git::HistoryCommit;
    use crate::ids::GitObjectId;
    use crate::ids::ReservationId;
    use crate::ledger::IntegrationTarget;
    use crate::ledger::Ledger;
    use crate::reservation::RetainedReservationSet;

    const EARLIER_TARGET_COMMIT: &str = "1111111111111111111111111111111111111111";
    const TARGET_COMMIT: &str = "2222222222222222222222222222222222222222";
    /// The target does not have the work of the second commit.
    const UNPROVED_HISTORY: [HistoryCommit<'static>; 3] = [
        (&[], &[("shared.rs", "start\n")]),
        (&[1], &[("work.rs", "work\n")]),
        (&[1], &[("shared.rs", "target\n")]),
    ];
    /// Two parts of one file, before any work.
    const NO_PART: &[(&str, &str)] = &[("parts.rs", "first\n1\n2\n3\n4\n5\nsecond\n")];
    const FIRST_PART: &[(&str, &str)] = &[("parts.rs", "FIRST\n1\n2\n3\n4\n5\nsecond\n")];
    const BOTH_PARTS: &[(&str, &str)] = &[("parts.rs", "FIRST\n1\n2\n3\n4\n5\nSECOND\n")];

    fn kept_commit(number: usize) -> Result<KeptCommit, Box<dyn Error>> {
        Ok(KeptCommit {
            reservation_id: ReservationId::new(),
            commit:         format!("{number:040x}").parse()?,
            holder_tip:     None,
            target:         IntegrationTarget::from_branch_argument("main")
                .map_err(|_| "main is not a branch name")?,
            target_commit:  TARGET_COMMIT.parse()?,
            message:        MessagePolicy::Permitted,
        })
    }

    fn unproved(target_commit: &str) -> Result<JudgmentResult, Box<dyn Error>> {
        Ok(JudgmentResult::Unproved {
            target_commit:   target_commit.parse()?,
            holder_tip:      None,
            unholdable_file: None,
        })
    }

    #[test]
    fn a_damaged_record_is_an_empty_record() -> Result<(), Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join(KEPT_WORK_RECORD_FILE_NAME);
        let kept = kept_commit(1)?;
        let mut record = KeptWorkRecord::default();
        record.insert(&kept, unproved(TARGET_COMMIT)?);
        let complete = serde_json::to_vec(&record)?;

        fs::write(&path, &complete)?;
        assert!(
            KeptWorkRecord::read(&path).judgment(&kept).is_some(),
            "a complete record keeps its judgment"
        );
        fs::write(&path, &complete[..complete.len() / 2])?;
        assert!(KeptWorkRecord::read(&path).reservations.is_empty());
        Ok(())
    }

    #[test]
    fn one_pass_takes_new_commits_before_the_oldest_judgments() -> Result<(), Box<dyn Error>> {
        let kept = (0..=MAXIMUM_KEPT_WORK_PROOFS + 1)
            .map(kept_commit)
            .collect::<Result<Vec<_>, _>>()?;
        let mut record = KeptWorkRecord::default();
        // Only the last commit has no judgment. The first commit has the newest one.
        for (position, judged) in kept.iter().take(kept.len() - 1).enumerate() {
            record.insert(judged, unproved(EARLIER_TARGET_COMMIT)?);
            for judgment in record
                .reservations
                .get_mut(&judged.reservation_id)
                .into_iter()
                .flat_map(|reservation| &mut reservation.judgments)
            {
                judgment.judged_at = SystemTime::UNIX_EPOCH
                    + Duration::from_secs(u64::try_from(kept.len() - position)?);
            }
        }

        let selected = record
            .due(&kept, MAXIMUM_KEPT_WORK_PROOFS)
            .into_iter()
            .map(|(_, kept)| kept.commit.clone())
            .collect::<Vec<_>>();

        let expected = kept
            .iter()
            .rev()
            .take(MAXIMUM_KEPT_WORK_PROOFS)
            .map(|kept| kept.commit.clone())
            .collect::<Vec<_>>();
        assert_eq!(selected, expected);
        Ok(())
    }

    #[test]
    fn a_failed_read_is_judged_and_gets_another_attempt() -> Result<(), Box<dyn Error>> {
        let kept = kept_commit(1)?;
        let mut record = KeptWorkRecord::default();
        assert!(!kept.is_judged(record.judgment(&kept)));

        record.insert(&kept, JudgmentResult::Unavailable);
        assert!(kept.is_judged(record.judgment(&kept)));
        assert!(kept.is_due(record.judgment(&kept)));

        record.insert(&kept, unproved(TARGET_COMMIT)?);
        assert!(kept.is_judged(record.judgment(&kept)));
        assert!(!kept.is_due(record.judgment(&kept)));
        Ok(())
    }

    #[derive(Debug)]
    enum HistoryRead {
        InProcess,
        Git,
    }

    /// A repository with one kept ref. The journal does not have its reservation.
    struct KeptRef {
        repository:     TempDir,
        reservation_id: ReservationId,
        commit:         GitObjectId,
    }

    impl KeptRef {
        /// The last commit of `history` is the target. The ref holds the commit before it.
        fn before_target(history: &[HistoryCommit<'_>]) -> Result<Self, Box<dyn Error>> {
            let repository = tempfile::tempdir()?;
            let commits = git::import_commits(repository.path(), history)?;
            let [.., commit, _] = commits.as_slice() else {
                return Err("the history needs two commits".into());
            };
            Self::hold(repository, commit.clone())
        }

        fn hold(repository: TempDir, commit: GitObjectId) -> Result<Self, Box<dyn Error>> {
            Ledger::initialize(repository.path())?;
            let reservation_id = ReservationId::new();
            let kept = repository
                .path()
                .join(".git")
                .join(git::kept_work_ref_name(reservation_id));
            fs::create_dir_all(&kept)?;
            fs::write(kept.join(commit.to_string()), format!("{commit}\n"))?;
            Ok(Self {
                repository,
                reservation_id,
                commit,
            })
        }

        fn root(&self) -> &Path { self.repository.path() }

        fn review(&self) -> Result<Vec<String>, String> {
            self.review_with_limit(MAXIMUM_KEPT_WORK_PROOFS)
        }

        fn review_with_limit(&self, proofs: usize) -> Result<Vec<String>, String> {
            super::review_kept_commits(
                self.root(),
                &[],
                &RetainedReservationSet::default(),
                PassLimits {
                    proofs,
                    lock_wait: Duration::ZERO,
                },
            )
            .map_err(|error| error.to_string())
        }

        /// Do one pass while another command has the lock.
        fn assert_busy_review(&self) -> Result<(), Box<dyn Error>> {
            let review = Ledger::open(self.root())?
                .under_mutation_lock(Duration::ZERO, || Ok(self.review()))?;
            assert!(review.is_err(), "the pass cannot get the lock");
            assert_eq!(
                self.references()?.len(),
                1,
                "a pass without the lock removes no ref"
            );
            Ok(())
        }

        /// Do `COUNT` passes that each give one proof. Return the number of refs after each pass.
        fn refs_after_passes_of_one_proof<const COUNT: usize>(
            &self,
        ) -> Result<[usize; COUNT], Box<dyn Error>> {
            let mut refs = [0; COUNT];
            for count in &mut refs {
                self.review_with_limit(1)?;
                *count = self.references()?.len();
            }
            Ok(refs)
        }

        fn held(&self) -> Result<BTreeMap<ReservationId, HeldCommits>, Box<dyn Error>> {
            Ok(git::held_commits(self.root())?)
        }

        fn references(&self) -> Result<Vec<String>, Box<dyn Error>> {
            Ok(super::references(
                &self.held()?,
                self.reservation_id,
                &self.commit,
            ))
        }

        fn kept_commit(&self) -> Result<KeptCommit, Box<dyn Error>> {
            Ok(KeptCommit {
                reservation_id: self.reservation_id,
                commit: self.commit.clone(),
                ..kept_commit(1)?
            })
        }

        /// Without the journal, each read of the ledger fails.
        fn assert_second_pass_reads_no_ledger(&self) -> Result<(), Box<dyn Error>> {
            self.review()?;
            let ledger = Ledger::open(self.root())?;
            fs::remove_file(ledger.journal_path())?;
            assert_eq!(self.review()?, Vec::<String>::new());
            assert_eq!(self.references()?.len(), 1, "the ref stays");

            let record_path = ledger
                .journal_path()
                .with_file_name(KEPT_WORK_RECORD_FILE_NAME);
            fs::remove_file(record_path)?;
            assert!(
                self.review().is_err(),
                "a pass without judgments reads the ledger"
            );
            Ok(())
        }
    }

    #[test]
    fn a_judged_commit_needs_no_second_ledger_read() -> Result<(), Box<dyn Error>> {
        KeptRef::before_target(&UNPROVED_HISTORY)?.assert_second_pass_reads_no_ledger()
    }

    #[test]
    fn a_missing_commit_needs_no_second_ledger_read() -> Result<(), Box<dyn Error>> {
        let repository = tempfile::tempdir()?;
        git::import_commits(repository.path(), &UNPROVED_HISTORY)?;
        KeptRef::hold(repository, EARLIER_TARGET_COMMIT.parse()?)?
            .assert_second_pass_reads_no_ledger()
    }

    /// The kept merge and the target merged the same two commits. The kept merge took the file of
    /// the first one, so Git lists no changed file for it. The target has a different result.
    #[test]
    fn a_merge_without_a_changed_file_keeps_its_ref() -> Result<(), Box<dyn Error>> {
        let merge = KeptRef::before_target(&[
            (&[], &[("shared.rs", "start\n")]),
            (&[1], &[("shared.rs", "first\n")]),
            (&[1], &[("shared.rs", "second\n")]),
            (&[2, 3], &[]),
            (&[2, 3], &[("shared.rs", "target\n")]),
        ])?;
        merge.review()?;
        assert_eq!(merge.references()?.len(), 1);
        Ok(())
    }

    #[test]
    fn a_part_that_the_target_never_had_keeps_the_ref() -> Result<(), Box<dyn Error>> {
        let branch =
            KeptRef::before_target(&[(&[], NO_PART), (&[1], BOTH_PARTS), (&[1], FIRST_PART)])?;
        branch.review()?;
        assert_eq!(branch.references()?.len(), 1);
        Ok(())
    }

    /// The target got both parts in the second commit and gave back the second part in the last
    /// commit.
    #[test]
    fn a_part_that_the_target_undid_keeps_the_ref() -> Result<(), Box<dyn Error>> {
        let branch = KeptRef::before_target(&[
            (&[], NO_PART),
            (&[1], BOTH_PARTS),
            (&[1], BOTH_PARTS),
            (&[2], FIRST_PART),
        ])?;
        branch.review()?;
        assert_eq!(branch.references()?.len(), 1);
        Ok(())
    }

    /// The target got both parts in the second commit and changed the second part again.
    #[test]
    fn a_part_that_the_target_changed_again_keeps_no_ref() -> Result<(), Box<dyn Error>> {
        let branch = KeptRef::before_target(&[
            (&[], NO_PART),
            (&[1], BOTH_PARTS),
            (&[1], BOTH_PARTS),
            (&[2], &[("parts.rs", "FIRST\n1\n2\n3\n4\n5\nlater\n")]),
        ])?;
        branch.review()?;
        assert_eq!(branch.references()?, Vec::<String>::new());
        Ok(())
    }

    /// The range has two commits, so one pass with one proof cannot finish it. A pass that starts
    /// again at the last commit never gets to the first one.
    #[test]
    fn the_next_pass_continues_after_the_proved_commits() -> Result<(), Box<dyn Error>> {
        let branch = KeptRef::before_target(&[
            (&[], NO_PART),
            (&[1], FIRST_PART),
            (&[2], BOTH_PARTS),
            (&[1], BOTH_PARTS),
        ])?;
        assert_eq!(branch.refs_after_passes_of_one_proof()?, [1, 0]);
        Ok(())
    }

    /// The range needs two proofs. After the busy pass, one more proof is sufficient only if that
    /// pass saved its proofs.
    #[test]
    fn a_busy_lock_keeps_each_proof_for_the_next_pass() -> Result<(), Box<dyn Error>> {
        let landed = KeptRef::before_target(&[
            (&[], NO_PART),
            (&[1], FIRST_PART),
            (&[2], BOTH_PARTS),
            (&[1], BOTH_PARTS),
        ])?;
        landed.assert_busy_review()?;
        assert_eq!(landed.refs_after_passes_of_one_proof()?, [0]);
        Ok(())
    }

    /// A saved judgment needs no second proof, so the next pass does not read the ledger.
    #[test]
    fn a_busy_lock_keeps_each_judgment_for_the_next_pass() -> Result<(), Box<dyn Error>> {
        let kept = KeptRef::before_target(&UNPROVED_HISTORY)?;
        kept.assert_busy_review()?;
        fs::remove_file(Ledger::open(kept.root())?.journal_path())?;
        assert_eq!(kept.review()?, Vec::<String>::new());
        Ok(())
    }

    /// The target has the last commit of the range, but not the part that the first one had.
    #[test]
    fn a_stopped_pass_keeps_the_ref_of_an_undone_part() -> Result<(), Box<dyn Error>> {
        let branch = KeptRef::before_target(&[
            (&[], NO_PART),
            (&[1], BOTH_PARTS),
            (&[2], FIRST_PART),
            (&[1], FIRST_PART),
        ])?;
        assert_eq!(branch.refs_after_passes_of_one_proof()?, [1, 1, 1]);
        Ok(())
    }

    /// After the first pass, the target moves to a child of its commit, or to a commit that does
    /// not have it. Only the second target needs the proof of the last commit again. A shallow file
    /// makes Git read the history.
    #[test]
    fn a_rewritten_target_needs_each_proof_again() -> Result<(), Box<dyn Error>> {
        for (parent, history, refs) in [
            (4, HistoryRead::InProcess, [1, 0, 0]),
            (4, HistoryRead::Git, [1, 0, 0]),
            (1, HistoryRead::InProcess, [1, 1, 0]),
        ] {
            let repository = tempfile::tempdir()?;
            let commits = git::import_commits(
                repository.path(),
                &[
                    (&[], NO_PART),
                    (&[1], FIRST_PART),
                    (&[2], BOTH_PARTS),
                    (&[1], BOTH_PARTS),
                    (&[parent], &[BOTH_PARTS[0], ("target.rs", "target\n")]),
                ],
            )?;
            let [start, _, last, target, moved] = commits.as_slice() else {
                return Err("the history has five commits".into());
            };
            let main = repository.path().join(".git/refs/heads/main");
            if matches!(history, HistoryRead::Git) {
                fs::write(repository.path().join(".git/shallow"), format!("{start}\n"))?;
            }
            let branch = KeptRef::hold(repository, last.clone())?;
            fs::write(&main, format!("{target}\n"))?;
            let [first] = branch.refs_after_passes_of_one_proof()?;
            fs::write(&main, format!("{moved}\n"))?;
            let [second, third] = branch.refs_after_passes_of_one_proof()?;
            assert_eq!([first, second, third], refs, "{history:?}, parent {parent}");
        }
        Ok(())
    }

    /// Two passes can find the same commit before one of them has the lock. Each pass reads the
    /// record again under the lock, so the second pass gives no message and loses no judgment.
    #[test]
    fn two_writers_give_one_message_and_keep_each_judgment() -> Result<(), Box<dyn Error>> {
        let kept_ref = KeptRef::before_target(&UNPROVED_HISTORY)?;
        let held = kept_ref.held()?;
        let kept = kept_ref.kept_commit()?;
        let other = KeptCommit {
            reservation_id: kept.reservation_id,
            ..kept_commit(2)?
        };
        let directory = tempfile::tempdir()?;
        let path = directory.path().join(KEPT_WORK_RECORD_FILE_NAME);
        let write = |judged: &KeptCommit| -> Result<usize, Box<dyn Error>> {
            let mut record = KeptWorkRecord::read(&path);
            record.insert(judged, unproved(TARGET_COMMIT)?);
            let unreported = BTreeMap::from([(kept.reservation_id, vec![&kept])]);
            let messages = record.issue_messages(&unreported, &held, &[], &[]);
            record.publish(&path);
            Ok(messages.len())
        };

        assert_eq!(write(&kept)?, 1);
        assert_eq!(write(&other)?, 0);
        let record = KeptWorkRecord::read(&path);
        assert!(record.judgment(&kept).is_some());
        assert!(record.judgment(&other).is_some());
        Ok(())
    }

    #[test]
    fn a_waiting_message_gets_the_present_ref_names() -> Result<(), Box<dyn Error>> {
        let kept_ref = KeptRef::before_target(&UNPROVED_HISTORY)?;
        let held = kept_ref.held()?;
        let kept = kept_ref.kept_commit()?;
        let mut record = KeptWorkRecord::default();
        record.insert(&kept, unproved(TARGET_COMMIT)?);
        record
            .reservations
            .get_mut(&kept.reservation_id)
            .ok_or("the record has the reservation")?
            .message = OwnerMessage::Waiting {
            session: "owner".parse()?,
            commits: vec![NamedCommit {
                commit:     kept.commit.clone(),
                references: vec!["refs/cargo-berth/heads/earlier-name".to_owned()],
            }],
        };
        assert!(!record.names_only(&held));

        record.retain_held(&held);
        assert!(record.names_only(&held));
        Ok(())
    }
}
