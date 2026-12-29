//! Durable harness-session identity mappings beside the shared journal.

mod compaction_fold;
mod earlier_claim_reader;
mod rebind;
mod reservation_command;

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::fs;
use std::fs::File;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::OnceLock;
use std::time::Duration;

pub(crate) use compaction_fold::SessionCompactionFold;
use earlier_claim_reader::EarlierClaimReader;
pub(crate) use earlier_claim_reader::EarlierClaimsNotRead;
use earlier_claim_reader::EarlierClaimsRead;
pub(crate) use rebind::PhaseDelegation;
pub(crate) use rebind::RebindReceipt;
pub(crate) use reservation_command::command_directory;
pub(crate) use reservation_command::select_owned_reservation;
use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;
use uuid::Uuid;

use crate::ids::CoordinationRunId;
use crate::ids::ReservationId;
use crate::ids::WorktreeId;
use crate::ledger;
use crate::ledger::AnswerSubject;
use crate::ledger::CLAUDE_CODE_SESSION_ENVIRONMENT;
use crate::ledger::ClaimSource;
use crate::ledger::FileLock;
use crate::ledger::FileOperationError;
use crate::ledger::HARNESS_SESSION_ENVIRONMENT;
use crate::ledger::JournalError;
use crate::ledger::JournalEvent;
use crate::ledger::JournalOperation;
use crate::ledger::LedgerError;
use crate::ledger::SessionJournalAppend;
use crate::ledger::SessionJournalPosition;
use crate::ledger::SessionJournalTailRead;
use crate::ledger::WidenCause;
use crate::ledger::publication;
use crate::output::EngineAnswerOccasion;
use crate::reservation::MergeExtent;
use crate::reservation::ReservationFacts;
use crate::reservation::ReservationRunStatus;

static CURRENT_PROCESS_HARNESS_SESSION: OnceLock<HookHarnessSessionSelection> = OnceLock::new();

/// Get the unit part of a session name.
pub(crate) fn unit_part(name: &str) -> &str {
    const TIMESTAMP_SUFFIX: &[u8] = b".0000-00-00.00:00:00";

    if let Some((unit, suffix)) =
        name.split_at_checked(name.len().saturating_sub(TIMESTAMP_SUFFIX.len()))
        && !unit.is_empty()
        && suffix
            .bytes()
            .zip(TIMESTAMP_SUFFIX)
            .all(|(actual, &expected)| {
                if expected == b'0' {
                    actual.is_ascii_digit()
                } else {
                    actual == expected
                }
            })
    {
        return unit;
    }

    match name.rsplit_once(".phase-") {
        Some((unit, label)) if !unit.is_empty() && !label.is_empty() => unit,
        _ => name,
    }
}

/// Whether a unit part is a plain session ID, which names no unit.
pub(crate) fn is_plain_session_id(unit: &str) -> bool { Uuid::parse_str(unit).is_ok() }

#[cfg(test)]
mod name_tests {
    use super::is_plain_session_id;
    use super::unit_part;

    #[test]
    fn reads_the_unit_part_of_a_session_name() {
        for (name, unit) in [
            ("director.2026-12-14.12:13:07", "director"),
            ("équipe.dev.2026-12-14.12:13:07", "équipe.dev"),
            ("director.phase-one", "director"),
            ("director.phase-one.phase-two", "director.phase-one"),
            ("director", "director"),
            (
                "director.2026-12-14.12:1x:07",
                "director.2026-12-14.12:1x:07",
            ),
            (
                "director.2026-12-14T12:13:07",
                "director.2026-12-14T12:13:07",
            ),
            ("équipe.2026-12-14.12:13:7", "équipe.2026-12-14.12:13:7"),
        ] {
            assert_eq!(unit_part(name), unit, "{name}");
        }
    }

    #[test]
    fn a_plain_session_id_names_no_unit() {
        for (name, plain) in [
            ("9ee6e5e4-3643-40d6-a006-ad72b92068ab", true),
            ("9ee6e5e4-3643-40d6-a006-ad72b92068ab.phase-1", true),
            ("director", false),
            ("director.2026-12-14.12:13:07", false),
        ] {
            assert_eq!(is_plain_session_id(unit_part(name)), plain, "{name}");
        }
    }
}

#[cfg(test)]
thread_local! {
    static TEST_HARNESS_SESSION: std::cell::RefCell<Option<HarnessSessionIdentity>> = const {
        std::cell::RefCell::new(None)
    };
}

#[cfg(test)]
pub(crate) fn with_test_harness_session<Output>(
    harness_session_id: Option<HarnessSessionId>,
    action: impl FnOnce() -> Output,
) -> Output {
    struct RestoreSession(Option<HarnessSessionIdentity>);

    impl Drop for RestoreSession {
        fn drop(&mut self) { TEST_HARNESS_SESSION.replace(self.0.take()); }
    }

    let identity =
        harness_session_id.map_or(HarnessSessionIdentity::Unavailable, |harness_session_id| {
            HarnessSessionIdentity::Available {
                harness_session_id,
                source: HarnessSessionSource::CargoBerthEnvironment,
            }
        });
    let _restore = RestoreSession(TEST_HARNESS_SESSION.replace(Some(identity)));
    action()
}

/// One harness session identifier supplied to a single command invocation.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(try_from = "String", into = "String")]
pub(crate) struct HarnessSessionId(String);

impl HarnessSessionId {
    /// Maximum number of characters accepted from a private hook boundary.
    pub(crate) const MAXIMUM_CHARACTERS: usize = 256;

    pub(crate) fn as_str(&self) -> &str { &self.0 }

    /// The harness session this process runs under.
    ///
    /// A hook boundary's selection wins: a harness hook's payload, or a managed git hook's
    /// `HARNESS_SESSION_ENVIRONMENT` alone. Otherwise `HARNESS_SESSION_ENVIRONMENT` names the
    /// session, and only when it is unset does `CLAUDE_CODE_SESSION_ENVIRONMENT` name it:
    /// Claude Code sets that variable to the same session id its hook payloads carry as
    /// `session_id`, so a `cargo-berth` command a Claude Code session runs directly maps
    /// under the key its edit hooks look up. A set but unusable
    /// `HARNESS_SESSION_ENVIRONMENT` yields no session rather than the Claude Code one.
    fn from_current_process() -> HarnessSessionIdentity {
        #[cfg(test)]
        if let Some(identity) = TEST_HARNESS_SESSION.with_borrow(Clone::clone) {
            return identity;
        }
        match CURRENT_PROCESS_HARNESS_SESSION.get() {
            Some(HookHarnessSessionSelection::Session {
                harness_session_id,
                source,
            }) => HarnessSessionIdentity::Available {
                harness_session_id: harness_session_id.clone(),
                source:             *source,
            },
            Some(HookHarnessSessionSelection::NoSession) => HarnessSessionIdentity::Unavailable,
            None => std::env::var_os(HARNESS_SESSION_ENVIRONMENT)
                .map(|value| (value, HarnessSessionSource::CargoBerthEnvironment))
                .or_else(|| {
                    std::env::var_os(CLAUDE_CODE_SESSION_ENVIRONMENT)
                        .map(|value| (value, HarnessSessionSource::ClaudeCode))
                })
                .and_then(|(value, source)| {
                    Self::from_environment_value(value).map(|harness_session_id| {
                        HarnessSessionIdentity::Available {
                            harness_session_id,
                            source,
                        }
                    })
                })
                .unwrap_or(HarnessSessionIdentity::Unavailable),
        }
    }

    /// The Claude Code session that runs this process, also when the command has another name.
    fn from_claude_code_environment() -> Option<Self> {
        std::env::var_os(CLAUDE_CODE_SESSION_ENVIRONMENT).and_then(Self::from_environment_value)
    }

    /// Parse one environment variable's value, which must be UTF-8 and a usable id.
    fn from_environment_value(value: OsString) -> Option<Self> {
        value
            .into_string()
            .ok()
            .and_then(|value| value.parse().ok())
    }
}

/// Who named the harness session this process runs under.
///
/// It decides whether a command printed for the session to run next must name the session
/// itself. Claude Code runs every Bash command of a session with
/// `CLAUDE_CODE_SESSION_ENVIRONMENT` set to that session's id, so such a command already
/// binds it. `HARNESS_SESSION_ENVIRONMENT` is set by whoever ran this process, and a plain
/// shell does not carry it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HarnessSessionSource {
    /// Claude Code named it: a hook payload's `session_id`, since `cargo-berth hook` speaks
    /// only Claude Code's hook protocol, or `CLAUDE_CODE_SESSION_ENVIRONMENT`.
    ClaudeCode,
    /// `HARNESS_SESSION_ENVIRONMENT` named it, for a command or a managed git hook.
    CargoBerthEnvironment,
}

