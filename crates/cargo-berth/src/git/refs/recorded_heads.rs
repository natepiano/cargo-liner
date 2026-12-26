//! Keep each commit of a reservation reachable until a proof or a person permits its removal.
//!
//! `heads/<id>/<commit>` holds the recorded HEAD. It also holds each earlier HEAD that is not a
//! direct parent of the next one, and each replaced checkpoint that is not a direct parent of the
//! next one, until a proof. The end of the reservation moves these commits, and the protected
//! checkpoint, to `kept-work/<id>/<commit>`. `release --keep-work` uses the name `kept-work/<id>`.
//! Git cannot hold that name and a name below it, so `heads/<id>/` then keeps the other commits.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::Path;
use std::sync::OnceLock;

use gix::lock::acquire::Fail;
use gix::refs::Target;
use gix::refs::transaction::Change;
use gix::refs::transaction::PreviousValue;
use gix::refs::transaction::RefEdit;
use gix::refs::transaction::RefLog;

use super::CommitAvailability;
use super::GIT_FOR_EACH_REF_COMMAND;
use super::GitError;
use super::GitObjectId;
use super::GitOutputSource;
use super::KEPT_WORK_REF_PREFIX;
use super::OperationObjectReader;
use super::RESERVATION_RETENTION_REF_PREFIX;
use super::RepositoryRead;
use super::ReservationId;
use super::RetentionMaintenance;
use super::apply_transaction_with_policy;
use super::command;
use super::command::GitHookExecutionPolicy;
use super::kept_work_ref_name;
use super::read;
use crate::ledger::ClaimHeadSnapshot;
use crate::ledger::JournalEvent;
use crate::ledger::JournalOperation;
use crate::ledger::LedgerError;
use crate::ledger::ReservationSnapshot;
use crate::reservation::KeptWork;
use crate::reservation::KeptWorkRelease;
use crate::reservation::ReleaseDisposition;
use crate::reservation::Reservation;
use crate::reservation::ReservationLifecycle;
use crate::reservation::RetainedProtectedTip;
use crate::reservation::RetainedReservationSet;
use crate::reservation::phase_boundary;

/// Install handlers once before the first in-process reference edit.
/// Our handler preserves ignored signals because the gix signals feature does not.
#[allow(unsafe_code, reason = "POSIX signal handlers require libc")]
fn install_lock_cleanup() -> std::io::Result<()> {
    extern "C" fn terminate(signal: libc::c_int) {
        gix::tempfile::registry::cleanup_tempfiles_signal_safe();
        // SAFETY: raise is signal-safe. SA_RESETHAND restored the default action.
        unsafe {
            libc::raise(signal);
        }
    }

    // Initialize the registry outside the handler while it is still empty.
    gix::tempfile::registry::cleanup_tempfiles();
    for signal in [libc::SIGHUP, libc::SIGINT, libc::SIGQUIT, libc::SIGTERM] {
        // SAFETY: Both structures have valid storage. Set the mask and handler
        // before registration. Preserve inherited signal dispositions.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(signal, std::ptr::null(), &raw mut action) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if action.sa_sigaction != libc::SIG_DFL {
                continue;
            }
            action.sa_sigaction = terminate as *const () as libc::sighandler_t;
            action.sa_flags = libc::SA_RESETHAND;
            libc::sigfillset(&raw mut action.sa_mask);
            if libc::sigaction(signal, &raw const action, std::ptr::null_mut()) != 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
    }
    Ok(())
}

thread_local! {
    static HEAD_WARNINGS: std::cell::RefCell<Option<Vec<String>>> = const { std::cell::RefCell::new(None) };
}

/// `SessionStart` includes missing commits in its stdout response.
pub(crate) fn capture_head_warnings<T>(read: impl FnOnce() -> T) -> (T, Vec<String>) {
    let previous = HEAD_WARNINGS.replace(Some(Vec::new()));
    let result = read();
    (result, HEAD_WARNINGS.replace(previous).unwrap_or_default())
}

fn warn_missing_head(message: String) {
    HEAD_WARNINGS.with_borrow_mut(|warnings| match warnings {
        Some(messages) => {
            if !messages.contains(&message) {
                messages.push(message);
            }
        },
        None => {
            let _ = writeln!(std::io::stderr().lock(), "{message}");
        },
    });
}

/// Names all refs of cargo-berth in an error.
const NAMESPACE: &str = "refs/cargo-berth/";
const PREFIX: &str = "refs/cargo-berth/heads/";

fn name(id: ReservationId, tip: &GitObjectId) -> String { format!("{PREFIX}{id}/{tip}") }

/// The ref that keeps `commit` after reservation `id` ended.
fn kept_name(id: ReservationId, commit: &GitObjectId) -> String {
    format!("{}/{commit}", kept_work_ref_name(id))
}

const fn is_released(reservation: &Reservation) -> bool {
    matches!(
        reservation.lifecycle(),
        ReservationLifecycle::Released { .. }
    )
}