/// The harness session identity a private hook boundary established for this process.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum HookHarnessSessionSelection {
    /// The boundary parsed one valid harness session identifier.
    Session {
        /// The session this process runs under.
        harness_session_id: HarnessSessionId,
        /// Who named it to the boundary.
        source:             HarnessSessionSource,
    },
    /// The boundary supplied no usable identifier, so this process has no session at all.
    NoSession,
}

impl HookHarnessSessionSelection {
    /// The selection for a process git started from one of its managed hooks.
    ///
    /// Git hands a hook the environment of whichever process ran git, and Claude Code sets
    /// `CLAUDE_CODE_SESSION_ENVIRONMENT` in every command a session runs. A session that
    /// holds a reservation in a lane worktree and runs `git merge --ff-only` from the trunk
    /// checkout would otherwise have the `reference-transaction` gate validate that landing
    /// as the session's own command in the wrong worktree and refuse it; post-commit drift
    /// would likewise widen the session's reservation for a commit the session only ran git
    /// for. So a managed git hook reads `HARNESS_SESSION_ENVIRONMENT` alone, which a caller
    /// sets on purpose, and an unset or unusable value selects no session.
    pub(crate) fn for_managed_git_hook() -> Self {
        std::env::var_os(HARNESS_SESSION_ENVIRONMENT)
            .and_then(HarnessSessionId::from_environment_value)
            .map_or(Self::NoSession, |harness_session_id| Self::Session {
                harness_session_id,
                source: HarnessSessionSource::CargoBerthEnvironment,
            })
    }
}

/// Establish the harness session identity a private hook boundary selected.
///
/// A harness hook selects from its payload; a managed git hook selects
/// [`HookHarnessSessionSelection::for_managed_git_hook`]. `NoSession` is a decision, not an
/// absence: it stops `HARNESS_SESSION_ENVIRONMENT` and `CLAUDE_CODE_SESSION_ENVIRONMENT`
/// being consulted, so a hook without a session identity of its own cannot adopt the
/// session identity of whichever process launched it. The first selection in a process
/// wins, and a hook process makes exactly one before any reservation lookup.
pub(crate) fn select_current_process_harness_session(selection: HookHarnessSessionSelection) {
    std::mem::drop(CURRENT_PROCESS_HARNESS_SESSION.set(selection));
}

/// The harness session this process runs under and who named it, or that it has none.
///
/// A hook boundary's selection wins; otherwise `HARNESS_SESSION_ENVIRONMENT` is consulted,
/// then `CLAUDE_CODE_SESSION_ENVIRONMENT` when the first is unset. A managed git hook's
/// selection never reads `CLAUDE_CODE_SESSION_ENVIRONMENT`.
pub(crate) fn current_process_harness_session() -> HarnessSessionIdentity {
    HarnessSessionId::from_current_process()
}

impl FromStr for HarnessSessionId {
    type Err = InvalidHarnessSessionId;

    fn from_str(value: &str) -> Result<Self, Self::Err> { value.to_owned().try_into() }
}

impl TryFrom<String> for HarnessSessionId {
    type Error = InvalidHarnessSessionId;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        validate_harness_identifier(&value).map(|()| Self(value))
    }
}

impl From<HarnessSessionId> for String {
    fn from(session_id: HarnessSessionId) -> Self { session_id.0 }
}

/// Accept one identifier a harness hook payload supplied.
///
/// It must hold 1 to [`HarnessSessionId::MAXIMUM_CHARACTERS`] characters and no control
/// character. A payload's `session_id` and a subagent's `agent_id` arrive through the same
/// boundary and are both kept in files under the ledger, so both are held to this one bound.
pub(crate) fn validate_harness_identifier(value: &str) -> Result<(), InvalidHarnessSessionId> {
    let character_count = value.chars().try_fold(0, |character_count, character| {
        if character_count == HarnessSessionId::MAXIMUM_CHARACTERS || character.is_control() {
            Err(InvalidHarnessSessionId)
        } else {
            Ok(character_count + 1)
        }
    })?;
    if character_count > 0 {
        Ok(())
    } else {
        Err(InvalidHarnessSessionId)
    }
}

/// Whether the current invocation runs under a harness session usable for durable lookup.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum HarnessSessionIdentity {
    /// The current invocation supplied a valid harness session id.
    Available {
        /// The session this process runs under.
        harness_session_id: HarnessSessionId,
        /// Who named it.
        source:             HarnessSessionSource,
    },
    /// The current invocation supplied no usable harness session id.
    Unavailable,
}

/// The active coordination identity assigned to one harness session.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct SessionReservationIdentity {
    /// The coordination run recorded on the claim.
    coordination_run_id: CoordinationRunId,
    /// The reservation selected for later edit and drift attribution.
    reservation_id:      ReservationId,
}

impl SessionReservationIdentity {
    /// Build the identity assigned by one successful claim.
    pub(crate) const fn new(
        coordination_run_id: CoordinationRunId,
        reservation_id: ReservationId,
    ) -> Self {
        Self {
            coordination_run_id,
            reservation_id,
        }
    }

    /// Return the coordination run recorded by the successful claim.
    pub(crate) const fn coordination_run_id(self) -> CoordinationRunId { self.coordination_run_id }

    /// Return the reservation selected by this harness session.
    pub(crate) const fn reservation_id(self) -> ReservationId { self.reservation_id }
}

/// The result of consulting the disposable session identity mapping.
#[derive(Clone, Copy)]
pub(crate) enum SessionIdentityLookup {
    /// The current harness session has one mapped run and reservation.
    Mapped(SessionReservationIdentity),
    /// No readable mapping answers the current harness session.
    Unavailable,
}

/// The atomic session mapping publication used by a prepared ledger decision.
#[derive(Eq, PartialEq)]
pub(crate) enum SessionMappingVersion {
    /// No mapping file has been published.
    Absent,
    /// Every publication replaces this inode, even when no journal event is appended.
    Published { device: u64, inode: u64 },
}

/// The file that maps each harness session to the reservations it selected and claimed.
pub(crate) fn identity_mapping_path(ledger_directory: &Path) -> PathBuf {
    ledger_directory.join(SessionIdentityStore::FILE_NAME)
}

impl SessionMappingVersion {
    /// Observe publication identity without decoding the session index under the lock.
    pub(crate) fn read(ledger_directory: &Path) -> Result<Self, LedgerError> {
        let path = identity_mapping_path(ledger_directory);
        match fs::metadata(&path) {
            Ok(metadata) => Ok(Self::Published {
                device: metadata.dev(),
                inode:  metadata.ino(),
            }),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Self::Absent),
            Err(error) => Err(LedgerError::io(
                "inspect the session identity mapping",
                &path,
                error,
            )),
        }
    }
}

/// The current harness session's mapping state for locked first-touch selection.
#[derive(Clone, Copy)]
pub(crate) enum FirstTouchSessionReservationMapping {
    /// The current harness session maps to one run and reservation.
    Mapped(SessionReservationIdentity),
    /// A valid harness session id has no readable reservation mapping.
    AvailableSessionWithoutMapping,
    /// The current invocation supplied no usable harness session id.
    HarnessSessionUnavailable,
}

/// Whether the current command's harness-session identity was published.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum SessionIdentityMappingPublication {
    /// The mapping reflects the reservation, including when no harness session required an entry.
    Published,
    /// The command leaves the reservation unmapped for this harness session.
    /// This includes sibling coverage and plan shrink holds.
    LeftUnmapped,
    /// An explicit selection affected this command but could not become session state.
    ExplicitSelectionAppliesOnlyToCurrentInvocation {
        /// Why a later command cannot reuse the explicit selection.
        reason: ExplicitSelectionPersistenceReason,
    },
    /// The reservation is durable, but its disposable mapping update failed.
    Unavailable {
        /// The mapping publication failure.
        #[schemars(length(min = 1))]
        diagnostic: String,
    },
}

/// Why an explicit reservation selection cannot become reusable harness-session state.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ExplicitSelectionPersistenceReason {
    /// The command supplied no usable harness session identifier.
    HarnessSessionUnavailable,
}

/// The result of removing only the mapping selected by this process's harness session.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CurrentSessionMappingRemoval {
    /// The current harness session's mapping was removed.
    Removed,
    /// The current harness session was valid but had no stored mapping.
    AlreadyAbsent,
    /// The process supplied no usable harness session identifier.
    CurrentSessionUnavailable,
}

impl SessionIdentityMappingPublication {
    /// Retain an unavailable result across a transaction with several appends.
    pub(crate) fn merge(self, next: Self) -> Self {
        match (self, next) {
            (unavailable @ Self::Unavailable { .. }, _)
            | (_, unavailable @ Self::Unavailable { .. }) => unavailable,
            (Self::Published | Self::LeftUnmapped, next) => next,
            (
                current_invocation @ Self::ExplicitSelectionAppliesOnlyToCurrentInvocation {
                    ..
                },
                _,
            ) => current_invocation,
        }
    }

    /// Report whether an explicit selection can persist for a later invocation.
    pub(crate) fn for_explicit_reservation_selection(self) -> Self {
        match (self, HarnessSessionId::from_current_process()) {
            (unavailable @ Self::Unavailable { .. }, _) => unavailable,
            (publication, HarnessSessionIdentity::Available { .. }) => publication,
            (_, HarnessSessionIdentity::Unavailable) => {
                Self::ExplicitSelectionAppliesOnlyToCurrentInvocation {
                    reason: ExplicitSelectionPersistenceReason::HarnessSessionUnavailable,
                }
            },
        }
    }
}

/// The complete disposable mapping published atomically under the ledger.
#[derive(Default, Deserialize, Serialize)]
struct SessionIdentityStore {
    identities:         BTreeMap<HarnessSessionId, SessionReservationIdentity>,
    /// Active reservations claimed by each resolved session.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    owned_reservations: BTreeMap<HarnessSessionId, BTreeMap<ReservationId, CoordinationRunId>>,
    /// Active reservations that each Claude Code session claimed under another session name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    renamed_claims:     BTreeMap<HarnessSessionId, BTreeMap<ReservationId, CoordinationRunId>>,
    /// Whether `renamed_claims` also holds the claims of an older index.
    #[serde(default)]
    earlier_claims:     EarlierClaims,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    journal_position:   Option<SessionJournalPosition>,
}

/// How much of the journal gave its claim records to the renamed claims of the index.
///
/// A program that did not know `SessionIdentityStore::renamed_claims` read the first records of
/// an older index.
#[derive(Clone, Copy, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum EarlierClaims {
    /// The claims of the older program can be missing.
    #[default]
    Unread,
    /// A reader stopped here, and the next reader continues.
    ReadTo(SessionJournalPosition),
    /// Every claim record of the journal was read.
    Read,
}

#[derive(Serialize)]
struct SessionEntries<'entries> {
    identities:         &'entries BTreeMap<HarnessSessionId, SessionReservationIdentity>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    owned_reservations:
        &'entries BTreeMap<HarnessSessionId, BTreeMap<ReservationId, CoordinationRunId>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    renamed_claims:
        &'entries BTreeMap<HarnessSessionId, BTreeMap<ReservationId, CoordinationRunId>>,
    earlier_claims:     EarlierClaims,
}

enum SessionReplay {
    Complete,
    PreserveLegacy(BTreeSet<HarnessSessionId>),
    ExplicitSelections,
}

/// The claims of a session or its unit under another session name.
enum OtherNameClaims {
    /// The index does not hold the claims from before the update yet.
    NotRead(EarlierClaimsNotRead),
    Read(BTreeMap<ReservationId, CoordinationRunId>),
}

impl SessionIdentityStore {
    /// The reservations that other keys of the same unit claimed, for example the key of one
    /// phase, and those that this session claimed under any other name.
    fn owned_under_other_names(
        &self,
        session: &HarnessSessionId,
        earlier_claims_read: EarlierClaimsRead,
    ) -> OtherNameClaims {
        if let EarlierClaimsRead::Incomplete(not_read) = earlier_claims_read {
            return OtherNameClaims::NotRead(not_read);
        }
        let unit = unit_part(session.as_str());
        let claims = self
            .owned_reservations
            .iter()
            .filter(|(key, _)| *key != session)
            .chain(&self.renamed_claims)
            .filter(|(key, _)| unit_part(key.as_str()) == unit)
            .flat_map(|(_, owned)| owned)
            .map(|(id, run)| (*id, *run))
            .collect();
        OtherNameClaims::Read(claims)
    }

    /// Whether an absent claim proves that the session has none.
    ///
    /// An index without a journal position cannot save the progress of a read. It keeps its old
    /// answers until the next publication gives it a position.
    const fn holds_earlier_claims(&self) -> bool {
        matches!(self.earlier_claims, EarlierClaims::Read) || self.journal_position.is_none()
    }

    /// Direct commands retain their selection rules. Replay cannot assume a direct command.
    fn apply_command(&mut self, mut change: SessionMappingChange) {
        if let SessionMappingChange::Select {
            origin, session, ..
        } = &mut change
            && (matches!(origin, SelectionOrigin::Widen)
                || (matches!(origin, SelectionOrigin::Drift)
                    && !self.identities.contains_key(session)))
            && matches!(
                EngineAnswerOccasion::current(),
                EngineAnswerOccasion::DirectInvocation
            )
        {
            *origin = SelectionOrigin::Selection;
        }
        self.apply(change);
    }

    /// Apply one journal consequence to the selections and the owned reservations.
    fn apply(&mut self, change: SessionMappingChange) {
        match change {
            SessionMappingChange::Unchanged | SessionMappingChange::LeaveUnmapped => {},
            SessionMappingChange::Select {
                session,
                identity,
                origin,
            } => {
                if matches!(origin, SelectionOrigin::Drift)
                    && self.identities.contains_key(&session)
                {
                    return;
                }
                if matches!(origin, SelectionOrigin::Widen | SelectionOrigin::Drift)
                    && !self.identities.get(&session).is_some_and(|current| {
                        current.coordination_run_id == identity.coordination_run_id
                    })
                    && !self.owned_reservations.get(&session).is_some_and(|owned| {
                        owned.get(&identity.reservation_id) == Some(&identity.coordination_run_id)
                    })
                {
                    return;
                }
                self.record_ownership(&session, identity, &origin);
                self.identities.insert(session, identity);
            },
            SessionMappingChange::Retire(retired) => {
                for claims in [&mut self.owned_reservations, &mut self.renamed_claims] {
                    claims.retain(|_, owned| {
                        owned.retain(|id, _| !retired.contains(id));
                        !owned.is_empty()
                    });
                }
                self.identities
                    .retain(|_, identity| !retired.contains(&identity.reservation_id));
            },
            SessionMappingChange::Clear(session) => {
                self.identities.remove(&session);
            },
        }
    }

    fn record_ownership(
        &mut self,
        session: &HarnessSessionId,
        identity: SessionReservationIdentity,
        origin: &SelectionOrigin,
    ) {
        let SelectionOrigin::Claim {
            claude_code_session,
        } = origin
        else {
            return;
        };
        self.owned_reservations
            .entry(session.clone())
            .or_default()
            .insert(identity.reservation_id, identity.coordination_run_id);
        if let Some(claimant) = claude_code_session
            && claimant != session
        {
            self.renamed_claims
                .entry(claimant.clone())
                .or_default()
                .insert(identity.reservation_id, identity.coordination_run_id);
        }
    }
}

/// A session identity file could not be encoded or published.
#[derive(Debug)]
pub(crate) enum SessionIdentityStoreError {
    File(FileOperationError),
    /// The current session no longer selects the reservation proven by the check.
    SelectionChanged {
        mapping:     PathBuf,
        reservation: ReservationId,
    },
}

/// A harness session id was empty, too long, or contained a control character.
#[derive(Debug)]
pub(crate) struct InvalidHarnessSessionId;

/// Read another session key for the mismatch message when the index is readable.
pub(crate) fn other_session_selecting(
    ledger_directory: &Path,
    reservation_id: ReservationId,
    issuing_session: &HarnessSessionId,
) -> Option<HarnessSessionId> {
    let store = SessionIdentityStore::read_current(ledger_directory).ok()?;
    store.identities.into_iter().find_map(|(key, identity)| {
        (&key != issuing_session && identity.reservation_id == reservation_id).then_some(key)
    })
}