// The release check uses the recorded HEAD when the holder cannot supply a kept tip.
const fn needs_head(lifecycle: &ReservationLifecycle) -> bool {
    match lifecycle {
        ReservationLifecycle::Active | ReservationLifecycle::Outstanding { .. } => true,
        ReservationLifecycle::Released { disposition } => matches!(
            disposition,
            ReleaseDisposition::KeptOnBranch(KeptWorkRelease {
                work: KeptWork::Unknown,
                ..
            })
        ),
    }
}

/// Name `references` in a message by the kind that they all have.
pub(super) fn described(references: &[String]) -> String {
    let kind = if references
        .iter()
        .all(|reference| reference.starts_with(PREFIX))
    {
        "recorded HEAD reference"
    } else {
        "reservation commit reference"
    };
    format!("{kind} {}", references.join(", "))
}

fn write_error(root: &Path, references: &[String], error: GitError) -> LedgerError {
    let error = match error {
        GitError::LockRefused(lock) => GitError::RecordedHeadUpdateBlocked(lock),
        other => other,
    };
    LedgerError::reference("write the", root, described(references), error)
}

/// One change of a cargo-berth ref. No change follows a symbolic ref to the branch that it names.
#[derive(Clone, Copy)]
enum ReferenceEdit<'commit> {
    Place(&'commit GitObjectId),
    Delete,
    /// Delete the ref only while it holds this commit.
    DeleteAt(&'commit GitObjectId),
}

/// Keep first touches and post-commit observations within their Git process limits.
fn edit_heads(root: &Path, changes: &[(&str, ReferenceEdit<'_>)]) -> Result<(), GitError> {
    static CLEANUP_READY: OnceLock<bool> = OnceLock::new();
    let git_edit = || {
        let mut input = String::new();
        for (reference, edit) in changes {
            input.push_str("option no-deref\n");
            let _ = match edit {
                ReferenceEdit::Place(commit) => writeln!(input, "update {reference} {commit}"),
                ReferenceEdit::Delete => writeln!(input, "delete {reference}"),
                ReferenceEdit::DeleteAt(commit) => writeln!(input, "delete {reference} {commit}"),
            };
        }
        apply_transaction_with_policy(
            root,
            &input,
            GitHookExecutionPolicy::DeferrableRetentionMaintenance,
        )
    };
    let repository = match read::open(root)? {
        RepositoryRead::InProcess(repository) => repository,
        RepositoryRead::GitRequired(reason) => return reason.execute(git_edit),
    };
    if !*CLEANUP_READY.get_or_init(|| install_lock_cleanup().is_ok()) {
        return git_edit();
    }
    let object_id = |commit: &GitObjectId| {
        gix::ObjectId::from_hex(commit.to_string().as_bytes())
            .map_err(|error| read::failure(root, "parse recorded HEAD", error))
    };
    let mut edits = Vec::with_capacity(changes.len());
    for &(reference, edit) in changes {
        let name = reference
            .try_into()
            .map_err(|error| read::failure(root, "parse recorded HEAD reference", error))?;
        let delete = |expected| Change::Delete {
            expected,
            log: RefLog::AndReference,
        };
        let change = match edit {
            ReferenceEdit::Place(commit) => {
                let id = object_id(commit)?;
                // Unlike git update-ref, gix can create a ref to a missing object.
                repository
                    .find_commit(id)
                    .map_err(|error| read::failure(root, "verify recorded HEAD", error))?;
                Change::Update {
                    log:      gix::refs::transaction::LogChange::default(),
                    expected: PreviousValue::Any,
                    new:      Target::Object(id),
                }
            },
            ReferenceEdit::Delete => delete(PreviousValue::Any),
            ReferenceEdit::DeleteAt(commit) => delete(PreviousValue::MustExistAndMatch(
                Target::Object(object_id(commit)?),
            )),
        };
        edits.push(RefEdit::new(name, change));
    }
    // Use the same transaction as edit_references with zero wait for both locks.
    // Git can still write a loose ref when another writer holds packed-refs.lock.
    // Git retries the whole batch. Its diagnostic suffices if both attempts fail.
    let edit = || -> gix::Result<()> {
        let committer = repository.committer().transpose()?;
        repository
            .refs
            .transaction()
            .prepare(edits, Fail::Immediately, Fail::Immediately)?
            .commit(committer)?;
        Ok(())
    };
    edit().or_else(|_| git_edit())
}

/// Protect a new claim before either claim path appends it.
pub(crate) fn protect_claim(root: &Path, operation: &JournalOperation) -> Result<(), LedgerError> {
    if let JournalOperation::Claim {
        reservation_id,
        head_snapshot,
        ..
    } = operation
    {
        let (ClaimHeadSnapshot::Branch { head, .. } | ClaimHeadSnapshot::Detached { head }) =
            head_snapshot;
        protect_head(root, *reservation_id, head.as_ref())?;
    }
    Ok(())
}

fn protect_head(root: &Path, id: ReservationId, tip: &GitObjectId) -> Result<(), LedgerError> {
    let reference = name(id, tip);
    edit_heads(root, &[(&reference, ReferenceEdit::Place(tip))])
        .map_err(|error| write_error(root, &[reference], error))
}

/// Replay stopped before it could identify all the new tips. Keep every existing ref.
pub(crate) fn protect_batch_heads(root: &Path, events: &[JournalEvent]) -> Result<(), LedgerError> {
    for event in events {
        match &event.operation {
            JournalOperation::HolderMergeExtentObserved {
                extent,
                reservations,
            } => {
                if let Some(tip) = extent.work_tip() {
                    for observed in reservations.as_slice() {
                        protect_head(root, observed.reservation_id, tip)?;
                    }
                }
            },
            operation => protect_claim(root, operation)?,
        }
    }
    Ok(())
}

/// The ref `kept-work/<id>`. While it exists, Git accepts no name below it.
#[derive(Default)]
enum KeptReleaseRef {
    #[default]
    Absent,
    /// The ref holds this commit. A person can move the ref away from the kept tip.
    Holds(GitObjectId),
}

/// The commits that the refs of one reservation hold, without its protected checkpoint.
#[derive(Default)]
pub(crate) struct HeldCommits {
    /// The commits below `heads/<id>/`.
    recorded:    Vec<GitObjectId>,
    /// The commits below `kept-work/<id>/`.
    kept:        Vec<GitObjectId>,
    release_ref: KeptReleaseRef,
}

impl HeldCommits {
    /// Each commit once.
    pub(crate) fn commits(&self) -> impl Iterator<Item = &GitObjectId> {
        self.recorded.iter().chain(
            self.kept
                .iter()
                .filter(|kept| !self.recorded.contains(kept)),
        )
    }

    /// Whether a ref holds more than the recorded HEAD of a live reservation.
    pub(crate) const fn has_unproved_commits(&self) -> bool {
        !self.kept.is_empty()
            || self.recorded.len() > 1
            || (!self.recorded.is_empty() && self.has_release_ref())
    }

    /// Whether these refs show that the reservation ended.
    pub(crate) const fn show_an_end(&self) -> bool {
        !self.kept.is_empty() || self.has_release_ref()
    }

    /// Whether the name `kept-work/<id>` is in use.
    const fn has_release_ref(&self) -> bool { matches!(self.release_ref, KeptReleaseRef::Holds(_)) }

    /// Whether `kept-work/<id>` holds `tip`. A person can drop or move that ref.
    pub(crate) fn release_ref_holds(&self, tip: &GitObjectId) -> bool {
        matches!(&self.release_ref, KeptReleaseRef::Holds(commit) if commit == tip)
    }

    /// The full name of each ref that holds `commit` for reservation `id`.
    pub(crate) fn references(
        &self,
        id: ReservationId,
        commit: &GitObjectId,
    ) -> impl Iterator<Item = String> {
        let recorded = self.recorded.contains(commit).then(|| name(id, commit));
        let kept = self.kept.contains(commit).then(|| kept_name(id, commit));
        kept.into_iter().chain(recorded)
    }
}

/// Read the refs of all reservations in one pass.
pub(crate) fn held_commits(
    root: &Path,
) -> Result<BTreeMap<ReservationId, HeldCommits>, LedgerError> {
    let references = current(root, &[PREFIX, KEPT_WORK_REF_PREFIX])?;
    let mut held = BTreeMap::<ReservationId, HeldCommits>::new();
    for (reference, value) in references {
        let recorded = reference.strip_prefix(PREFIX);
        let Some(suffix) = recorded.or_else(|| reference.strip_prefix(KEPT_WORK_REF_PREFIX)) else {
            continue;
        };
        let (id, commit) = suffix
            .split_once('/')
            .map_or((suffix, None), |(id, commit)| (id, Some(commit)));
        let Ok(id) = id.parse::<ReservationId>() else {
            continue;
        };
        let Some(commit) = commit else {
            if recorded.is_none()
                && let Ok(commit) = value.parse()
            {
                held.entry(id).or_default().release_ref = KeptReleaseRef::Holds(commit);
            }
            continue;
        };
        // A ref with another value does not hold the commit of its name.
        let Ok(commit) = commit.parse::<GitObjectId>() else {
            continue;
        };
        if commit.to_string() != value {
            continue;
        }
        let commits = held.entry(id).or_default();
        if recorded.is_some() {
            commits.recorded.push(commit);
        } else {
            commits.kept.push(commit);
        }
    }
    Ok(held)
}

/// Remove refs whose commits have a proof. A failure keeps them for the next full pass.
pub(crate) fn remove_references(root: &Path, references: Vec<String>) {
    RetireHeads { stale: references }.delete(root, DeletionRetry::FullPass);
}

/// Delete each ref `kept-work/<id>` that still holds the tip of `landed`.
///
/// The target has these tips. A person can move the ref to a commit that the target does not have,
/// and that ref stays. No deletion changes the branch that a symbolic ref names. A failure keeps
/// the refs for the next reconciliation and does not stop this one.
pub(crate) fn remove_landed_kept_work(root: &Path, landed: &[(ReservationId, GitObjectId)]) {
    if landed.is_empty() {
        return;
    }
    let deletion = read_references(root, &[KEPT_WORK_REF_PREFIX]).and_then(|current| {
        let deletes = landed
            .iter()
            .map(|(id, tip)| (kept_work_ref_name(*id), tip))
            .filter(|(reference, tip)| current.get(reference) == Some(&tip.to_string()))
            .collect::<Vec<_>>();
        if deletes.is_empty() {
            return Ok(());
        }
        let edits = deletes
            .iter()
            .map(|(reference, tip)| (reference.as_str(), ReferenceEdit::DeleteAt(tip)))
            .collect::<Vec<_>>();
        edit_heads(root, &edits)
    });
    if let Err(error) = deletion {
        let references = landed
            .iter()
            .map(|(id, _)| kept_work_ref_name(*id))
            .collect::<Vec<_>>();
        report_failed_deletion(root, &references, error, DeletionRetry::Reconciliation);
    }
}

/// Give a ref to each of `commits` that no record of its live reservation names.
///
/// A file name that is not valid keeps a commit out of the journal, but not out of a ref. The end
/// of the reservation then keeps the commit.
///
/// The result has each reservation for which Git refused a ref. It must stay open, because no later
/// reconciliation lists the commits of a released one. Each reservation has its own transaction,
/// so a refusal does not stop the refs of the others.
pub(crate) fn protect_unrecorded_commits(
    root: &Path,
    reservations: &RetainedReservationSet,
    commits: &[(ReservationId, GitObjectId)],
) -> Vec<(ReservationId, LedgerError)> {
    let mut commits_by_reservation = BTreeMap::<ReservationId, Vec<&GitObjectId>>::new();
    for (id, commit) in commits {
        commits_by_reservation.entry(*id).or_default().push(commit);
    }
    let mut held = None;
    let mut refused = Vec::new();
    for (id, commits) in commits_by_reservation {
        let Ok(reservation) = reservations.reservation(id) else {
            continue;
        };
        let placed = held
            .take()
            .map_or_else(|| held_commits(root), Ok)
            .and_then(|read| {
                let held = held.insert(read).entry(id).or_default();
                place_unrecorded_commits(root, reservation, held, &commits)
            });
        if let Err(error) = placed {
            refused.push((id, error));
        }
    }
    refused
}

fn place_unrecorded_commits(
    root: &Path,
    reservation: &Reservation,
    held: &HeldCommits,
    commits: &[&GitObjectId],
) -> Result<(), LedgerError> {
    let id = reservation.id();
    let recorded_tip = phase_boundary::recorded_claim_tip(reservation);
    let mut changes = ReferenceChanges::default();
    for commit in commits
        .iter()
        .copied()
        .filter(|commit| *commit != recorded_tip)
    {
        changes.keep_commit(id, held, commit);
        changes.retire_direct_parents(root, id, held, commit, |parent| {
            parent == recorded_tip || commits.contains(&parent)
        });
    }
    changes.write(root)?.finish_operation(root);
    Ok(())
}

/// Read the loose and packed refs below each of the `prefixes`.
fn current(root: &Path, prefixes: &[&str]) -> Result<BTreeMap<String, String>, LedgerError> {
    read_references(root, prefixes).map_err(|error| {
        LedgerError::reference(
            "read reservation commit references under",
            root,
            NAMESPACE.to_owned(),
            error,
        )
    })
}

fn read_references(root: &Path, prefixes: &[&str]) -> Result<BTreeMap<String, String>, GitError> {
    let repository = match read::open(root)? {
        RepositoryRead::InProcess(repository) => repository,
        RepositoryRead::GitRequired(reason) => {
            return reason.execute(|| {
                let reply = command::query(
                    root,
                    [
                        GIT_FOR_EACH_REF_COMMAND,
                        "--format=%(refname) %(objectname)",
                    ]
                    .iter()
                    .chain(prefixes),
                )?
                .success()?;
                let output = reply.output;
                Ok(GitOutputSource::Child(&reply.source)
                    .text(output.stdout)?
                    .lines()
                    .filter_map(|line| line.split_once(' '))
                    .map(|(reference, tip)| (reference.to_owned(), tip.to_owned()))
                    .collect())
            });
        },
    };
    let refs = repository
        .references()
        .map_err(|error| read::failure(root, "open retention references", error))?;
    let mut current = BTreeMap::new();
    for prefix in prefixes {
        for entry in refs
            .prefixed(*prefix)
            .map_err(|error| read::failure(root, "list retention references", error))?
        {
            let reference =
                entry.map_err(|error| read::failure(root, "read retention reference", error))?;
            if let Some(id) = reference.try_id() {
                current.insert(reference.name().as_bstr().to_string(), id.to_string());
            }
        }
    }
    Ok(current)
}

/// What the end of a reservation does with the commits that only its refs hold.
enum EndedWork<'disposition> {
    /// A person discarded the work.
    Discarded,
    /// `release --keep-work` named this commit, and `kept-work/<id>` holds it.
    KeptOnBranch(&'disposition GitObjectId),
    /// `release --keep-work` could not name a commit, so the recorded HEAD keeps its ref.
    RecordedHead,
    /// A proof of the reservation covers only its files, so each commit stays until its own proof.
    Kept,
}

impl<'disposition> From<&'disposition ReleaseDisposition<KeptWorkRelease>>
    for EndedWork<'disposition>
{
    fn from(disposition: &'disposition ReleaseDisposition<KeptWorkRelease>) -> Self {
        match disposition {
            ReleaseDisposition::Abandoned(_) => Self::Discarded,
            ReleaseDisposition::RetiredOrphan(reason) if !reason.is_derived() => Self::Discarded,
            ReleaseDisposition::KeptOnBranch(KeptWorkRelease { work, .. }) => match work {
                KeptWork::Known(tip) => Self::KeptOnBranch(tip),
                KeptWork::HoldTransfer => Self::Kept,
                KeptWork::Unknown => Self::RecordedHead,
            },
            ReleaseDisposition::RetiredOrphan(_)
            | ReleaseDisposition::Integrated
            | ReleaseDisposition::RewrittenIntegration(_)
            | ReleaseDisposition::UnchangedScopes(_) => Self::Kept,
        }
    }
}

/// A commit that needs a ref, if Git still has the commit.
struct CommitPlacement {
    reference: String,
    commit:    GitObjectId,
    /// The ref that holds the commit until the new ref exists.
    previous:  Option<String>,
}

/// The ref edits of one pass.
#[derive(Default)]
struct ReferenceChanges {
    /// Commits that need a ref. A missing commit gets none and keeps its previous ref.
    wanted:  Vec<CommitPlacement>,
    /// New refs that Git must accept before the append, each with its commit.
    placed:  Vec<(String, GitObjectId)>,
    /// Refs to delete before the append, because `--keep-work` then uses a name above them.
    blocked: Vec<String>,
    /// Refs to delete after the append.
    stale:   Vec<String>,
}

impl ReferenceChanges {
    /// Give each commit of an ended reservation its ref. No ref holds a commit of `unheld` yet.
    fn end(
        &mut self,
        id: ReservationId,
        held: &HeldCommits,
        work: &EndedWork<'_>,
        unheld: &[GitObjectId],
    ) {
        if matches!(work, EndedWork::Discarded) {
            for commit in held.commits() {
                self.stale.extend(held.references(id, commit));
            }
            return;
        }
        let stays_below_heads = held.has_release_ref() || matches!(work, EndedWork::RecordedHead);
        for commit in held.commits().chain(unheld) {
            let recorded = (name(id, commit), held.recorded.contains(commit));
            let kept = (kept_name(id, commit), held.kept.contains(commit));
            let ((home, at_home), (other, at_other)) = if stays_below_heads {
                (recorded, kept)
            } else {
                (kept, recorded)
            };
            let held_by_release_ref = held.release_ref_holds(commit)
                && matches!(work, EndedWork::KeptOnBranch(tip) if *tip == commit);
            if held_by_release_ref && !at_home && !at_other {
                continue;
            }
            if held_by_release_ref {
                self.stale.push(home.clone());
            }
            let previous = at_other.then_some(other);
            if !at_home {
                self.wanted.push(CommitPlacement {
                    reference: home,
                    commit: commit.clone(),
                    previous,
                });
            } else if let Some(previous) = previous {
                self.retire(previous);
            }
        }
    }

    /// Retire the refs that the recorded HEAD `tip` of a live reservation replaces.
    ///
    /// A hook also gets here, so the only test is one commit read: a direct parent stays reachable
    /// from `tip`. The next full pass judges each other commit.
    fn follow_head(
        &mut self,
        root: &Path,
        id: ReservationId,
        held: &HeldCommits,
        tip: &GitObjectId,
    ) {
        self.retire_direct_parents(root, id, held, tip, |_| false);
        if held.kept.contains(tip) {
            self.stale.push(kept_name(id, tip));
        }
    }

    /// Retire the ref of each direct parent of `child`, unless the parent `stays`.
    fn retire_direct_parents(
        &mut self,
        root: &Path,
        id: ReservationId,
        held: &HeldCommits,
        child: &GitObjectId,
        stays: impl Fn(&GitObjectId) -> bool,
    ) {
        let mut earlier = held
            .recorded
            .iter()
            .filter(|recorded| *recorded != child && !stays(recorded))
            .peekable();
        if earlier.peek().is_none() {
            return;
        }
        let parents = direct_parents(root, child);
        for parent in earlier.filter(|recorded| parents.contains(&recorded.to_string())) {
            let reference = name(id, parent);
            if !self.stale.contains(&reference) {
                self.stale.push(reference);
            }
        }
    }

    /// Keep a commit of a live reservation until the next full pass judges it.
    fn keep_commit(&mut self, id: ReservationId, held: &HeldCommits, commit: &GitObjectId) {
        let reference = name(id, commit);
        if held.commits().any(|held| held == commit)
            || self
                .wanted
                .iter()
                .any(|placement| placement.reference == reference)
        {
            return;
        }
        self.wanted.push(CommitPlacement {
            reference,
            commit: commit.clone(),
            previous: None,
        });
    }

    /// Delete a ref whose commit has a second ref.
    fn retire(&mut self, reference: String) {
        if reference.starts_with(PREFIX) {
            self.stale.push(reference);
        } else {
            self.blocked.push(reference);
        }
    }

    /// Place each wanted commit that Git has. Git refuses a ref to a missing commit, and one
    /// refused ref stops the edits of all reservations.
    fn place_available_commits(&mut self, root: &Path) -> Result<(), LedgerError> {
        let wanted = std::mem::take(&mut self.wanted);
        let commits = wanted
            .iter()
            .map(|placement| placement.commit.clone())
            .collect::<Vec<_>>();
        let availability = commit_availability(root, &commits)?;
        for (placement, status) in wanted.into_iter().zip(availability) {
            if matches!(status, CommitAvailability::ObjectUnknown) {
                continue;
            }
            self.placed.push((placement.reference, placement.commit));
            if let Some(previous) = placement.previous {
                self.retire(previous);
            }
        }
        Ok(())
    }

    /// Write the new refs before the append, and keep the deletions for later.
    ///
    /// Only a deletion needs `packed-refs.lock`, so a stale lock does not stop the append.
    fn write(mut self, root: &Path) -> Result<RetireHeads, LedgerError> {
        self.place_available_commits(root)?;
        let changes = self
            .placed
            .iter()
            .map(|(reference, commit)| (reference.as_str(), ReferenceEdit::Place(commit)))
            .chain(
                self.blocked
                    .iter()
                    .map(|reference| (reference.as_str(), ReferenceEdit::Delete)),
            )
            .collect::<Vec<_>>();
        if !changes.is_empty()
            && let Err(error) = edit_heads(root, &changes)
        {
            let references = changes
                .iter()
                .map(|(reference, _)| (*reference).to_owned())
                .collect::<Vec<_>>();
            return Err(write_error(root, &references, error));
        }
        Ok(RetireHeads { stale: self.stale })
    }
}

/// Whether an append adds a record to the journal.
#[derive(Clone, Copy)]
pub(crate) enum AppendedRecords {
    Present,
    /// The reconciliation found nothing to record.
    Absent,
}

/// Give its own ref to each commit that only `reservations/<id>` holds after an earlier version
/// ended the reservation.
///
/// `reservations/<id>` goes without a proof when the last dependent reservation ends. Each end now
/// gives refs to its commits, so one complete pass is sufficient.
///
/// A complete pass writes `marker` if the append has a record or if it found a commit without a
/// ref. A deletion can also follow an append without a record, so the pass runs there too, but such
/// an append must not change the state. If the marker is lost, the next pass gives a ref again to
/// each commit whose kept ref is gone, also when a person dropped that ref.
pub(crate) fn keep_commits_of_earlier_ends(
    root: &Path,
    marker: &Path,
    reservations: &RetainedReservationSet,
    appended: AppendedRecords,
) -> Result<(), LedgerError> {
    if marker.exists() {
        return Ok(());
    }
    // A partial set does not know how unloaded settled work ended.
    let (unloaded, retained) = current(root, &[RESERVATION_RETENTION_REF_PREFIX])?
        .into_iter()
        .filter_map(|(reference, commit)| {
            let id = reference
                .strip_prefix(RESERVATION_RETENTION_REF_PREFIX)?
                .parse::<ReservationId>()
                .ok()?;
            Some((id, commit.parse::<GitObjectId>().ok()?))
        })
        .partition::<Vec<_>, _>(|(id, _)| reservations.is_unloaded_settled(*id));
    let mut changes = ReferenceChanges::default();
    if !retained.is_empty() {
        let mut held = held_commits(root)?;
        for (id, commit) in retained {
            let work = match reservations.reservation(id).map(Reservation::lifecycle) {
                Ok(ReservationLifecycle::Released { disposition }) => EndedWork::from(disposition),
                Ok(ReservationLifecycle::Active | ReservationLifecycle::Outstanding { .. }) => {
                    continue;
                },
                // The journal does not have this reservation.
                Err(_) => EndedWork::Kept,
            };
            let held = held.remove(&id).unwrap_or_default();
            if held.commits().all(|held| *held != commit) {
                let other_refs = HeldCommits {
                    release_ref: held.release_ref,
                    ..HeldCommits::default()
                };
                changes.end(id, &other_refs, &work, &[commit]);
            }
        }
    }
    let changes_state = !changes.wanted.is_empty() || matches!(appended, AppendedRecords::Present);
    changes.write(root)?;
    // Without the file, the next append does this pass again.
    if unloaded.is_empty() && changes_state {
        std::mem::drop(fs::write(marker, []));
    }
    Ok(())
}

/// The parents of `tip`. A repository that needs a Git process gives none, so each ref stays.
fn direct_parents(root: &Path, tip: &GitObjectId) -> Vec<String> {
    let Ok(RepositoryRead::InProcess(repository)) = read::open(root) else {
        return Vec::new();
    };
    gix::ObjectId::from_hex(tip.to_string().as_bytes())
        .ok()
        .and_then(|tip| repository.find_commit(tip).ok())
        .map_or_default(|commit| {
            commit
                .parent_ids()
                .map(|parent| parent.to_string())
                .collect()
        })
}

fn commit_availability(
    root: &Path,
    commits: &[GitObjectId],
) -> Result<Vec<CommitAvailability>, LedgerError> {
    if commits.is_empty() {
        return Ok(Vec::new());
    }
    OperationObjectReader::new(root)
        .commit_availability(commits)
        .map_err(|error| {
            LedgerError::reference(
                "check commits for reservation commit references under",
                root,
                NAMESPACE.to_owned(),
                error,
            )
        })
}

fn protected_checkpoint(reservation: &Reservation) -> Option<&GitObjectId> {
    match reservation.protected_checkpoint() {
        RetainedProtectedTip::Retained(tip) => Some(tip.as_ref()),
        RetainedProtectedTip::NotCheckpointed => None,
    }
}

/// The checkpoint of `before` that `checkpoint` replaces, unless it is a direct parent of
/// `checkpoint`.
fn replaced_checkpoint<'reservation>(
    root: &Path,
    before: &'reservation Reservation,
    checkpoint: Option<&GitObjectId>,
) -> Option<&'reservation GitObjectId> {
    let replaced = protected_checkpoint(before)?;
    checkpoint
        .is_none_or(|checkpoint| {
            checkpoint != replaced
                && !direct_parents(root, checkpoint).contains(&replaced.to_string())
        })
        .then_some(replaced)
}

/// The recorded HEAD, the protected checkpoint and the `replaced` checkpoint that no ref of `held`
/// holds.
fn unheld_commits(
    reservation: &Reservation,
    held: &HeldCommits,
    replaced: Option<&GitObjectId>,
) -> Vec<GitObjectId> {
    let mut unheld = Vec::new();
    for commit in std::iter::once(phase_boundary::recorded_claim_tip(reservation))
        .chain(protected_checkpoint(reservation))
        .chain(replaced)
    {
        if !unheld.contains(commit) && !held.commits().any(|held| held == commit) {
            unheld.push(commit.clone());
        }
    }
    unheld
}

/// When a failed deletion gets its next attempt.
#[derive(Clone, Copy)]
enum DeletionRetry {
    /// The report of this reconciliation names a refused lock, and the next one tries again.
    ReportedReconciliation,
    /// The next reconciliation tries again.
    Reconciliation,
    /// The next pass that judges the kept commits tries again.
    FullPass,
}

/// Name the refs that stay after a failed deletion, and the command that tries it again.
fn report_failed_deletion(
    root: &Path,
    references: &[String],
    error: GitError,
    retry: DeletionRetry,
) {
    let failure = LedgerError::reference("remove the", root, described(references), error);
    let next_attempt = match retry {
        DeletionRetry::ReportedReconciliation | DeletionRetry::Reconciliation => {
            "The next reconciliation"
        },
        DeletionRetry::FullPass => "The next `cargo-berth board`",
    };
    let _ = writeln!(
        std::io::stderr().lock(),
        "{failure}. {next_attempt} will retry the deletion."
    );
}

/// Defer deletion until the journal confirms the replacement or release.
#[derive(Default)]
pub(crate) struct RetireHeads {
    stale: Vec<String>,
}

impl RetireHeads {
    /// Repair old claims and protect new observations under the ledger lock.
    pub(crate) fn prepare(
        root: &Path,
        before: &RetainedReservationSet,
        after: &RetainedReservationSet,
    ) -> Result<Self, LedgerError> {
        let mut held = held_commits(root)?;
        let mut changes = ReferenceChanges::default();
        let mut repairs = Vec::new();
        for reservation in after.iter() {
            let id = reservation.id();
            let commits = held.remove(&id).unwrap_or_default();
            let tip = phase_boundary::recorded_claim_tip(reservation);
            let live_before = before
                .reservation(id)
                .ok()
                .filter(|before| !is_released(before));
            let replaced = live_before.and_then(|before| {
                replaced_checkpoint(root, before, protected_checkpoint(reservation))
            });
            if let ReservationLifecycle::Released { disposition } = reservation.lifecycle() {
                let unheld = if live_before.is_some() {
                    unheld_commits(reservation, &commits, replaced)
                } else {
                    Vec::new()
                };
                changes.end(id, &commits, &EndedWork::from(disposition), &unheld);
            } else {
                changes.follow_head(root, id, &commits, tip);
                if let Some(replaced) = replaced.filter(|replaced| *replaced != tip) {
                    changes.keep_commit(id, &commits, replaced);
                }
            }
            if needs_head(reservation.lifecycle()) && !commits.recorded.contains(tip) {
                repairs.push((id, name(id, tip), tip));
            }
        }
        for (id, commits) in held {
            // A partial set does not know how unloaded settled work ended.
            if !after.is_unloaded_settled(id) {
                changes.end(id, &commits, &EndedWork::Kept, &[]);
            }
        }
        changes.place_available_commits(root)?;
        repairs.retain(|(_, reference, _)| {
            changes.placed.iter().all(|(placed, _)| placed != reference)
        });
        let tips = repairs
            .iter()
            .map(|(_, _, tip)| (*tip).clone())
            .collect::<Vec<_>>();
        let availability = commit_availability(root, &tips)?;
        for ((id, reference, tip), status) in repairs.into_iter().zip(availability) {
            // Git must accept every new tip before the append.
            if matches!(status, CommitAvailability::ObjectUnknown)
                && before
                    .reservation(id)
                    .is_ok_and(|old| phase_boundary::recorded_claim_tip(old) == tip)
            {
                warn_missing_head(format!(
                    "Reservation {id} cannot retain its recorded HEAD {tip} because the commit is missing. If the holder's worktree and branch are both gone, the holder's owner can run `cargo-berth resolve {id} --retire-orphan --why <why>`."
                ));
                continue;
            }
            changes.placed.push((reference, tip.clone()));
        }
        changes.write(root)
    }

    /// Keep the commits that `operation` takes from a reservation, before the append of one record.
    ///
    /// `reservations` is the state before `operation`. If the append fails, the refs stay and the
    /// next full pass judges them.
    pub(crate) fn prepare_operation(
        root: &Path,
        operation: &JournalOperation,
        reservations: &RetainedReservationSet,
    ) -> Result<Self, LedgerError> {
        let (id, release) = match operation {
            JournalOperation::Release {
                reservation_id,
                release,
            } => (*reservation_id, Some(release)),
            JournalOperation::IntegrateAbsentHolder { reservation_id, .. } => {
                (*reservation_id, None)
            },
            JournalOperation::Resnapshot {
                reservation_id,
                snapshot: ReservationSnapshot::Outstanding { protected_tip, .. },
            } => {
                let mut changes = ReferenceChanges::default();
                if let Ok(before) = reservations.reservation(*reservation_id)
                    && let Some(replaced) =
                        replaced_checkpoint(root, before, Some(protected_tip.as_ref()))
                {
                    let held = held_commits(root)?
                        .remove(reservation_id)
                        .unwrap_or_default();
                    changes.keep_commit(*reservation_id, &held, replaced);
                }
                return changes.write(root);
            },
            _ => return Ok(Self::default()),
        };
        let Ok(reservation) = reservations.reservation(id) else {
            return Ok(Self::default());
        };
        let disposition = release.map(|release| release.replay_disposition(reservation.source()));
        let work = disposition
            .as_ref()
            .map_or(EndedWork::Kept, EndedWork::from);
        let mut held = held_commits(root)?.remove(&id).unwrap_or_default();
        if let EndedWork::KeptOnBranch(tip) = &work {
            // The release writes `kept-work/<id>` next, so no ref can stay below that name.
            held.release_ref = KeptReleaseRef::Holds((*tip).clone());
        }
        let mut changes = ReferenceChanges::default();
        let unheld = unheld_commits(reservation, &held, None);
        changes.end(id, &held, &work, &unheld);
        changes.write(root)
    }

    /// Delete the refs after the append of one record.
    pub(crate) fn finish_operation(self, root: &Path) {
        self.delete(root, DeletionRetry::Reconciliation);
    }

    /// A failed deletion leaves the commit safe until the next reconciliation.
    pub(crate) fn finish(self, root: &Path) -> RetentionMaintenance {
        self.delete(root, DeletionRetry::ReportedReconciliation)
    }

    fn delete(self, root: &Path, retry: DeletionRetry) -> RetentionMaintenance {
        if self.stale.is_empty() {
            return RetentionMaintenance::Completed;
        }
        let deletes = self
            .stale
            .iter()
            .map(|reference| (reference.as_str(), ReferenceEdit::Delete))
            .collect::<Vec<_>>();
        if let Err(error) = edit_heads(root, &deletes) {
            if matches!(retry, DeletionRetry::ReportedReconciliation)
                && let GitError::LockRefused(lock) = error
            {
                return RetentionMaintenance::defer_deletion(self.stale, lock);
            }
            report_failed_deletion(root, &self.stale, error, retry);
        }
        RetentionMaintenance::Completed
    }
}