/// Read candidate session labels while the caller holds the selection's ledger lock.
/// A missing index contains no mappings; unreadable or invalid indexes remain an error.
pub(crate) fn phase_reservation_sessions(
    ledger_directory: &Path,
    coordination_run_id: CoordinationRunId,
) -> Result<BTreeMap<ReservationId, Vec<HarnessSessionId>>, SessionIdentityStoreError> {
    let store = SessionIdentityStore::read_current(ledger_directory)?;
    let mut sessions: BTreeMap<ReservationId, Vec<HarnessSessionId>> = BTreeMap::new();
    for (session, identity) in store.identities {
        if identity.coordination_run_id() == coordination_run_id {
            sessions
                .entry(identity.reservation_id())
                .or_default()
                .push(session);
        }
    }
    Ok(sessions)
}

/// Whether the session store proves that one claim's session moved to another claim.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ClaimHandoff {
    /// The session that claimed `from` now selects `to`, and no session selects `from`.
    Proved,
    /// The store gives no such proof.
    Unproved,
}

/// Read whether the session that claimed `from` now selects `to`, and no session selects `from`.
///
/// A claim with no recorded owner gives no proof. A missing index contains no mappings; an
/// unreadable or invalid index remains an error.
pub(crate) fn claim_handoff(
    ledger_directory: &Path,
    from: ReservationId,
    to: ReservationId,
) -> Result<ClaimHandoff, SessionIdentityStoreError> {
    let store = SessionIdentityStore::read_current(ledger_directory)?;
    let selects = |session: &HarnessSessionId, reservation_id: ReservationId| {
        store
            .identities
            .get(session)
            .is_some_and(|identity| identity.reservation_id == reservation_id)
    };
    let from_selected = store
        .identities
        .values()
        .any(|identity| identity.reservation_id == from);
    let owner_selects_to = store
        .owned_reservations
        .iter()
        .any(|(session, owned)| owned.contains_key(&from) && selects(session, to));
    Ok(if !from_selected && owner_selects_to {
        ClaimHandoff::Proved
    } else {
        ClaimHandoff::Unproved
    })
}

/// Evidence that the current session claimed exactly one active reservation here.
pub(crate) enum LocalSessionClaim {
    Unique(SessionReservationIdentity),
    Unproved,
    /// The index does not hold every claim yet, so an absent claim proves nothing.
    NotRead(EarlierClaimsNotRead),
}

/// The session index entries for selection across worktrees.
pub(crate) struct SessionClaims {
    selected:          SessionIdentityLookup,
    owned:             BTreeMap<ReservationId, CoordinationRunId>,
    other_name_claims: OtherNameClaims,
}

impl SessionClaims {
    pub(crate) fn read(ledger_directory: &Path) -> Result<Self, SessionIdentityStoreError> {
        let HarnessSessionIdentity::Available {
            harness_session_id, ..
        } = HarnessSessionId::from_current_process()
        else {
            return Ok(Self {
                selected:          SessionIdentityLookup::Unavailable,
                owned:             BTreeMap::new(),
                other_name_claims: OtherNameClaims::Read(BTreeMap::new()),
            });
        };
        let (mut store, earlier_claims_read) =
            SessionIdentityStore::read_with_earlier_claims(ledger_directory)?;
        Ok(Self {
            other_name_claims: store
                .owned_under_other_names(&harness_session_id, earlier_claims_read),
            selected:          store.identities.remove(&harness_session_id).map_or(
                SessionIdentityLookup::Unavailable,
                SessionIdentityLookup::Mapped,
            ),
            owned:             store
                .owned_reservations
                .remove(&harness_session_id)
                .unwrap_or_default(),
        })
    }

    /// Find the one active claim of this session in `worktree_id`.
    ///
    /// A claim of the exact session key comes first. Without one, a claim of another key of the
    /// same unit counts, and so does a claim that this session made under any other name. Two
    /// claims in `owned`, or two in `other_name_claims`, give [`LocalSessionClaim::Unproved`].
    /// While the index does not hold the earlier claims, only a claim of the exact session key
    /// gives an answer. Their read can be unfinished, or an error can stop it.
    pub(crate) fn local_session_claim(
        &self,
        selected: SessionReservationIdentity,
        worktree_id: WorktreeId,
        reservations: &ReservationFacts,
    ) -> LocalSessionClaim {
        if !matches!(self.selected, SessionIdentityLookup::Mapped(current) if current == selected) {
            return LocalSessionClaim::Unproved;
        }
        let local_claim = |owned: &BTreeMap<ReservationId, CoordinationRunId>| {
            let mut local = reservations.iter().filter(|reservation| {
                owned.get(&reservation.id()).is_some_and(|run| {
                    reservation.is_active_for_coordination_run_and_worktree(*run, worktree_id)
                })
            });
            match (local.next(), local.next()) {
                (Some(claim), None) => Some(LocalSessionClaim::Unique(
                    SessionReservationIdentity::new(claim.actor().run, claim.id()),
                )),
                (Some(_), Some(_)) => Some(LocalSessionClaim::Unproved),
                (None, _) => None,
            }
        };
        local_claim(&self.owned).unwrap_or_else(|| match &self.other_name_claims {
            OtherNameClaims::NotRead(not_read) => LocalSessionClaim::NotRead(not_read.clone()),
            OtherNameClaims::Read(claims) => {
                local_claim(claims).unwrap_or(LocalSessionClaim::Unproved)
            },
        })
    }
}

/// Resolve the current process's harness session from the mapping beside the journal.
pub(crate) fn resolve(ledger_directory: &Path) -> SessionIdentityLookup {
    match resolve_first_touch_mapping(ledger_directory) {
        FirstTouchSessionReservationMapping::Mapped(session_reservation_identity) => {
            SessionIdentityLookup::Mapped(session_reservation_identity)
        },
        FirstTouchSessionReservationMapping::AvailableSessionWithoutMapping
        | FirstTouchSessionReservationMapping::HarnessSessionUnavailable => {
            SessionIdentityLookup::Unavailable
        },
    }
}

/// Resolve whether locked first-touch selection has a session and reservation mapping.
pub(crate) fn resolve_first_touch_mapping(
    ledger_directory: &Path,
) -> FirstTouchSessionReservationMapping {
    if let Some(identity) = reservation_command::selected_identity(ledger_directory) {
        return FirstTouchSessionReservationMapping::Mapped(identity);
    }
    published_first_touch_mapping(ledger_directory)
}

/// Check whether command routing selected an identity that the session has yet to publish.
pub(crate) fn command_selection_needs_publication(ledger_directory: &Path) -> bool {
    let Some(selected) = reservation_command::selected_identity(ledger_directory) else {
        return false;
    };
    let HarnessSessionIdentity::Available {
        harness_session_id, ..
    } = HarnessSessionId::from_current_process()
    else {
        return true;
    };
    let mapping_path = ledger_directory.join(SessionIdentityStore::FILE_NAME);
    !SessionIdentityStore::read_saved(&mapping_path).is_ok_and(|store| {
        store.identities.get(&harness_session_id) == Some(&selected)
            && store
                .journal_position
                .is_some_and(|position| position.is_current(ledger_directory))
    })
}

/// Require the saved index and its journal updates to select the same reservation.
pub(crate) fn saved_mapping_names(
    ledger_directory: &Path,
    identity: SessionReservationIdentity,
) -> bool {
    let HarnessSessionIdentity::Available {
        harness_session_id, ..
    } = HarnessSessionId::from_current_process()
    else {
        return false;
    };
    let path = identity_mapping_path(ledger_directory);
    SessionIdentityStore::read_saved(&path).is_ok_and(|mut store| {
        store.identities.get(&harness_session_id) == Some(&identity)
            && store.apply_tail(ledger_directory).is_some()
            && store.identities.get(&harness_session_id) == Some(&identity)
    })
}

fn published_first_touch_mapping(ledger_directory: &Path) -> FirstTouchSessionReservationMapping {
    let HarnessSessionIdentity::Available {
        harness_session_id, ..
    } = HarnessSessionId::from_current_process()
    else {
        return FirstTouchSessionReservationMapping::HarnessSessionUnavailable;
    };
    SessionIdentityStore::read_current(ledger_directory)
        .ok()
        .and_then(|store| store.identities.get(&harness_session_id).copied())
        .map_or(
            FirstTouchSessionReservationMapping::AvailableSessionWithoutMapping,
            FirstTouchSessionReservationMapping::Mapped,
        )
}

/// Republish the existing selection.
///
/// The index keeps its bytes when it holds the selection, because a quiet note of a Bash hook
/// compares them. Else the index also gets the journal records that it does not hold yet.
pub(crate) fn republish_current_selection(
    ledger_directory: &Path,
    identity: SessionReservationIdentity,
) -> SessionIdentityMappingPublication {
    let HarnessSessionIdentity::Available {
        harness_session_id, ..
    } = HarnessSessionId::from_current_process()
    else {
        return SessionIdentityMappingPublication::LeftUnmapped;
    };
    let publication = (|| {
        let publication = SessionIndexPublication::lock(ledger_directory)?;
        let mapping_path = ledger_directory.join(SessionIdentityStore::FILE_NAME);
        let bytes = fs::read(&mapping_path)
            .map_err(|error| SessionIdentityStoreError::read(&mapping_path, error))?;
        let saved: SessionIdentityStore = serde_json::from_slice(&bytes)
            .map_err(|error| SessionIdentityStoreError::decode(&mapping_path, error))?;
        if saved.identities.get(&harness_session_id) == Some(&identity) {
            return publication.replace(&mapping_path, &bytes);
        }
        let current = SessionIdentityStore::read_current(ledger_directory)?;
        if current.identities.get(&harness_session_id) != Some(&identity) {
            return Err(SessionIdentityStoreError::SelectionChanged {
                mapping:     mapping_path,
                reservation: identity.reservation_id,
            });
        }
        let bytes = serde_json::to_vec(&current)
            .map_err(|error| SessionIdentityStoreError::encode(ledger_directory, error))?;
        publication.replace(&mapping_path, &bytes)
    })();
    publication.into()
}

/// Mapping bytes computed during generation- and session-version-bound preparation.
pub(crate) enum PreparedSessionMappingPublication {
    Unchanged,
    LeftUnmapped,
    Ready {
        bytes:    Vec<u8>,
        position: Option<SessionJournalPosition>,
    },
    Unavailable {
        diagnostic: String,
    },
}

/// One journal fact's effect on the disposable harness-session index.
enum SessionMappingChange {
    Unchanged,
    LeaveUnmapped,
    Select {
        session:  HarnessSessionId,
        identity: SessionReservationIdentity,
        origin:   SelectionOrigin,
    },
    Retire(Vec<ReservationId>),
    Clear(HarnessSessionId),
}

/// The journal operation that selected a reservation for a session.
enum SelectionOrigin {
    /// The session claimed the reservation, so the session owns it.
    Claim {
        /// The Claude Code session that ran the claim, also when the claim has another name.
        claude_code_session: Option<HarnessSessionId>,
    },
    Widen,
    Drift,
    /// The session selected a reservation. Its owner stays the same.
    Selection,
}

impl SessionMappingChange {
    fn select(
        session: Option<&HarnessSessionId>,
        run: CoordinationRunId,
        reservation_id: ReservationId,
        origin: SelectionOrigin,
    ) -> Self {
        session.map_or(Self::Unchanged, |session| Self::Select {
            session: session.clone(),
            identity: SessionReservationIdentity::new(run, reservation_id),
            origin,
        })
    }

    fn for_event(event: &JournalEvent) -> Self {
        Self::for_operation(
            &event.operation,
            event.actor.run,
            event.harness_session(),
            || event.claude_code_session(),
        )
    }

    fn for_operation(
        operation: &JournalOperation,
        run: CoordinationRunId,
        session: Option<&HarnessSessionId>,
        claude_code_session: impl FnOnce() -> Option<HarnessSessionId>,
    ) -> Self {
        match operation {
            JournalOperation::SelectSessionReservation {
                session_id,
                reservation_id,
            }
            | JournalOperation::Answer {
                subject:
                    AnswerSubject::Bound {
                        reservation_id,
                        selected_session: Some(session_id),
                    },
                ..
            } => Self::select(
                Some(session_id),
                run,
                *reservation_id,
                SelectionOrigin::Selection,
            ),
            JournalOperation::ClearSessionSelection { session_id } => {
                Self::Clear(session_id.clone())
            },
            JournalOperation::RebindSessionReservation { receipt } => Self::select(
                Some(receipt.session()),
                run,
                receipt.target(),
                SelectionOrigin::Selection,
            ),
            JournalOperation::Claim {
                source: ClaimSource::Enrolled | ClaimSource::Cover { .. },
                ..
            } => Self::Unchanged,
            JournalOperation::Claim {
                source: ClaimSource::PlanShrink,
                ..
            } => match session {
                Some(_) => Self::LeaveUnmapped,
                None => Self::Unchanged,
            },
            JournalOperation::Claim { reservation_id, .. } => Self::select(
                session,
                run,
                *reservation_id,
                SelectionOrigin::Claim {
                    claude_code_session: claude_code_session(),
                },
            ),
            JournalOperation::Widen {
                reservation_id,
                cause: WidenCause::Drift,
                ..
            } => Self::select(session, run, *reservation_id, SelectionOrigin::Drift),
            JournalOperation::Widen { reservation_id, .. } => {
                Self::select(session, run, *reservation_id, SelectionOrigin::Widen)
            },
            JournalOperation::Checkpoint { reservation_id, .. }
            | JournalOperation::Release { reservation_id, .. }
            | JournalOperation::IntegrateAbsentHolder { reservation_id, .. }
            | JournalOperation::MergeExtentObserved {
                reservation_id,
                extent: MergeExtent::Empty { .. },
                run_status: ReservationRunStatus::Ended,
            } => Self::Retire(vec![*reservation_id]),
            JournalOperation::HolderMergeExtentObserved {
                extent: MergeExtent::Empty { .. },
                reservations,
            } => {
                let ended = reservations
                    .as_slice()
                    .iter()
                    .filter(|observed| observed.run_status == ReservationRunStatus::Ended)
                    .map(|observed| observed.reservation_id)
                    .collect::<Vec<_>>();
                if ended.is_empty() {
                    Self::Unchanged
                } else {
                    Self::Retire(ended)
                }
            },
            _ => Self::Unchanged,
        }
    }
    const fn publication_without_write(&self) -> Option<PreparedSessionMappingPublication> {
        match self {
            Self::Unchanged => Some(PreparedSessionMappingPublication::Unchanged),
            Self::LeaveUnmapped => Some(PreparedSessionMappingPublication::LeftUnmapped),
            Self::Select { .. } | Self::Retire(_) | Self::Clear(_) => None,
        }
    }
}

impl PreparedSessionMappingPublication {
    fn recover_index(ledger_directory: &Path) -> Result<Self, SessionIdentityStoreError> {
        Self::read_store(ledger_directory).map(|store| Self::encode(ledger_directory, &store))
    }

    /// Fold a complete append's consequences without publishing before its journal facts.
    pub(crate) fn prepare(ledger_directory: &Path, events: &[JournalEvent]) -> Self {
        let mut store = None;
        let mut without_write = Self::Unchanged;
        for change in events.iter().map(SessionMappingChange::for_event) {
            match change.publication_without_write() {
                Some(publication @ Self::LeftUnmapped) => without_write = publication,
                Some(_) => {},
                None => match store.get_or_insert_with(|| Self::read_store(ledger_directory)) {
                    Ok(store) => store.apply_command(change),
                    Err(error) => {
                        return Self::Unavailable {
                            diagnostic: error.to_string(),
                        };
                    },
                },
            }
        }
        match store {
            Some(Ok(store)) => Self::encode(ledger_directory, &store),
            _ => without_write,
        }
    }

    fn read_store(
        ledger_directory: &Path,
    ) -> Result<SessionIdentityStore, SessionIdentityStoreError> {
        SessionIdentityStore::read_for_update(
            ledger_directory,
            &ledger_directory.join(SessionIdentityStore::FILE_NAME),
        )
    }

    fn encode(ledger_directory: &Path, store: &SessionIdentityStore) -> Self {
        let entries = SessionEntries {
            identities:         &store.identities,
            owned_reservations: &store.owned_reservations,
            renamed_claims:     &store.renamed_claims,
            earlier_claims:     store.earlier_claims,
        };
        serde_json::to_vec(&entries).map_or_else(
            |error| Self::Unavailable {
                diagnostic: SessionIdentityStoreError::encode(ledger_directory, error).to_string(),
            },
            |bytes| Self::Ready {
                bytes,
                position: store.journal_position,
            },
        )
    }

    /// Stamp the prepared entries with the position of the durable append.
    pub(crate) fn publish_after_append(
        mut self,
        ledger_directory: &Path,
        append: SessionJournalAppend,
    ) -> SessionIdentityMappingPublication {
        if let Self::Ready { position, .. } = &mut self
            && let SessionJournalAppend::Written(append) = append
        {
            if !position.is_some_and(|position| append.continues(position)) {
                return match Self::recover_index(ledger_directory) {
                    Ok(recovered) => recovered.publish(ledger_directory),
                    Err(error) => Err(error).into(),
                };
            }
            *position = Some(append.position());
        }
        self.publish(ledger_directory)
    }

    /// Publish the recovered index at its replayed position.
    pub(crate) fn publish(self, ledger_directory: &Path) -> SessionIdentityMappingPublication {
        match self {
            Self::Unchanged => SessionIdentityMappingPublication::Published,
            Self::LeftUnmapped => SessionIdentityMappingPublication::LeftUnmapped,
            Self::Ready {
                mut bytes,
                position,
            } => {
                let result = (|| {
                    if let Some(position) = position {
                        bytes.truncate(bytes.len() - 1);
                        bytes.extend_from_slice(b",\"journal_position\":");
                        serde_json::to_writer(&mut bytes, &position).map_err(|error| {
                            SessionIdentityStoreError::encode(ledger_directory, error)
                        })?;
                        bytes.push(b'}');
                    }
                    SessionIdentityStore::publish_bytes(
                        &bytes,
                        ledger_directory,
                        &ledger_directory.join(SessionIdentityStore::FILE_NAME),
                    )
                })();
                result.into()
            },
            Self::Unavailable { diagnostic } => {
                SessionIdentityMappingPublication::Unavailable { diagnostic }
            },
        }
    }
}

/// A removal prepared from the journal and its session index.
pub(crate) enum PreparedCurrentSessionRemoval {
    UnavailableSession,
    AlreadyAbsent(PreparedSessionMappingPublication),
    Removal {
        run:         CoordinationRunId,
        operation:   Box<JournalOperation>,
        publication: PreparedSessionMappingPublication,
    },
}

impl PreparedCurrentSessionRemoval {
    pub(crate) fn prepare(ledger_directory: &Path) -> Result<Self, SessionIdentityStoreError> {
        let HarnessSessionIdentity::Available {
            harness_session_id, ..
        } = HarnessSessionId::from_current_process()
        else {
            return Ok(Self::UnavailableSession);
        };
        let mut store = PreparedSessionMappingPublication::read_store(ledger_directory)?;
        let Some(identity) = store.identities.remove(&harness_session_id) else {
            return Ok(Self::AlreadyAbsent(
                PreparedSessionMappingPublication::encode(ledger_directory, &store),
            ));
        };
        Ok(Self::Removal {
            run:         identity.coordination_run_id(),
            operation:   Box::new(JournalOperation::ClearSessionSelection {
                session_id: harness_session_id,
            }),
            publication: PreparedSessionMappingPublication::encode(ledger_directory, &store),
        })
    }
}

impl PreparedSessionMappingPublication {
    /// Prepare each append's cumulative effect, preserving prerequisite order without reading
    /// or encoding the index after acquisition. Unchanged operations publish no index.
    pub(crate) fn prepare_sequence(
        ledger_directory: &Path,
        run: CoordinationRunId,
        operations: &[JournalOperation],
    ) -> Vec<Self> {
        let mut store = None;
        let identity = HarnessSessionId::from_current_process();
        let session = match &identity {
            HarnessSessionIdentity::Available {
                harness_session_id, ..
            } => Some(harness_session_id),
            HarnessSessionIdentity::Unavailable => None,
        };
        operations
            .iter()
            .map(|operation| {
                let change = SessionMappingChange::for_operation(
                    operation,
                    run,
                    session,
                    HarnessSessionId::from_claude_code_environment,
                );
                if let Some(publication) = change.publication_without_write() {
                    return publication;
                }
                let store = store.get_or_insert_with(|| Self::read_store(ledger_directory));
                match store {
                    Ok(store) => {
                        store.apply_command(change);
                        Self::encode(ledger_directory, store)
                    },
                    Err(error) => Self::Unavailable {
                        diagnostic: error.to_string(),
                    },
                }
            })
            .collect()
    }
}

/// The index publication for an existing or changed selection.
pub(crate) enum PreparedSessionSelection {
    Current(PreparedSessionMappingPublication),
    Change {
        operation:   Box<JournalOperation>,
        publication: PreparedSessionMappingPublication,
    },
}

impl PreparedSessionSelection {
    /// Read the effective selection while the caller holds the ledger lock.
    pub(crate) fn prepare(
        ledger_directory: &Path,
        coordination_run_id: CoordinationRunId,
        reservation_id: ReservationId,
    ) -> Self {
        let HarnessSessionIdentity::Available {
            harness_session_id, ..
        } = HarnessSessionId::from_current_process()
        else {
            return Self::Current(PreparedSessionMappingPublication::Unchanged);
        };
        let mut store = match PreparedSessionMappingPublication::read_store(ledger_directory) {
            Ok(store) => store,
            Err(error) => {
                return Self::Current(PreparedSessionMappingPublication::Unavailable {
                    diagnostic: error.to_string(),
                });
            },
        };
        let identity = SessionReservationIdentity::new(coordination_run_id, reservation_id);
        if store.identities.get(&harness_session_id) == Some(&identity) {
            return Self::Current(PreparedSessionMappingPublication::encode(
                ledger_directory,
                &store,
            ));
        }
        store
            .identities
            .insert(harness_session_id.clone(), identity);
        Self::Change {
            operation:   Box::new(JournalOperation::SelectSessionReservation {
                session_id: harness_session_id,
                reservation_id,
            }),
            publication: PreparedSessionMappingPublication::encode(ledger_directory, &store),
        }
    }
}

impl SessionIdentityStore {
    const FILE_NAME: &'static str = "session-identities.json";
    /// A reader saves the index when it had to read this many journal bytes after the saved
    /// position. Each save ends the quiet notes of the Bash hook, so a small tail stays unsaved.
    const UNSAVED_TAIL_LIMIT_BYTES: u64 = 64 * 1_024;

    fn read_for_update(directory: &Path, path: &Path) -> Result<Self, SessionIdentityStoreError> {
        let (mut store, replay) = match fs::read(path) {
            Ok(bytes) => match serde_json::from_slice::<Self>(&bytes) {
                Ok(store) => {
                    let replay = if store.journal_position.is_some() {
                        SessionReplay::Complete
                    } else {
                        SessionReplay::ExplicitSelections
                    };
                    (store, replay)
                },
                Err(_) => return Self::recover_bad_entries(directory, &bytes),
            },
            Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::IsADirectory) => {
                (Self::default(), SessionReplay::Complete)
            },
            Err(error) => return Err(SessionIdentityStoreError::read(path, error)),
        };
        store.advance(directory, replay)?;
        Ok(store)
    }

    fn advance(
        &mut self,
        directory: &Path,
        mut replay: SessionReplay,
    ) -> Result<(), SessionIdentityStoreError> {
        // `ExplicitSelections` applies no claim record.
        if self.journal_position.is_none() && !matches!(replay, SessionReplay::ExplicitSelections) {
            self.earlier_claims = EarlierClaims::Read;
        }
        self.journal_position = Some(
            ledger::read_session_journal(directory, self.journal_position, |event| {
                let change = SessionMappingChange::for_event(&event);
                let selection = match &event.operation {
                    JournalOperation::SelectSessionReservation { session_id, .. }
                    | JournalOperation::ClearSessionSelection { session_id }
                    | JournalOperation::Answer {
                        subject:
                            AnswerSubject::Bound {
                                selected_session: Some(session_id),
                                ..
                            },
                        ..
                    } => Some(session_id),
                    JournalOperation::RebindSessionReservation { receipt } => {
                        Some(receipt.session())
                    },
                    _ => None,
                };
                match &mut replay {
                    SessionReplay::Complete => self.apply(change),
                    SessionReplay::ExplicitSelections if selection.is_some() => self.apply(change),
                    SessionReplay::ExplicitSelections => {},
                    SessionReplay::PreserveLegacy(sessions) => {
                        if let Some(session) = selection {
                            sessions.remove(session);
                        }
                        match change {
                            SessionMappingChange::Select {
                                session,
                                identity,
                                origin,
                            } if sessions.contains(&session) => {
                                self.record_ownership(&session, identity, &origin);
                            },
                            change => self.apply(change),
                        }
                    },
                }
            })
            .map_err(|error| match error {
                JournalError::Io(error) => SessionIdentityStoreError::File(error),
                error => SessionIdentityStoreError::File(FileOperationError::new(
                    "read the journal for the session identity mapping",
                    &directory.join(ledger::JOURNAL_FILE_NAME),
                    std::io::Error::other(error),
                )),
            })?,
        );
        Ok(())
    }

    fn recover_bad_entries(
        directory: &Path,
        bytes: &[u8],
    ) -> Result<Self, SessionIdentityStoreError> {
        let mut salvaged = Self::salvage(bytes);
        if salvaged.journal_position.is_some() {
            // The valid cached entries may include a selection made before journalling.
            // Recover missing entries first. Apply only newer records to the saved entries.
            let mut rebuilt = Self::default();
            rebuilt.advance(directory, SessionReplay::Complete)?;
            rebuilt.identities.extend(salvaged.identities);
            for (session, reservations) in salvaged.owned_reservations {
                rebuilt
                    .owned_reservations
                    .entry(session)
                    .or_default()
                    .extend(reservations);
            }
            rebuilt.journal_position = salvaged.journal_position;
            rebuilt.advance(directory, SessionReplay::Complete)?;
            return Ok(rebuilt);
        }
        let preserved = salvaged.identities.keys().cloned().collect();
        salvaged.advance(directory, SessionReplay::PreserveLegacy(preserved))?;
        Ok(salvaged)
    }

    fn salvage(bytes: &[u8]) -> Self {
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(bytes) else {
            return Self::default();
        };
        let identities = value["identities"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(session, identity)| {
                Some((
                    session.parse().ok()?,
                    serde_json::from_value(identity.clone()).ok()?,
                ))
            })
            .collect::<BTreeMap<_, _>>();
        let owned_reservations = value["owned_reservations"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(session, owned)| {
                let entries = owned
                    .as_object()?
                    .iter()
                    .filter_map(|(id, run)| {
                        Some((id.parse().ok()?, serde_json::from_value(run.clone()).ok()?))
                    })
                    .collect::<BTreeMap<_, _>>();
                (!entries.is_empty()).then_some((session.parse().ok()?, entries))
            })
            .collect();
        let journal_position = value
            .get("journal_position")
            .and_then(|position| serde_json::from_value(position.clone()).ok());
        Self {
            identities,
            owned_reservations,
            renamed_claims: BTreeMap::new(),
            earlier_claims: EarlierClaims::Unread,
            journal_position,
        }
    }

    /// Read the saved index, then apply the journal records that it does not hold yet.
    ///
    /// A command that ends after its append and before its publication leaves the index behind.
    /// An index that names no prefix of the journal stays as it is: a read never replays the
    /// complete journal, and the next publication rebuilds the index.
    fn read_current(ledger_directory: &Path) -> Result<Self, SessionIdentityStoreError> {
        let mut store = Self::read_saved(&identity_mapping_path(ledger_directory))?;
        if store.catch_up(ledger_directory) >= Self::UNSAVED_TAIL_LIMIT_BYTES {
            Self::save_caught_up(ledger_directory);
        }
        Ok(store)
    }

    /// Read the index, and first read the claims from before an update when it does not hold them.
    ///
    /// Only one process reads them. Another process does not wait, and it gets the index without
    /// them. An error of the read stays in `EarlierClaimsRead`, because the command can have no
    /// need for the claims. See `Self::holds_earlier_claims`.
    fn read_with_earlier_claims(
        ledger_directory: &Path,
    ) -> Result<(Self, EarlierClaimsRead), SessionIdentityStoreError> {
        let store = Self::read_current(ledger_directory)?;
        if store.holds_earlier_claims() {
            return Ok((store, EarlierClaimsRead::Complete));
        }
        let lock = SessionIndexPublication::take_free_lock(
            "take the lock for the read of the earlier claims",
            &ledger_directory.join(EarlierClaimReader::LOCK_FILE_NAME),
        );
        let _lock = match lock {
            Ok(FileLock::Locked(lock)) => lock,
            Ok(FileLock::Busy) => {
                let not_read = EarlierClaimsNotRead::Unfinished;
                return Ok((store, EarlierClaimsRead::Incomplete(not_read)));
            },
            Err(error) => {
                let not_read = EarlierClaimsNotRead::blocked(&error);
                return Ok((store, EarlierClaimsRead::Incomplete(not_read)));
            },
        };
        // Another process can have saved the claims before this lock.
        let mut store = Self::read_current(ledger_directory)?;
        let earlier_claims_read =
            EarlierClaimReader::new(&store).read(&mut store, ledger_directory);
        Ok((store, earlier_claims_read))
    }

    /// Record the claimant of each claim whose session still owns the reservation.
    fn add_earlier_claims(&mut self, claims: &[SessionMappingChange], progress: EarlierClaims) {
        for claim in claims {
            if let SessionMappingChange::Select {
                session,
                identity,
                origin,
            } = claim
                && self
                    .owned_reservations
                    .get(session)
                    .is_some_and(|owned| owned.contains_key(&identity.reservation_id))
            {
                self.record_ownership(session, *identity, origin);
            }
        }
        self.earlier_claims = progress;
    }

    /// Apply the journal records after the saved position, and return their size in bytes.
    fn catch_up(&mut self, ledger_directory: &Path) -> u64 {
        self.apply_tail(ledger_directory).unwrap_or_default()
    }

    /// Distinguish an empty tail from a failed read or an invalid position.
    fn apply_tail(&mut self, ledger_directory: &Path) -> Option<u64> {
        let saved = self.journal_position?;
        let mut changes = Vec::new();
        let read = ledger::read_session_journal_after(ledger_directory, saved, |event| {
            changes.push(SessionMappingChange::for_event(&event));
        });
        // The ledger read of the same command reports a damaged journal.
        let Ok(SessionJournalTailRead::ReadTo(current)) = read else {
            return None;
        };
        for change in changes {
            self.apply(change);
        }
        self.journal_position = Some(current);
        Some(current.bytes_after(saved))
    }

    /// Move the saved index to the end of the journal, so later readers have less to read.
    ///
    /// This does not wait for another writer. After a failure, the next reader tries again.
    fn save_caught_up(ledger_directory: &Path) {
        let Ok(SessionIndexLockAttempt::Acquired(publication)) =
            SessionIndexPublication::try_lock(ledger_directory)
        else {
            return;
        };
        let mapping_path = identity_mapping_path(ledger_directory);
        // Another process can have replaced the index before this lock.
        let Ok(mut store) = Self::read_saved(&mapping_path) else {
            return;
        };
        if store.catch_up(ledger_directory) >= Self::UNSAVED_TAIL_LIMIT_BYTES
            && let Ok(bytes) = serde_json::to_vec(&store)
        {
            let _ = publication.replace(&mapping_path, &bytes);
        }
    }

    fn read_saved(path: &Path) -> Result<Self, SessionIdentityStoreError> {
        match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|error| SessionIdentityStoreError::decode(path, error)),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(SessionIdentityStoreError::read(path, error)),
        }
    }

    fn publish_bytes(
        bytes: &[u8],
        ledger_directory: &Path,
        mapping_path: &Path,
    ) -> Result<(), SessionIdentityStoreError> {
        SessionIndexPublication::lock(ledger_directory)?.replace(mapping_path, bytes)
    }
}

/// Serializes index replacement without taking the ledger mutation lock.
struct SessionIndexPublication<'directory> {
    directory: &'directory Path,
    _lock:     File,
}

/// The result of an attempt to take the lock of the session index without a wait.
enum SessionIndexLockAttempt<'directory> {
    Acquired(SessionIndexPublication<'directory>),
    /// Another writer holds the lock.
    Busy,
}

impl<'directory> SessionIndexPublication<'directory> {
    const LOCK_FILE_NAME: &'static str = "session-identities.lock";

    fn lock(directory: &'directory Path) -> Result<Self, SessionIdentityStoreError> {
        let lock_path = directory.join(Self::LOCK_FILE_NAME);
        let lock = Self::open_lock(&lock_path).map_err(SessionIdentityStoreError::at(
            "open the session identity mapping lock",
            &lock_path,
        ))?;
        lock.lock().map_err(SessionIdentityStoreError::at(
            "lock the session identity mapping",
            &lock_path,
        ))?;
        Ok(Self {
            directory,
            _lock: lock,
        })
    }

    /// Take the lock only if no other writer holds it.
    fn try_lock(
        directory: &'directory Path,
    ) -> Result<SessionIndexLockAttempt<'directory>, SessionIdentityStoreError> {
        let lock = Self::take_free_lock(
            "take the session identity mapping lock",
            &directory.join(Self::LOCK_FILE_NAME),
        )?;
        Ok(match lock {
            FileLock::Locked(lock) => SessionIndexLockAttempt::Acquired(Self {
                directory,
                _lock: lock,
            }),
            FileLock::Busy => SessionIndexLockAttempt::Busy,
        })
    }

    /// Open `lock_path`, and lock it without a wait.
    fn take_free_lock(
        operation: &'static str,
        lock_path: &Path,
    ) -> Result<FileLock, SessionIdentityStoreError> {
        Self::open_lock(lock_path)
            .and_then(|lock| ledger::lock_file_within(lock, Duration::ZERO))
            .map_err(SessionIdentityStoreError::at(operation, lock_path))
    }

    fn open_lock(lock_path: &Path) -> std::io::Result<File> {
        File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(lock_path)
    }

    fn replace(self, mapping_path: &Path, bytes: &[u8]) -> Result<(), SessionIdentityStoreError> {
        let publication_id = Uuid::now_v7();
        let temporary_path = self.directory.join(format!(
            "{}.{publication_id}.tmp",
            SessionIdentityStore::FILE_NAME
        ));
        publication::replace(self.directory, mapping_path, &temporary_path, bytes)
            .map_err(SessionIdentityStoreError::File)
    }
}

impl From<Result<(), SessionIdentityStoreError>> for SessionIdentityMappingPublication {
    fn from(publication: Result<(), SessionIdentityStoreError>) -> Self {
        publication.map_or_else(
            |error| Self::Unavailable {
                diagnostic: error.to_string(),
            },
            |()| Self::Published,
        )
    }
}

impl SessionIdentityStoreError {
    fn at<'path>(
        operation: &'static str,
        path: &'path Path,
    ) -> impl FnOnce(std::io::Error) -> Self + 'path {
        move |error| Self::File(FileOperationError::new(operation, path, error))
    }

    fn read(path: &Path, source: std::io::Error) -> Self {
        Self::File(FileOperationError::new(
            "read the session identity mapping",
            path,
            source,
        ))
    }

    fn decode(path: &Path, source: serde_json::Error) -> Self {
        Self::File(FileOperationError::new(
            "decode the session identity mapping",
            path,
            std::io::Error::other(source),
        ))
    }

    fn encode(directory: &Path, source: serde_json::Error) -> Self {
        Self::File(FileOperationError::new(
            "encode the session identity mapping",
            &identity_mapping_path(directory),
            std::io::Error::other(source),
        ))
    }
}

impl Display for SessionIdentityStoreError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::File(error) => Display::fmt(error, formatter),
            Self::SelectionChanged {
                mapping,
                reservation,
            } => write!(
                formatter,
                "the harness session in {} no longer selects reservation {reservation}",
                mapping.display()
            ),
        }
    }
}

impl std::error::Error for SessionIdentityStoreError {}

impl Display for InvalidHarnessSessionId {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str(
            "a harness session id must be non-empty, bounded, and contain no control characters",
        )
    }
}

impl std::error::Error for InvalidHarnessSessionId {}

#[cfg(test)]
mod mapping_error_tests {
    use super::SessionIdentityStore;
    use super::SessionIdentityStoreError;
    use super::SessionIndexLockAttempt;
    use super::SessionIndexPublication;
    use super::identity_mapping_path;
    use crate::ids::ReservationId;

    #[test]
    fn changed_selection_names_the_mapping_and_reservation() {
        let reservation = ReservationId::new();
        let error = SessionIdentityStoreError::SelectionChanged {
            mapping: "/ledger/session-identities.json".into(),
            reservation,
        };
        assert_eq!(
            error.to_string(),
            format!(
                "the harness session in /ledger/session-identities.json no longer selects reservation {reservation}"
            )
        );
    }

    /// A second open file of the same process does not share the lock of the first.
    #[test]
    fn a_held_session_index_lock_is_busy_for_the_same_process()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let held = SessionIndexPublication::lock(directory.path())?;
        assert!(matches!(
            SessionIndexPublication::try_lock(directory.path())?,
            SessionIndexLockAttempt::Busy
        ));
        drop(held);
        assert!(matches!(
            SessionIndexPublication::try_lock(directory.path())?,
            SessionIndexLockAttempt::Acquired(_)
        ));
        Ok(())
    }

    #[test]
    fn lock_and_journal_failures_name_the_file() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let directory = root.path().join("absent");
        let lock_path = directory.join(SessionIndexPublication::LOCK_FILE_NAME);
        let cause = std::fs::read(&lock_path)
            .err()
            .ok_or("expected absent lock")?;
        let open = SessionIndexPublication::lock(&directory)
            .err()
            .ok_or("expected lock failure")?;
        assert_eq!(
            open.to_string(),
            format!(
                "Cannot open the session identity mapping lock at {}: {cause}",
                lock_path.display()
            )
        );
        let lock = SessionIdentityStoreError::at("lock the session identity mapping", &lock_path)(
            std::io::Error::other("busy"),
        );
        assert_eq!(
            lock.to_string(),
            format!(
                "Cannot lock the session identity mapping at {}: busy",
                lock_path.display()
            )
        );
        let journal = directory.join(crate::ledger::JOURNAL_FILE_NAME);
        let read =
            SessionIdentityStore::read_for_update(&directory, &identity_mapping_path(&directory))
                .err()
                .ok_or("expected journal failure")?;
        assert_eq!(
            read.to_string(),
            format!("Cannot open the journal at {}: {cause}", journal.display())
        );
        Ok(())
    }

    #[test]
    fn mapping_failures_name_the_operation_and_file() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let path = identity_mapping_path(root.path());
        let file = path.display();
        let read = SessionIdentityStoreError::read(&path, std::io::Error::other("offline"));
        assert_eq!(
            read.to_string(),
            format!("Cannot read the session identity mapping at {file}: offline")
        );
        let malformed = b"{";
        std::fs::write(&path, malformed)?;
        let cause = serde_json::from_slice::<SessionIdentityStore>(malformed)
            .err()
            .ok_or("expected malformed mapping")?;
        let decode = SessionIdentityStore::read_saved(&path)
            .err()
            .ok_or("expected malformed mapping")?;
        assert_eq!(
            decode.to_string(),
            format!("Cannot decode the session identity mapping at {file}: {cause}")
        );
        let encode = SessionIdentityStoreError::encode(
            root.path(),
            serde_json::Error::io(std::io::Error::other("full")),
        );
        assert_eq!(
            encode.to_string(),
            format!("Cannot encode the session identity mapping at {file}: full")
        );
        Ok(())
    }
}

#[cfg(test)]
mod unsaved_tail_tests {
    use std::error::Error;
    use std::fs;

    use super::SessionIdentityStore;
    use super::earlier_claim_reader::CLAIM_RECORD;
    use super::identity_mapping_path;
    use crate::ledger;

    #[test]
    fn a_reader_saves_the_index_from_the_unsaved_tail_limit() -> Result<(), Box<dyn Error>> {
        let limit_bytes = SessionIdentityStore::UNSAVED_TAIL_LIMIT_BYTES;

        for tail_bytes in [limit_bytes - 1, limit_bytes] {
            let directory = tempfile::tempdir()?;
            let directory = directory.path();
            let journal = directory.join(ledger::JOURNAL_FILE_NAME);
            fs::write(&journal, "")?;
            let position = ledger::read_session_journal(directory, None, |_| {})?;
            let behind =
                serde_json::json!({"identities": {}, "journal_position": position}).to_string();
            let index = identity_mapping_path(directory);
            fs::write(&index, &behind)?;
            // Spaces between the record and its newline give the tail its exact size.
            let width = usize::try_from(tail_bytes - 1)?;
            fs::write(&journal, format!("{CLAIM_RECORD:<width$}\n"))?;

            SessionIdentityStore::read_current(directory)?;

            let is_unchanged = fs::read_to_string(&index)? == behind;
            assert_eq!(is_unchanged, tail_bytes < limit_bytes, "{tail_bytes}");
        }
        Ok(())
    }
}
