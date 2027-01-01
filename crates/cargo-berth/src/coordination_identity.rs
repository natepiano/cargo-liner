//! Coordination-identity validation and executable recovery instructions.

use std::error::Error;
use std::ffi::OsString;
use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::iter::once;
use std::path::Path;
use std::path::PathBuf;

use schemars::JsonSchema;
use serde::Deserialize;
use serde::Deserializer;
use serde::Serialize;
use serde::Serializer;

use crate::answer::OrderingReplacement;
use crate::constants::COMMIT_ID_CHARACTERS;
use crate::constants::MAXIMUM_NAMED_COMMITS;
use crate::constants::MAXIMUM_NAMED_COVERED_FILES;
use crate::constants::MAXIMUM_NAMED_UNCLAIMED_FILES;
use crate::git::CommitListExtent;
use crate::git::HEAD_COMMIT_LIMIT;
use crate::git::HeadCommitRecord;
use crate::git::SkippedMergeReason;
use crate::git::UnrecordedCommits;
use crate::ids::CoordinationRunId;
use crate::ids::GitObjectId;
use crate::ids::ReservationId;
use crate::ids::ReservationScopePath;
use crate::ids::WorkPlanPhase;
use crate::ids::WorktreeId;
use crate::ledger::CanonicalWorktreeRoot;
use crate::ledger::EditAuthorization;
use crate::ledger::ResolvedEditAuthorization;
use crate::ledger::WorktreeContext;
use crate::reservation::Reservation;
use crate::reservation::ReservationFacts;
use crate::reservation::WorktreeOccupancy;
use crate::session;
use crate::session::EarlierClaimsNotRead;
use crate::session::HarnessSessionId;
use crate::session::HarnessSessionIdentity;
use crate::session::LocalSessionClaim;
use crate::session::SessionReservationIdentity;

/// Whether a caller presented the coordination identity a claim was recorded under.
///
/// The same-worktree occupancy refusal is a rule between two *presented* coordination runs.
/// An identity this process created for itself, because nothing identified the caller, is not
/// a coordination run and never refuses anyone.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CoordinationIdentityProvenance {
    /// An argument, environment value, or honored marker identified the claimant.
    Presented,
    /// Nothing identified the claimant, so this process issued an identity to stand in for it.
    NotPresented,
}

/// A coordination run whose identity the caller presented, and the acting side of occupancy.
///
/// The occupancy rule holds between two coordination runs that *both* presented an identity.
/// The holder's half is read from the record it was claimed under, as
/// [`CoordinationIdentityProvenance`]. The acting half has no record to read from, so it is
/// carried in the type instead: the field is private and the only two constructors each name
/// the one place a caller can present a run --- the `--run` argument
/// ([`Self::from_run_argument`]) and `CARGO_BERTH_RUN`
/// ([`Self::from_edit_authorization`], which yields `Some` for
/// [`EditAuthorization::Environment`] and nothing else).
///
/// That is the whole point of the type. A run read off a holder record, off a session
/// mapping, off a worktree marker, or issued by this process for an unidentified caller is a
/// bare [`CoordinationRunId`], and no bare id converts. So a fourth site that wants to ask the
/// occupancy question cannot ask it one-sidedly: it has to obtain the acting side through a
/// constructor that states where the identity came from, and the three that exist today ---
/// `ClaimRunValidation::validate`, `DriftRunValidation::authorize_scope_acquisition`, and
/// `check::validate_edit_worktree_occupancy` --- each do exactly that. Before this type the
/// guard was a variant match repeated at each site with a comment asking the next author to
/// repeat it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PresentedCoordinationRun(CoordinationRunId);

impl PresentedCoordinationRun {
    /// Accept the run named by the `--run` argument.
    ///
    /// Reached from one place, the claim argument conversion in [`crate::cli`]. A `--run` on
    /// the command line is a caller presenting an identity in the most literal sense the
    /// engine has.
    pub(crate) const fn from_run_argument(coordination_run_id: CoordinationRunId) -> Self {
        Self(coordination_run_id)
    }

    /// Accept the run named by `CARGO_BERTH_RUN`, and refuse every other authorization source.
    ///
    /// A session mapping and a worktree marker each require an active reservation of their own
    /// run in this worktree, which this same rule stops a second run from ever acquiring, and
    /// an unidentified caller presented nothing at all --- refusing it would refuse the
    /// engine's own markerless post-commit work. All three answer `None`, and a caller that
    /// gets `None` has its answer: there is no occupancy question to ask.
    pub(crate) const fn from_edit_authorization(
        edit_authorization: EditAuthorization,
    ) -> Option<Self> {
        match edit_authorization {
            EditAuthorization::Environment {
                coordination_run_id,
                ..
            } => Some(Self(coordination_run_id)),
            EditAuthorization::Session { .. }
            | EditAuthorization::Marker { .. }
            | EditAuthorization::SoleActivePhase { .. }
            | EditAuthorization::Unidentified => None,
        }
    }

    /// Return the run itself, for recording it and for comparing it against a holder's.
    ///
    /// Reading is unguarded on purpose: the invariant is about where a presented run comes
    /// from, not about what may be done with one once a constructor has admitted it.
    pub(crate) const fn coordination_run_id(self) -> CoordinationRunId { self.0 }
}

/// A complete process argument vector that always contains an executable.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RecoveryCommandLine {
    arguments:   Vec<OsString>,
    reservation: Option<ReservationId>,
}

impl RecoveryCommandLine {
    pub(crate) fn current_process() -> Self {
        let mut process_arguments = std::env::args_os();
        let mut arguments = vec![Self::process_executable(&mut process_arguments)];
        arguments.extend(process_arguments);
        Self::with_arguments(arguments)
    }

    pub(crate) fn scope_command<'path>(
        process_arguments: impl Iterator<Item = OsString>,
        verb: &str,
        options: Vec<OsString>,
        paths: impl IntoIterator<Item = &'path PathBuf>,
    ) -> Self {
        let mut arguments = vec![Self::process_executable(process_arguments), verb.into()];
        arguments.extend(options);
        for path in paths {
            if path.as_os_str().as_encoded_bytes().starts_with(b"-") {
                let mut argument = OsString::from("--path=");
                argument.push(path);
                arguments.push(argument);
            } else {
                arguments.extend([OsString::from("--path"), path.as_os_str().to_owned()]);
            }
        }
        Self::with_arguments(arguments)
    }

    const fn with_arguments(arguments: Vec<OsString>) -> Self {
        Self {
            arguments,
            reservation: None,
        }
    }

    /// Record the reservation that the parsed command names.
    pub(crate) const fn with_reservation(mut self, reservation: Option<ReservationId>) -> Self {
        self.reservation = reservation;
        self
    }

    fn process_executable(mut process_arguments: impl Iterator<Item = OsString>) -> OsString {
        process_arguments
            .next()
            .unwrap_or_else(|| OsString::from("cargo-berth"))
    }

    /// `ClaimArguments` encodes values that start with a dash as --flag=value.
    pub(crate) fn claim_with_replacement(&self, replacement: OrderingReplacement) -> String {
        let mut command = self.clone();
        match replacement {
            OrderingReplacement::Replace => command.arguments.push("--replace".into()),
            OrderingReplacement::Keep => {
                command.arguments.retain(|argument| argument != "--replace");
            },
        }
        command
            .render()
            .unwrap_or_else(|| "cargo-berth claim --help".to_owned())
    }

    pub(crate) fn render(&self) -> Option<String> {
        self.runnable_arguments().ok().map(|argv| argv.render())
    }

    fn runnable_arguments(
        &self,
    ) -> Result<RunnableRecoveryCommandLine, RecoveryCommandContainsNonTextArgument> {
        let arguments = self
            .arguments
            .iter()
            .map(|argument| {
                argument
                    .to_str()
                    .map(str::to_owned)
                    .ok_or(RecoveryCommandContainsNonTextArgument)
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(RunnableRecoveryCommandLine(arguments))
    }
}

impl TryFrom<Vec<OsString>> for RecoveryCommandLine {
    type Error = EmptyRecoveryCommandLine;

    fn try_from(arguments: Vec<OsString>) -> Result<Self, Self::Error> {
        if arguments.is_empty() {
            Err(EmptyRecoveryCommandLine)
        } else {
            Ok(Self::with_arguments(arguments))
        }
    }
}

/// A complete recovery argv whose arguments are executable from the JSON contract.
#[derive(Clone, Debug, Eq, JsonSchema, PartialEq)]
#[schemars(rename = "runnable_recovery_argv")]
#[schemars(transparent)]
pub(crate) struct RunnableRecoveryCommandLine(#[schemars(length(min = 1))] Vec<String>);

impl RunnableRecoveryCommandLine {
    const BOARD_ARGUMENTS: [&str; 3] = ["cargo-berth", "board", "--json"];
    const CLEAR_SESSION_ARGUMENTS: [&str; 4] =
        ["cargo-berth", "identity", "clear-session", "--json"];

    pub(crate) fn board() -> Self { Self::from_static(Self::BOARD_ARGUMENTS) }

    pub(crate) fn clear_session_mapping() -> Self {
        Self::from_static(Self::CLEAR_SESSION_ARGUMENTS)
    }

    /// The command that releases one named reservation from the worktree holding it.
    ///
    /// `release` checkpoints an `Active` reservation into `Outstanding`, and occupancy is an
    /// `Active`-only rule, so running this in the incumbent's own worktree ends the occupancy
    /// the refusal named. It is built from the incumbent's reservation id rather than taken
    /// from a recovery-command set because the same argv is executable from an ordinary
    /// command and from a git gate alike.
    fn release_reservation(reservation_id: ReservationId) -> Self {
        Self(vec![
            "cargo-berth".to_owned(),
            "release".to_owned(),
            reservation_id.to_string(),
            "--json".to_owned(),
        ])
    }

    fn from_static<const ARGUMENT_COUNT: usize>(arguments: [&str; ARGUMENT_COUNT]) -> Self {
        const { assert!(ARGUMENT_COUNT > 0) }
        Self(arguments.into_iter().map(str::to_owned).collect())
    }

    fn render(&self) -> String {
        self.0
            .iter()
            .map(|argument| shell_quote(argument))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

impl TryFrom<Vec<String>> for RunnableRecoveryCommandLine {
    type Error = EmptyRecoveryCommandLine;

    fn try_from(arguments: Vec<String>) -> Result<Self, Self::Error> {
        if arguments.is_empty() {
            Err(EmptyRecoveryCommandLine)
        } else {
            Ok(Self(arguments))
        }
    }
}

impl Serialize for RunnableRecoveryCommandLine {
    fn serialize<SerializerType>(
        &self,
        serializer: SerializerType,
    ) -> Result<SerializerType::Ok, SerializerType::Error>
    where
        SerializerType: Serializer,
    {
        self.0.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for RunnableRecoveryCommandLine {
    fn deserialize<DeserializerType>(
        deserializer: DeserializerType,
    ) -> Result<Self, DeserializerType::Error>
    where
        DeserializerType: Deserializer<'de>,
    {
        let arguments = Vec::<String>::deserialize(deserializer)?;
        Self::try_from(arguments).map_err(serde::de::Error::custom)
    }
}

/// A process command cannot be published because one argument is not text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct RecoveryCommandContainsNonTextArgument;

/// A recovery command line omitted its executable.
#[derive(Debug)]
pub(crate) struct EmptyRecoveryCommandLine;

impl Display for EmptyRecoveryCommandLine {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str("a recovery command line must contain an executable")
    }
}

impl Error for EmptyRecoveryCommandLine {}

/// The identity facts and executable recovery policy for one validation.
#[derive(Clone)]
pub(crate) struct CoordinationIdentityValidationContext {
    resolved_edit_authorization: ResolvedEditAuthorization,
    worktree_context:            WorktreeContext,
    recovery_commands:           CoordinationIdentityRecoveryCommands,
}

/// Commands that remain executable after an ordinary command or git hook is rejected.
#[derive(Clone)]
enum CoordinationIdentityRecoveryCommands {
    /// The user-facing command may be repeated in another worktree.
    UserCommand(RecoveryCommandLine),
    /// Git supplied transaction records on stdin, so only standalone repairs are replayable.
    GitGate {
        clear_session_mapping: RunnableRecoveryCommandLine,
        reconcile_marker:      RunnableRecoveryCommandLine,
    },
}

impl CoordinationIdentityValidationContext {
    /// Validate an ordinary command whose complete argv can be repeated.
    pub(crate) fn for_user_command(
        resolved_edit_authorization: ResolvedEditAuthorization,
        worktree_context: &WorktreeContext,
        recovery_command_line: &RecoveryCommandLine,
    ) -> Self {
        Self {
            resolved_edit_authorization,
            worktree_context: worktree_context.clone(),
            recovery_commands: CoordinationIdentityRecoveryCommands::UserCommand(
                recovery_command_line.clone(),
            ),
        }
    }

    /// Validate a git hook using standalone repairs instead of git's private stdin protocol.
    pub(crate) fn for_git_gate(
        resolved_edit_authorization: ResolvedEditAuthorization,
        worktree_context: &WorktreeContext,
        clear_session_mapping: RunnableRecoveryCommandLine,
        reconcile_marker: RunnableRecoveryCommandLine,
    ) -> Self {
        Self {
            resolved_edit_authorization,
            worktree_context: worktree_context.clone(),
            recovery_commands: CoordinationIdentityRecoveryCommands::GitGate {
                clear_session_mapping,
                reconcile_marker,
            },
        }
    }

    /// Return the identity and authorization resolved from this context's worktree.
    pub(crate) const fn resolved_edit_authorization(&self) -> ResolvedEditAuthorization {
        self.resolved_edit_authorization
    }
}

/// One executable response to a rejected coordination identity.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "coordination_identity_recovery_action")]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum CoordinationIdentityRecoveryAction {
    /// Remove only the harness-session mapping supplied to this process.
    ClearSessionMapping {
        /// The complete recovery command.
        argv: RunnableRecoveryCommandLine,
        /// The canonical directory in which to run the command.
        cwd:  CanonicalWorktreeRoot,
    },
    /// Reconcile retained state and remove an inactive worktree marker.
    ReconcileAndSweepMarker {
        /// The complete recovery command.
        argv: RunnableRecoveryCommandLine,
        /// The canonical directory in which to run the command.
        cwd:  CanonicalWorktreeRoot,
    },
    /// Release the incumbent reservation occupying the issuing worktree.
    ReleaseIncumbentReservation {
        /// The complete recovery command.
        argv: RunnableRecoveryCommandLine,
        /// The canonical incumbent worktree in which to run the command.
        cwd:  CanonicalWorktreeRoot,
    },
}

impl CoordinationIdentityRecoveryAction {
    const fn command(&self) -> (&RunnableRecoveryCommandLine, &CanonicalWorktreeRoot) {
        match self {
            Self::ClearSessionMapping { argv, cwd }
            | Self::ReconcileAndSweepMarker { argv, cwd }
            | Self::ReleaseIncumbentReservation { argv, cwd } => (argv, cwd),
        }
    }
}

impl Display for CoordinationIdentityRecoveryAction {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        let (argv, cwd) = self.command();
        write!(
            formatter,
            "cd {} && {}",
            shell_quote(&cwd.to_string()),
            argv.render()
        )
    }
}

/// The non-empty executable recovery choices for one identity rejection.
#[derive(Clone, Debug, Eq, JsonSchema, PartialEq)]
#[schemars(rename = "coordination_identity_recovery_actions")]
#[schemars(transparent)]
pub(crate) struct CoordinationIdentityRecoveryActions(
    #[schemars(length(min = 1))] Vec<CoordinationIdentityRecoveryAction>,
);

impl CoordinationIdentityRecoveryActions {
    fn one(coordination_identity_recovery_action: CoordinationIdentityRecoveryAction) -> Self {
        Self(vec![coordination_identity_recovery_action])
    }

    fn render(&self) -> String {
        self.0
            .iter()
            .map(ToString::to_string)
            .map(|coordination_identity_recovery_action| {
                format!("`{coordination_identity_recovery_action}`")
            })
            .collect::<Vec<_>>()
            .join(" or ")
    }
}

impl TryFrom<Vec<CoordinationIdentityRecoveryAction>> for CoordinationIdentityRecoveryActions {
    type Error = EmptyCoordinationIdentityRecoveryActions;

    fn try_from(actions: Vec<CoordinationIdentityRecoveryAction>) -> Result<Self, Self::Error> {
        if actions.is_empty() {
            Err(EmptyCoordinationIdentityRecoveryActions)
        } else {
            Ok(Self(actions))
        }
    }
}

impl Serialize for CoordinationIdentityRecoveryActions {
    fn serialize<SerializerType>(
        &self,
        serializer: SerializerType,
    ) -> Result<SerializerType::Ok, SerializerType::Error>
    where
        SerializerType: Serializer,
    {
        self.0.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for CoordinationIdentityRecoveryActions {
    fn deserialize<DeserializerType>(
        deserializer: DeserializerType,
    ) -> Result<Self, DeserializerType::Error>
    where
        DeserializerType: Deserializer<'de>,
    {
        let actions = Vec::<CoordinationIdentityRecoveryAction>::deserialize(deserializer)?;
        Self::try_from(actions).map_err(serde::de::Error::custom)
    }
}

/// A coordination-identity rejection omitted every executable recovery choice.
#[derive(Debug)]
pub(crate) struct EmptyCoordinationIdentityRecoveryActions;

impl Display for EmptyCoordinationIdentityRecoveryActions {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str("a coordination identity rejection requires a recovery action")
    }
}

impl Error for EmptyCoordinationIdentityRecoveryActions {}

/// Why a process-resolved coordination identity cannot authorize this command.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "coordination_identity_rejection")]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum CoordinationIdentityRejection {
    /// A session mapping names a missing, inactive, or differently-owned reservation.
    StaleSessionMapping {
        /// The run recorded by the stale mapping.
        coordination_run_id: CoordinationRunId,
        /// The reservation recorded by the stale mapping.
        reservation_id:      ReservationId,
        /// The executable repair for this stale mapping.
        recovery_actions:    CoordinationIdentityRecoveryActions,
    },
    /// A worktree marker names no active reservation in its issuing worktree.
    StaleMarkerRun {
        /// The run recorded by the inactive marker.
        coordination_run_id: CoordinationRunId,
        /// The worktree that supplied the marker.
        issuing_worktree_id: WorktreeId,
        /// The canonical root that owns the marker.
        issuing_root:        CanonicalWorktreeRoot,
        /// The executable repair for this stale marker.
        recovery_actions:    CoordinationIdentityRecoveryActions,
    },
    /// Another coordination run already holds active work in the issuing worktree.
    WorktreeHeldByAnotherRun {
        /// The run already holding active work here.
        incumbent_coordination_run_id: CoordinationRunId,
        /// The incumbent's active reservation.
        incumbent_reservation_id:      ReservationId,
        /// The run this command presented.
        issuing_coordination_run_id:   CoordinationRunId,
        /// The worktree both runs name.
        issuing_worktree_id:           WorktreeId,
        /// The canonical checkout both runs name.
        issuing_root:                  CanonicalWorktreeRoot,
        /// The executable repair that ends the incumbent's occupancy of this worktree.
        recovery_actions:              CoordinationIdentityRecoveryActions,
    },
    /// A live session reservation belongs to another worktree.
    SessionWorktreeMismatch(Box<SessionWorktreeMismatchRejection>),
}

/// The coordination run whose active reservation already occupies a worktree.
#[derive(Clone, Copy, Debug)]
struct IncumbentWorktreeRun {
    /// The run holding the active reservation.
    coordination_run_id: CoordinationRunId,
    /// The active reservation that run holds in this worktree.
    reservation_id:      ReservationId,
}

/// The coordination run and worktree a command presented when it was refused.
#[derive(Clone, Copy, Debug)]
pub(crate) struct IssuingWorktreeRun {
    /// The run this command presented.
    pub(crate) coordination_run_id: CoordinationRunId,
    /// The worktree this command ran in.
    pub(crate) worktree_id:         WorktreeId,
}

/// The work of the issuing checkout, read for a refused check after a Bash call.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum IssuingWorktreeWork {
    /// The command did not read the work.
    #[default]
    NotRead,
    /// Berth could not read the changed files.
    UncheckedFiles,
    /// Berth found changed files but could not compare them with the claims.
    UncheckedCoverage(HeadCommitRecord),
    /// No file is dirty, but Berth could not find where the commits of `HEAD` are recorded.
    UncheckedCommits,
    /// No file is dirty, and each commit of `HEAD` is on an integration branch or in a checkpoint.
    Nothing,
    /// Only commits cause the warning.
    Commits(UnrecordedCommits),
    /// `changed_files` receives at least one path. A changed file requires a warning even if the
    /// commit check fails.
    ChangedFiles {
        unclaimed_files: Vec<ReservationScopePath>,
        covered_files:   Vec<ClaimedChanges>,
        commits:         HeadCommitRecord,
    },
}

/// The changed files that one active reservation covers in this checkout.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ClaimedChanges {
    pub(crate) reservation_id: ReservationId,
    pub(crate) phase:          ClaimPhase,
    pub(crate) files:          Vec<ReservationScopePath>,
}

/// The plan phase or work name that identifies this claim.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ClaimPhase {
    Named(WorkPlanPhase),
    Work(HarnessSessionId),
    Unnamed,
}

/// The complete holder and issuer facts for a session-to-worktree mismatch.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "session_worktree_mismatch_rejection")]
pub(crate) struct SessionWorktreeMismatchRejection {
    /// The run recorded by the session mapping and reservation.
    coordination_run_id: CoordinationRunId,
    /// The live reservation recorded by the session mapping.
    reservation_id:      ReservationId,
    /// The worktree that holds the reservation.
    holding_worktree_id: WorktreeId,
    /// The worktree that issued this command.
    issuing_worktree_id: WorktreeId,
    /// The canonical holder checkout.
    holding_root:        CanonicalWorktreeRoot,
    /// The canonical issuing checkout.
    issuing_root:        CanonicalWorktreeRoot,
    /// Commands that can be repeated from the holding folder.
    recovery_actions:    Vec<SessionWorktreeMismatchRecoveryAction>,
    /// The session key that selected the reservation for this command.
    #[serde(skip)]
    #[schemars(skip)]
    issuing_session:     Option<HarnessSessionId>,
    /// Another key that selects the reservation, when the index provides one.
    #[serde(skip)]
    #[schemars(skip)]
    other_session:       Option<HarnessSessionId>,
    /// The context for the rejected command.
    #[serde(skip)]
    #[schemars(skip)]
    retry:               MismatchRetry,
    /// The work in the issuing checkout that the refusal leaves unchecked.
    #[serde(skip)]
    #[schemars(skip)]
    issuing_work:        IssuingWorktreeWork,
}

impl SessionWorktreeMismatchRejection {
    /// Add the work of the issuing checkout, because the refusal stops the comparison that
    /// reports it.
    pub(crate) fn with_issuing_work(mut self, issuing_work: IssuingWorktreeWork) -> Self {
        self.issuing_work = issuing_work;
        self
    }

    /// Whether the refused check had something to protect. Work that Berth did not check counts
    /// as work.
    pub(crate) const fn leaves_work_unchecked(&self) -> bool {
        !matches!(self.issuing_work, IssuingWorktreeWork::Nothing)
    }

    /// Write one line, so that the hook states it again only when the work changes.
    fn fmt_issuing_work(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match &self.issuing_work {
            IssuingWorktreeWork::NotRead
            | IssuingWorktreeWork::Nothing
            | IssuingWorktreeWork::Commits(_) => Ok(()),
            IssuingWorktreeWork::UncheckedFiles | IssuingWorktreeWork::UncheckedCoverage(_) => {
                write!(
                    formatter,
                    "\nBerth could not check the changed files in {}. They can be files that no active claim covers.",
                    self.issuing_root
                )
            },
            IssuingWorktreeWork::UncheckedCommits => {
                write!(formatter, "\n{}", unchecked_commits(&self.issuing_root))
            },
            IssuingWorktreeWork::ChangedFiles {
                unclaimed_files, ..
            } => {
                if !unclaimed_files.is_empty() {
                    formatter.write_str("\n")?;
                }
                self.fmt_unclaimed_files(unclaimed_files, formatter)
            },
        }
    }

    /// Only the hook adds these lines, after it removes repeated warnings.
    pub(crate) fn work_reasons(&self) -> Vec<String> {
        let (mut reasons, commits) = match &self.issuing_work {
            IssuingWorktreeWork::Commits(commits) => return vec![commit_reason(commits)],
            IssuingWorktreeWork::ChangedFiles {
                covered_files,
                commits,
                ..
            } => (covered_reasons(covered_files), commits),
            IssuingWorktreeWork::UncheckedCoverage(commits) => (Vec::new(), commits),
            IssuingWorktreeWork::NotRead
            | IssuingWorktreeWork::Nothing
            | IssuingWorktreeWork::UncheckedFiles
            | IssuingWorktreeWork::UncheckedCommits => return Vec::new(),
        };
        match commits {
            HeadCommitRecord::Complete => {},
            HeadCommitRecord::Incomplete(missing) => reasons.push(commit_reason(missing)),
            HeadCommitRecord::Unknown => reasons.push(unchecked_commits(
                self.issuing_root.to_string().escape_debug(),
            )),
        }
        reasons
    }

    fn fmt_unclaimed_files(
        &self,
        unclaimed_files: &[ReservationScopePath],
        formatter: &mut Formatter<'_>,
    ) -> fmt::Result {
        let noun = match unclaimed_files {
            [] => return Ok(()),
            [_] => "this changed file",
            _ => "these changed files",
        };
        write!(
            formatter,
            "No active claim in {} covers {noun}",
            self.issuing_root
        )?;
        formatter.write_str(&named_list(
            unclaimed_files.iter(),
            MAXIMUM_NAMED_UNCLAIMED_FILES,
            quoted_path,
        ))
    }
}

/// One executable response to a session and worktree mismatch.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "session_worktree_mismatch_recovery_action")]
#[serde(tag = "kind", rename_all = "snake_case")]
enum SessionWorktreeMismatchRecoveryAction {
    /// Repeat the original command from the reservation holder's checkout.
    RerunFromHoldingWorktree {
        /// The complete original command.
        argv: RunnableRecoveryCommandLine,
        /// The canonical holder root in which to run the command.
        cwd:  CanonicalWorktreeRoot,
    },
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
enum MismatchRetry {
    #[default]
    HoldingFolder,
    NamedReservation {
        reservation_id: ReservationId,
        root:           Option<CanonicalWorktreeRoot>,
    },
    Git,
    SelectLocal {
        reservation_id: ReservationId,
        path_arguments: String,
    },
    /// The session index does not hold every claim yet, so a local claim can exist.
    EarlierClaimsNotRead(EarlierClaimsNotRead),
}

impl MismatchRetry {
    fn with_local_claim(
        self,
        worktree: &WorktreeContext,
        selected: SessionReservationIdentity,
        issuing: WorktreeId,
        reservations: &ReservationFacts,
        commands: &CoordinationIdentityRecoveryCommands,
    ) -> Self {
        if matches!(self, Self::NamedReservation { .. }) {
            return self;
        }
        let Ok(claims) = session::SessionClaims::read(&worktree.ledger_directory()) else {
            return self;
        };
        match claims.local_session_claim(selected, issuing, reservations) {
            LocalSessionClaim::Unique(local) => Self::SelectLocal {
                reservation_id: local.reservation_id(),
                path_arguments: selection_path_arguments(commands),
            },
            LocalSessionClaim::Unproved => self,
            LocalSessionClaim::NotRead(not_read) => Self::EarlierClaimsNotRead(not_read),
        }
    }
}

// Scope commands put all paths last. The edit hook uses the same form.
fn selection_path_arguments(commands: &CoordinationIdentityRecoveryCommands) -> String {
    const PLACEHOLDER: &str = "--path <path>";
    let CoordinationIdentityRecoveryCommands::UserCommand(command) = commands else {
        return PLACEHOLDER.to_owned();
    };
    let Ok(argv) = command.runnable_arguments() else {
        return PLACEHOLDER.to_owned();
    };
    let Some(start) = argv
        .0
        .iter()
        .position(|arg| arg == "--path" || arg.starts_with("--path="))
    else {
        return PLACEHOLDER.to_owned();
    };
    match &argv.0[start..] {
        [flag, path] if flag == "--path" => format!("--path {}", shell_quote(path)),
        [argument] if argument.starts_with("--path=") => shell_quote(argument),
        _ => PLACEHOLDER.to_owned(),
    }
}

impl CoordinationIdentityRejection {
    /// Return the stable wire discriminator used by recovery consumers.
    pub(crate) const fn wire_kind(&self) -> &'static str {
        match self {
            Self::StaleSessionMapping { .. } => "stale_session_mapping",
            Self::StaleMarkerRun { .. } => "stale_marker_run",
            Self::WorktreeHeldByAnotherRun { .. } => "worktree_held_by_another_run",
            Self::SessionWorktreeMismatch(_) => "session_worktree_mismatch",
        }
    }

    /// Why the session index does not hold a claim that can end this rejection.
    pub(crate) fn earlier_claims_not_read(&self) -> Option<&EarlierClaimsNotRead> {
        if let Self::SessionWorktreeMismatch(rejection) = self
            && let MismatchRetry::EarlierClaimsNotRead(not_read) = &rejection.retry
        {
            Some(not_read)
        } else {
            None
        }
    }

    pub(crate) const fn displaced_run(&self) -> Option<CoordinationRunId> {
        match self {
            Self::StaleMarkerRun {
                coordination_run_id,
                ..
            } => Some(*coordination_run_id),
            Self::SessionWorktreeMismatch(reason) => Some(reason.coordination_run_id),
            _ => None,
        }
    }

    /// Return reservation ids directly named by this rejection.
    pub(crate) fn reservation_ids(&self) -> Vec<ReservationId> {
        match self {
            Self::StaleSessionMapping { reservation_id, .. } => vec![*reservation_id],
            Self::StaleMarkerRun { .. } => Vec::new(),
            Self::WorktreeHeldByAnotherRun {
                incumbent_reservation_id,
                ..
            } => vec![*incumbent_reservation_id],
            Self::SessionWorktreeMismatch(session_worktree_mismatch_rejection) => {
                vec![session_worktree_mismatch_rejection.reservation_id]
            },
        }
    }

    /// Refuse a command whose run is not the one already holding active work here.
    ///
    /// The worktree is the coordination unit, so one run holds it at a time. The offered
    /// repair is [`CoordinationIdentityRecoveryAction::ReleaseIncumbentReservation`], which
    /// checkpoints the incumbent out of `Active` and so ends the occupancy this refusal
    /// names. A marker sweep cannot repair it: a sweep keeps every marker whose run still holds
    /// an active reservation, which is exactly the state being refused, so running it returns
    /// the caller to this same refusal. When
    /// the incumbent is still working the answer is a separate checkout, which the rendered
    /// message states and no command can perform.
    ///
    /// The rendered message closes on acquisition alone rather than on a blanket claim that
    /// nothing changed. The two paths that reach this refusal differ in what has already
    /// happened when it is raised: the pre-edit hook refuses before any decision, while
    /// post-commit drift observes and classifies first and refuses only the acquisition step,
    /// so the same invocation can report an incursion beside this refusal. One `Display` serves
    /// both, so it claims only what holds on both — no reservation was taken and none was
    /// widened — and leaves what else the invocation reported to the envelope carrying it.
    fn worktree_held_by_another_run(
        incumbent: IncumbentWorktreeRun,
        issuing: IssuingWorktreeRun,
        worktree_context: &WorktreeContext,
    ) -> Result<Self, CoordinationIdentityValidationError> {
        let issuing_root = canonical_issuing_root(worktree_context)?;
        Ok(Self::WorktreeHeldByAnotherRun {
            incumbent_coordination_run_id: incumbent.coordination_run_id,
            incumbent_reservation_id:      incumbent.reservation_id,
            issuing_coordination_run_id:   issuing.coordination_run_id,
            issuing_worktree_id:           issuing.worktree_id,
            issuing_root:                  issuing_root.clone(),
            recovery_actions:              CoordinationIdentityRecoveryActions::one(
                CoordinationIdentityRecoveryAction::ReleaseIncumbentReservation {
                    argv: RunnableRecoveryCommandLine::release_reservation(
                        incumbent.reservation_id,
                    ),
                    cwd:  issuing_root,
                },
            ),
        })
    }
}

impl Display for CoordinationIdentityRejection {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::StaleSessionMapping {
                coordination_run_id,
                reservation_id,
                recovery_actions,
            } => write!(
                formatter,
                "Harness session mapping points to inactive reservation {reservation_id} for coordination run {coordination_run_id}. Clear the mapping only for finished or abandoned work. In the same session, run {}. Then retry the original command. No reservation or edit decision changed.",
                recovery_actions.render()
            ),
            Self::StaleMarkerRun {
                coordination_run_id,
                issuing_root,
                recovery_actions,
                ..
            } => write!(
                formatter,
                "Worktree {issuing_root} has an inactive marker for coordination run {coordination_run_id}. Run {} to reconcile and sweep the marker. Start work with `{}`. Then retry the rejected command. For a managed hook, retry the original Git command.",
                recovery_actions.render(),
                work_start_command(Some(issuing_root.as_ref()))
            ),
            Self::WorktreeHeldByAnotherRun {
                incumbent_coordination_run_id,
                incumbent_reservation_id,
                issuing_coordination_run_id,
                issuing_root,
                recovery_actions,
                ..
            } => write!(
                formatter,
                "Worktree {issuing_root} already holds active reservation {incumbent_reservation_id} for coordination run {incumbent_coordination_run_id}. Coordination run {issuing_coordination_run_id} cannot acquire work here. If the incumbent work has finished, run {} to release reservation {incumbent_reservation_id}. Then start work here with `{}`. If the incumbent still works here, use a separate checkout. Start work there with `{}`. No reservation was taken or widened for coordination run {issuing_coordination_run_id}. This command still reports any observations it recorded.",
                recovery_actions.render(),
                work_start_command(Some(issuing_root.as_ref())),
                work_start_command(None)
            ),
            Self::SessionWorktreeMismatch(rejection) => rejection.fmt(formatter),
        }
    }
}

impl SessionWorktreeMismatchRejection {
    /// Keep embedded line breaks in a folder or a recovery command with their warning.
    pub(crate) fn mismatch_warning(&self) -> String {
        fmt::from_fn(|formatter| self.fmt_mismatch(formatter)).to_string()
    }

    /// Only a known list of files survives a session start.
    pub(crate) fn unclaimed_files_warning(&self) -> String {
        if let IssuingWorktreeWork::ChangedFiles {
            unclaimed_files, ..
        } = &self.issuing_work
        {
            return fmt::from_fn(|formatter| self.fmt_unclaimed_files(unclaimed_files, formatter))
                .to_string();
        }
        String::new()
    }

    fn fmt_mismatch(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Reservation {} for coordination run {} is active in {} ({}). This command ran in {} ({}). ",
            self.reservation_id,
            self.coordination_run_id,
            self.holding_root,
            self.holding_worktree_id,
            self.issuing_root,
            self.issuing_worktree_id,
        )?;
        if let Some(session) = &self.issuing_session {
            write!(
                formatter,
                "Session key {:?} selects this reservation. ",
                session.as_str(),
            )?;
        }
        if let Some(session) = &self.other_session {
            write!(
                formatter,
                "Session key {:?} also selects this reservation. ",
                session.as_str(),
            )?;
        }
        if let Some(SessionWorktreeMismatchRecoveryAction::RerunFromHoldingWorktree { argv, cwd }) =
            self.recovery_actions.first()
        {
            write!(
                formatter,
                "To continue the mapped work, run `cd {} && {}`. ",
                shell_quote(&cwd.to_string()),
                argv.render(),
            )?;
        }
        match &self.retry {
            MismatchRetry::NamedReservation {
                reservation_id,
                root: Some(root),
            } => write!(
                formatter,
                "This session works under the work name of {}. The step belongs to the work in {root} for reservation {reservation_id}. Run the step from the session that has that work. For unit work, dispatch the step to the worker of that phase. Run `cargo-berth board --json` in that session to verify the reservation. ",
                self.holding_root,
            ),
            MismatchRetry::NamedReservation {
                reservation_id,
                root: None,
            } => write!(
                formatter,
                "The original command names unknown reservation {reservation_id}. Run `cargo-berth board --json` to find an active reservation. ",
            ),
            MismatchRetry::SelectLocal {
                reservation_id,
                path_arguments,
            } => write!(
                formatter,
                "This session or another key of its unit owns reservation {reservation_id} in the issuing folder. To select it, run `cargo-berth check --reservation {reservation_id} {path_arguments}`. If the check reports an overlap, resolve the overlap first. ",
            ),
            MismatchRetry::EarlierClaimsNotRead(not_read) => write!(
                formatter,
                "cargo-berth does not have the earlier claims of this repository yet, so it does not know if this session has a claim in the issuing folder. {not_read}For work in the issuing folder, run the same command again before you start a claim. ",
            ),
            MismatchRetry::Git => write!(
                formatter,
                "This session works under the work name of {}. The step belongs to the work in {}. Run the step from the session that has that work. For unit work, dispatch the step to the worker of that phase. Run `cargo-berth board --json` in that session to verify the reservation. ",
                self.holding_root, self.issuing_root,
            ),
            MismatchRetry::HoldingFolder => {
                if self.recovery_actions.is_empty() {
                    formatter.write_str("To continue the mapped work, run the original command in the holding folder. ")?;
                }
                write!(
                    formatter,
                    "For work in the issuing folder, start it with `{}`. Run the command from the session for that work. ",
                    work_start_command(Some(self.issuing_root.as_ref())),
                )
            },
        }?;
        formatter.write_str("No state changed.")
    }
}

impl Display for SessionWorktreeMismatchRejection {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        self.fmt_mismatch(formatter)?;
        self.fmt_issuing_work(formatter)
    }
}

fn quoted_path(path: &ReservationScopePath) -> String { format!("{:?}", path.as_str()) }

fn named_list<T>(
    mut items: impl Iterator<Item = T>,
    limit: usize,
    name: impl Fn(T) -> String,
) -> String {
    let names = items
        .by_ref()
        .take(limit)
        .map(name)
        .collect::<Vec<_>>()
        .join(", ");
    let more = items.count();
    if more == 0 {
        format!(": {names}.")
    } else {
        format!(": {names}, and {more} more.")
    }
}

fn covered_reasons(claims: &[ClaimedChanges]) -> Vec<String> {
    let mut lines = Vec::new();
    let mut remaining = MAXIMUM_NAMED_COVERED_FILES;
    let mut omitted = 0;
    for claim in claims {
        let count = remaining.min(claim.files.len());
        omitted += claim.files.len() - count;
        if count == 0 {
            continue;
        }
        remaining -= count;
        let phase = match &claim.phase {
            ClaimPhase::Unnamed => String::new(),
            ClaimPhase::Work(name) => format!(" (work {:?})", name.as_str()),
            ClaimPhase::Named(name) => format!(" (phase {:?})", name.to_string()),
        };
        let noun = if count == 1 {
            "this changed file"
        } else {
            "these changed files"
        };
        let files = named_list(claim.files.iter().take(count), count, quoted_path);
        lines.push(format!(
            "Reservation {}{phase} covers {noun}{files}",
            claim.reservation_id
        ));
    }
    if omitted > 0 {
        let noun = if omitted == 1 { "file" } else { "files" };
        lines.push(format!(
            "Active claims cover {omitted} more changed {noun}."
        ));
    }
    lines
}

fn unchecked_commits(root: impl Display) -> String {
    format!(
        "Berth could not check the commits in {root}. They can be work that no checkpoint records."
    )
}

fn commit_name(commit: &GitObjectId) -> String {
    commit
        .to_string()
        .chars()
        .take(COMMIT_ID_CHARACTERS)
        .collect()
}

fn commit_reason(missing: &UnrecordedCommits) -> String {
    let places = "on no other integration branch, on no upstream of one and in no checkpoint of an open reservation";
    let (commits, singular, plural, explanation) = match missing {
        UnrecordedCommits::Ordinary(commits) => (commits, "commit", "commits", ""),
        UnrecordedCommits::UncheckedMerges(commits, reason) => {
            let explanation = match reason {
                SkippedMergeReason::ChangedFiles => {
                    " Berth did not check the merge results because a changed file already causes this warning."
                },
                SkippedMergeReason::TooManyMerges => {
                    " Berth did not check the merge results because there were too many merges."
                },
            };
            (commits, "merge", "merges", explanation)
        },
        UnrecordedCommits::ChangedMerge(commit) => {
            let name = commit_name(commit);
            return format!(
                "Berth found merge {name} {places}. It differs from Git's own merge of its parents or needed a conflict resolution."
            );
        },
    };
    let mut line = if commits.older.is_empty() {
        let name = commit_name(&commits.newest);
        format!("Berth found {singular} {name} {places}.")
    } else {
        let names = named_list(
            once(&commits.newest).chain(&commits.older),
            MAXIMUM_NAMED_COMMITS,
            commit_name,
        );
        format!("Berth found these {plural} {places}{names}")
    };
    line.push_str(explanation);
    if commits.extent == CommitListExtent::AtLimit {
        return format!("{line} Berth read only the newest {HEAD_COMMIT_LIMIT} commits.");
    }
    line
}

/// Render the work-start command with the repository folder when it is known.
pub(crate) fn work_start_command(root: Option<&Path>) -> String {
    let folder = root
        .and_then(Path::to_str)
        .map_or_else(|| "<folder>".to_owned(), shell_quote);
    format!(
        "~/.claude/scripts/lib/py ~/.claude/scripts/direct/phase_reservation.py claim --session-dir <unit run directory> --phase <work id> --repo {folder}"
    )
}

impl Error for CoordinationIdentityRejection {}

/// Identity validation either found a caller-repairable rejection or an unusable root.
#[derive(Debug)]
pub(crate) enum CoordinationIdentityValidationError {
    /// The identity is stale or belongs to another worktree.
    Rejected(CoordinationIdentityRejection),
    /// The issuing worktree root cannot be represented by the canonical-root wire type.
    InvalidCanonicalWorktreeRoot(PathBuf),
}

impl Display for CoordinationIdentityValidationError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rejected(coordination_identity_rejection) => {
                coordination_identity_rejection.fmt(formatter)
            },
            Self::InvalidCanonicalWorktreeRoot(path) => write!(
                formatter,
                "issuing worktree root {} must be an absolute normalized UTF-8 path",
                path.as_os_str().as_encoded_bytes().escape_ascii()
            ),
        }
    }
}

impl Error for CoordinationIdentityValidationError {}

/// Refuse a presented run while another presented run holds an active reservation here.
///
/// The one same-worktree occupancy rule, in one place. Every caller that can reach it — the
/// `claim` and `check` paths through [`crate::verb`], and post-commit drift — asks the same
/// question through the same predicate, so the
/// [`CoordinationIdentityProvenance`] term is read in exactly one place and no path can grow a
/// second foreignness answer of its own.
///
/// Both terms of the rule arrive here in the types: the holder's provenance on the record
/// [`ReservationFacts::worktree_occupancy`] reads, and the acting side as
/// [`PresentedCoordinationRun`], which a caller holding only a bare [`CoordinationRunId`]
/// cannot produce.
pub(crate) fn validate_worktree_occupancy(
    retained_reservation_set: &ReservationFacts,
    worktree_context: &WorktreeContext,
    worktree_id: WorktreeId,
    acting_run: PresentedCoordinationRun,
) -> Result<(), CoordinationIdentityValidationError> {
    // `validate_worktree_occupancy` keeps checkout occupancy for the run's Active lifetime.
    // A clean run that has not written yet keeps it; reconciliation ends a run only once trunk
    // contains its work.

    let WorktreeOccupancy::Incumbent(incumbent) =
        retained_reservation_set.worktree_occupancy(worktree_id, acting_run)
    else {
        return Ok(());
    };
    let coordination_identity_rejection =
        CoordinationIdentityRejection::worktree_held_by_another_run(
            IncumbentWorktreeRun {
                coordination_run_id: incumbent.actor().run,
                reservation_id:      incumbent.id(),
            },
            IssuingWorktreeRun {
                coordination_run_id: acting_run.coordination_run_id(),
                worktree_id,
            },
            worktree_context,
        )?;
    Err(CoordinationIdentityValidationError::Rejected(
        coordination_identity_rejection,
    ))
}

/// Validate one coherently resolved authorization against retained reservations.
pub(crate) fn validate_coordination_identity(
    retained_reservation_set: &ReservationFacts,
    coordination_identity_validation_context: &CoordinationIdentityValidationContext,
) -> Result<(), CoordinationIdentityValidationError> {
    let resolved_edit_authorization =
        coordination_identity_validation_context.resolved_edit_authorization;
    let worktree_context = &coordination_identity_validation_context.worktree_context;
    let issuing_worktree_id = resolved_edit_authorization.worktree_id;
    match resolved_edit_authorization.edit_authorization() {
        EditAuthorization::Session {
            coordination_run_id,
            reservation_id,
            ..
        } => validate_session_mapping(
            retained_reservation_set,
            coordination_run_id,
            reservation_id,
            issuing_worktree_id,
            worktree_context,
            &coordination_identity_validation_context.recovery_commands,
        ),
        EditAuthorization::Marker {
            coordination_run_id,
            ..
        }
        | EditAuthorization::SoleActivePhase {
            coordination_run_id,
            ..
        } => validate_marker(
            retained_reservation_set,
            coordination_run_id,
            issuing_worktree_id,
            worktree_context,
            &coordination_identity_validation_context.recovery_commands,
        ),
        EditAuthorization::Environment { .. } | EditAuthorization::Unidentified => Ok(()),
    }
}

fn validate_session_mapping(
    retained_reservation_set: &ReservationFacts,
    coordination_run_id: CoordinationRunId,
    reservation_id: ReservationId,
    issuing_worktree_id: WorktreeId,
    worktree_context: &WorktreeContext,
    coordination_identity_recovery_commands: &CoordinationIdentityRecoveryCommands,
) -> Result<(), CoordinationIdentityValidationError> {
    let Some(reservation) = retained_reservation_set
        .iter()
        .find(|reservation| reservation.id() == reservation_id)
    else {
        let coordination_identity_rejection = build_stale_session_mapping(
            coordination_run_id,
            reservation_id,
            worktree_context,
            coordination_identity_recovery_commands,
        )?;
        return Err(CoordinationIdentityValidationError::Rejected(
            coordination_identity_rejection,
        ));
    };
    if !reservation.is_active_for_coordination_run(coordination_run_id) {
        let coordination_identity_rejection = build_stale_session_mapping(
            coordination_run_id,
            reservation_id,
            worktree_context,
            coordination_identity_recovery_commands,
        )?;
        return Err(CoordinationIdentityValidationError::Rejected(
            coordination_identity_rejection,
        ));
    }
    if reservation.actor().worktree == issuing_worktree_id {
        return Ok(());
    }
    let issuing_root = canonical_issuing_root(worktree_context)?;
    let holding_root = reservation.worktree_root().clone();
    let issuing_session = match session::current_process_harness_session() {
        HarnessSessionIdentity::Available {
            harness_session_id, ..
        } => Some(harness_session_id),
        HarnessSessionIdentity::Unavailable => None,
    };
    let other_session = issuing_session.as_ref().and_then(|key| {
        session::other_session_selecting(&worktree_context.ledger_directory(), reservation_id, key)
    });
    let (retry, recovery_actions) = match coordination_identity_recovery_commands {
        CoordinationIdentityRecoveryCommands::UserCommand(original_command) => {
            let retry = original_command
                .reservation
                .map_or(MismatchRetry::HoldingFolder, |id| {
                    let target = retained_reservation_set
                        .iter()
                        .find(|reservation| reservation.id() == id);
                    if target.is_some_and(|target| {
                        target.actor().worktree == reservation.actor().worktree
                    }) {
                        MismatchRetry::HoldingFolder
                    } else {
                        MismatchRetry::NamedReservation {
                            reservation_id: id,
                            root:           target.map(Reservation::worktree_root).cloned(),
                        }
                    }
                });
            let recovery_actions = if retry == MismatchRetry::HoldingFolder {
                user_command_mismatch_recovery_actions(original_command, &holding_root)
            } else {
                Vec::new()
            };
            (retry, recovery_actions)
        },
        CoordinationIdentityRecoveryCommands::GitGate { .. } => (MismatchRetry::Git, Vec::new()),
    };
    Err(CoordinationIdentityValidationError::Rejected(
        CoordinationIdentityRejection::SessionWorktreeMismatch(Box::new(
            SessionWorktreeMismatchRejection {
                coordination_run_id,
                reservation_id,
                holding_worktree_id: reservation.actor().worktree,
                issuing_worktree_id,
                holding_root,
                issuing_root,
                recovery_actions,
                issuing_session,
                other_session,
                retry: retry.with_local_claim(
                    worktree_context,
                    session::SessionReservationIdentity::new(coordination_run_id, reservation_id),
                    issuing_worktree_id,
                    retained_reservation_set,
                    coordination_identity_recovery_commands,
                ),
                issuing_work: IssuingWorktreeWork::NotRead,
            },
        )),
    ))
}

fn user_command_mismatch_recovery_actions(
    original_command: &RecoveryCommandLine,
    holding_root: &CanonicalWorktreeRoot,
) -> Vec<SessionWorktreeMismatchRecoveryAction> {
    original_command
        .runnable_arguments()
        .into_iter()
        .map(
            |argv| SessionWorktreeMismatchRecoveryAction::RerunFromHoldingWorktree {
                argv,
                cwd: holding_root.clone(),
            },
        )
        .collect()
}

fn build_stale_session_mapping(
    coordination_run_id: CoordinationRunId,
    reservation_id: ReservationId,
    worktree_context: &WorktreeContext,
    coordination_identity_recovery_commands: &CoordinationIdentityRecoveryCommands,
) -> Result<CoordinationIdentityRejection, CoordinationIdentityValidationError> {
    let issuing_root = canonical_issuing_root(worktree_context)?;
    let clear_session_mapping = match coordination_identity_recovery_commands {
        CoordinationIdentityRecoveryCommands::UserCommand(_) => {
            RunnableRecoveryCommandLine::clear_session_mapping()
        },
        CoordinationIdentityRecoveryCommands::GitGate {
            clear_session_mapping,
            ..
        } => clear_session_mapping.clone(),
    };
    Ok(CoordinationIdentityRejection::StaleSessionMapping {
        coordination_run_id,
        reservation_id,
        recovery_actions: CoordinationIdentityRecoveryActions::one(
            CoordinationIdentityRecoveryAction::ClearSessionMapping {
                argv: clear_session_mapping,
                cwd:  issuing_root,
            },
        ),
    })
}

fn validate_marker(
    retained_reservation_set: &ReservationFacts,
    coordination_run_id: CoordinationRunId,
    issuing_worktree_id: WorktreeId,
    worktree_context: &WorktreeContext,
    coordination_identity_recovery_commands: &CoordinationIdentityRecoveryCommands,
) -> Result<(), CoordinationIdentityValidationError> {
    if retained_reservation_set.iter().any(|reservation| {
        reservation
            .is_active_for_coordination_run_and_worktree(coordination_run_id, issuing_worktree_id)
    }) {
        return Ok(());
    }
    let issuing_root = canonical_issuing_root(worktree_context)?;
    let reconcile_marker = match coordination_identity_recovery_commands {
        CoordinationIdentityRecoveryCommands::UserCommand(_) => {
            RunnableRecoveryCommandLine::board()
        },
        CoordinationIdentityRecoveryCommands::GitGate {
            reconcile_marker, ..
        } => reconcile_marker.clone(),
    };
    Err(CoordinationIdentityValidationError::Rejected(
        CoordinationIdentityRejection::StaleMarkerRun {
            coordination_run_id,
            issuing_worktree_id,
            issuing_root: issuing_root.clone(),
            recovery_actions: CoordinationIdentityRecoveryActions::one(
                CoordinationIdentityRecoveryAction::ReconcileAndSweepMarker {
                    argv: reconcile_marker,
                    cwd:  issuing_root,
                },
            ),
        },
    ))
}

fn canonical_issuing_root(
    worktree_context: &WorktreeContext,
) -> Result<CanonicalWorktreeRoot, CoordinationIdentityValidationError> {
    let path = worktree_context.repository_root();
    path.to_str()
        .and_then(|root| root.parse().ok())
        .ok_or_else(|| {
            CoordinationIdentityValidationError::InvalidCanonicalWorktreeRoot(path.to_path_buf())
        })
}

/// Quote one word for `sh` so a printed command runs verbatim.
pub(crate) fn shell_quote(argument: &str) -> String {
    if !argument.is_empty()
        && argument.chars().all(|character| {
            character.is_ascii_alphanumeric()
                || matches!(
                    character,
                    '-' | '_' | '/' | '.' | ':' | '=' | '@' | '%' | '+'
                )
        })
    {
        argument.to_owned()
    } else {
        format!("'{}'", argument.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    use std::path::PathBuf;

    use serde_json::Value;
    use tempfile::TempDir;

    use super::COMMIT_ID_CHARACTERS;
    use super::ClaimPhase;
    use super::ClaimedChanges;
    use super::CommitListExtent;
    use super::CoordinationIdentityRecoveryAction;
    use super::CoordinationIdentityRecoveryActions;
    use super::CoordinationIdentityRejection;
    use super::EarlierClaimsNotRead;
    use super::HEAD_COMMIT_LIMIT;
    use super::HeadCommitRecord;
    use super::IssuingWorktreeWork;
    use super::MAXIMUM_NAMED_COMMITS;
    use super::MAXIMUM_NAMED_COVERED_FILES;
    use super::MAXIMUM_NAMED_UNCLAIMED_FILES;
    use super::MismatchRetry;
    use super::PresentedCoordinationRun;
    use super::RecoveryCommandLine;
    use super::RunnableRecoveryCommandLine;
    use super::SessionWorktreeMismatchRecoveryAction;
    use super::SessionWorktreeMismatchRejection;
    use super::SkippedMergeReason;
    use super::UnrecordedCommits;
    use super::commit_reason;
    use super::covered_reasons;
    use super::shell_quote;
    use super::user_command_mismatch_recovery_actions;
    use crate::git::DeferredMaintenance;
    use crate::git::RetentionMaintenance;
    use crate::git::WarningCommits;
    use crate::hook;
    use crate::hook::UntoldDetail;
    use crate::ids::CoordinationRunId;
    use crate::ids::GitObjectId;
    use crate::ids::ReservationId;
    use crate::ids::WorktreeId;
    use crate::ledger::CanonicalWorktreeRoot;
    use crate::ledger::EditAuthorization;
    use crate::ledger::JournalEvent;
    use crate::ledger::WorktreeContext;
    use crate::output::CommandVerb;
    use crate::output::OutputEnvelope;
    use crate::output::PostToolUseRendering;
    use crate::reservation::RetainedReservationSet;

    #[test]
    fn identity_rejection_kinds_and_precedence_follow_the_resolved_authorization() {
        let directory = tempfile::tempdir().expect("identity context directory should exist");
        let git_directory = directory.path().join(".git");
        std::fs::create_dir(&git_directory).expect("git metadata should exist");
        std::fs::write(git_directory.join("HEAD"), "ref: refs/heads/main\n")
            .expect("git HEAD should exist");
        std::fs::create_dir(git_directory.join("objects")).expect("git objects should exist");
        std::fs::create_dir(git_directory.join("refs")).expect("git refs should exist");
        let worktree_context = crate::ledger::WorktreeContext::discover(directory.path())
            .expect("filesystem-only context should resolve");
        let holding_worktree = WorktreeId::new();
        let foreign_worktree = WorktreeId::new();
        let run = CoordinationRunId::new();
        let other_run = CoordinationRunId::new();
        let reservation_id = ReservationId::new();
        let (active, inactive) =
            identity_validation_reservations(&directory, holding_worktree, run, reservation_id);
        let session =
            |coordination_run_id, reservation_id, worktree_id| EditAuthorization::Session {
                coordination_run_id,
                reservation_id,
                worktree_id,
            };
        let marker = |coordination_run_id, worktree_id| EditAuthorization::Marker {
            coordination_run_id,
            worktree_id,
        };
        let command = RecoveryCommandLine::try_from(vec![
            OsString::from("cargo-berth"),
            OsString::from("drift"),
        ])
        .expect("recovery command should construct");
        for (reservations, authorization, expected) in [
            (
                &active,
                session(run, ReservationId::new(), holding_worktree),
                "stale_session_mapping",
            ),
            (
                &inactive,
                session(run, reservation_id, holding_worktree),
                "stale_session_mapping",
            ),
            (
                &inactive,
                session(run, reservation_id, foreign_worktree),
                "stale_session_mapping",
            ),
            (
                &active,
                session(other_run, reservation_id, foreign_worktree),
                "stale_session_mapping",
            ),
            (
                &active,
                session(run, reservation_id, foreign_worktree),
                "session_worktree_mismatch",
            ),
            (
                &active,
                session(run, reservation_id, holding_worktree),
                "accepted",
            ),
            (
                &active,
                marker(other_run, holding_worktree),
                "stale_marker_run",
            ),
            (&inactive, marker(run, holding_worktree), "stale_marker_run"),
            (&active, marker(run, foreign_worktree), "stale_marker_run"),
            (&active, marker(run, holding_worktree), "accepted"),
            (
                &inactive,
                EditAuthorization::Environment {
                    coordination_run_id: other_run,
                    worktree_id:         holding_worktree,
                },
                "accepted",
            ),
            (&inactive, EditAuthorization::Unidentified, "accepted"),
        ] {
            assert_identity_validation(
                reservations,
                authorization,
                expected,
                &worktree_context,
                &command,
            );
        }
    }

    fn assert_identity_validation(
        retained_reservation_set: &RetainedReservationSet,
        authorization: EditAuthorization,
        expected: &str,
        worktree_context: &WorktreeContext,
        command: &RecoveryCommandLine,
    ) {
        let worktree_id = match authorization {
            EditAuthorization::Session { worktree_id, .. }
            | EditAuthorization::Marker { worktree_id, .. }
            | EditAuthorization::SoleActivePhase { worktree_id, .. }
            | EditAuthorization::Environment { worktree_id, .. } => worktree_id,
            EditAuthorization::Unidentified => WorktreeId::new(),
        };
        let resolved = crate::ledger::ResolvedEditAuthorization::for_edit_authorization(
            worktree_id,
            authorization,
        );
        let coordination_identity_validation_context =
            super::CoordinationIdentityValidationContext::for_user_command(
                resolved,
                worktree_context,
                command,
            );
        let result = super::validate_coordination_identity(
            retained_reservation_set,
            &coordination_identity_validation_context,
        );
        let kind = match result {
            Ok(()) => "accepted".to_owned(),
            Err(super::CoordinationIdentityValidationError::Rejected(
                coordination_identity_rejection,
            )) => serde_json::to_value(coordination_identity_rejection)
                .expect("rejection should serialize")["kind"]
                .as_str()
                .expect("rejection should name its kind")
                .to_owned(),
            Err(error) => error.to_string(),
        };
        assert_eq!(kind, expected, "{authorization:?}");
    }

    fn identity_validation_reservations(
        directory: &TempDir,
        holding_worktree: WorktreeId,
        run: CoordinationRunId,
        reservation_id: ReservationId,
    ) -> (RetainedReservationSet, RetainedReservationSet) {
        let claim: JournalEvent = serde_json::from_value(serde_json::json!({
            "schema_version": 2,
            "event_id": "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1b",
            "actor": {
                "repository": "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1c",
                "worktree": holding_worktree,
                "run": run
            },
            "at": "2026-08-23T17:34:54.123Z",
            "projection_generation": 1,
            "op": "claim",
            "reservation_id": reservation_id,
            "scopes": [{"path": "src", "kind": "tree"}],
            "source": {"kind": "explicit"},
            "purpose": {"kind": "not_provided_by_caller"},
            "trunk_at_claim": "1111111111111111111111111111111111111111",
            "head_snapshot": {
                "kind": "branch", "full_ref": "refs/heads/phase",
                "head": "2222222222222222222222222222222222222222"
            },
            "phase_start_head": "1111111111111111111111111111111111111111",
            "worktree_root": directory.path().canonicalize().expect("root should canonicalize"),
            "worktree_administrative_locator": ".",
            "authorization": {"kind": "no_conflict"},
            "coordination_identity_provenance": "presented"
        }))
        .expect("claim should decode");
        let active =
            crate::reservation::RetainedReservationSet::replay(std::slice::from_ref(&claim))
                .expect("active claim should replay");
        let mut checkpoint = serde_json::to_value(&claim).expect("claim should serialize");
        checkpoint["op"] = serde_json::json!("checkpoint");
        checkpoint["projection_generation"] = serde_json::json!(2);
        checkpoint["protected_tip"] = serde_json::json!("2222222222222222222222222222222222222222");
        checkpoint["trunk_snapshot"] =
            serde_json::json!("1111111111111111111111111111111111111111");
        let checkpoint = serde_json::from_value(checkpoint).expect("checkpoint should decode");
        let inactive = crate::reservation::RetainedReservationSet::replay(&[claim, checkpoint])
            .expect("checkpointed claim should replay");
        (active, inactive)
    }

    /// Only `CARGO_BERTH_RUN` presents a run to the occupancy rule's acting side.
    ///
    /// The other three authorization sources are not merely uninteresting here --- each is a
    /// reason the rule must not fire. A session mapping and a marker both require an active
    /// reservation of their own run in this worktree, which this same rule stops a second run
    /// from acquiring, so asking about them would refuse a run for holding the very thing that
    /// authorized it. `Unidentified` carries a run this process issued to stand in for a caller
    /// that named none, and post-commit drift first-touches under exactly that, so refusing it
    /// refuses the engine's own work.
    ///
    /// This pins the constructor rather than a variant match at a call site, which is the whole
    /// change: the three sites that ask the occupancy question now read their acting side from
    /// here, and a fourth cannot obtain one any other way --- the field is private and the only
    /// other constructor is the `--run` argument.
    #[test]
    fn only_an_environment_authorization_presents_a_run_for_the_occupancy_rule() {
        let coordination_run_id = CoordinationRunId::new();
        let worktree_id = WorktreeId::new();

        assert_eq!(
            PresentedCoordinationRun::from_edit_authorization(EditAuthorization::Environment {
                coordination_run_id,
                worktree_id,
            })
            .map(PresentedCoordinationRun::coordination_run_id),
            Some(coordination_run_id)
        );
        for unpresented in [
            EditAuthorization::Session {
                coordination_run_id,
                reservation_id: ReservationId::new(),
                worktree_id,
            },
            EditAuthorization::Marker {
                coordination_run_id,
                worktree_id,
            },
            EditAuthorization::Unidentified,
        ] {
            assert!(
                PresentedCoordinationRun::from_edit_authorization(unpresented).is_none(),
                "{unpresented:?} must not reach the occupancy question"
            );
        }
        assert_eq!(
            PresentedCoordinationRun::from_run_argument(coordination_run_id).coordination_run_id(),
            coordination_run_id
        );
    }

    #[test]
    fn recovery_domain_rejects_empty_commands_and_action_sets() {
        assert!(RecoveryCommandLine::try_from(Vec::<OsString>::new()).is_err());
        assert!(RunnableRecoveryCommandLine::try_from(Vec::<String>::new()).is_err());
        assert!(CoordinationIdentityRecoveryActions::try_from(Vec::new()).is_err());
    }

    #[test]
    fn scope_recovery_preserves_the_absolute_process_executable() {
        let process_arguments =
            ["/opt/berth tools/cargo-berth", "check", "src/lib.rs"].map(OsString::from);
        let command = RecoveryCommandLine::scope_command(
            process_arguments.into_iter(),
            "check",
            vec!["--json".into()],
            &[PathBuf::from("src/lib.rs")],
        );

        assert_eq!(
            command.render().as_deref(),
            Some("'/opt/berth tools/cargo-berth' check --json --path src/lib.rs")
        );
    }

    #[test]
    fn recovery_action_serializes_complete_argv_and_canonical_cwd() {
        let cwd: CanonicalWorktreeRoot = std::env::current_dir()
            .expect("current directory should resolve")
            .to_str()
            .expect("current directory should be UTF-8")
            .parse()
            .expect("current directory should be canonical");
        let expected_rendering = format!(
            "cd {} && cargo-berth identity clear-session --json",
            shell_quote(&cwd.to_string())
        );
        let coordination_identity_recovery_action =
            CoordinationIdentityRecoveryAction::ClearSessionMapping {
                argv: RunnableRecoveryCommandLine::clear_session_mapping(),
                cwd,
            };
        let serialized = serde_json::to_value(&coordination_identity_recovery_action)
            .expect("recovery action should serialize");

        assert_eq!(serialized["kind"], "clear_session_mapping");
        assert_eq!(
            serialized["argv"],
            Value::from(vec!["cargo-berth", "identity", "clear-session", "--json"])
        );
        assert!(
            serialized["cwd"]
                .as_str()
                .is_some_and(|cwd| cwd.starts_with('/'))
        );
        assert_eq!(
            coordination_identity_recovery_action.to_string(),
            expected_rendering
        );
    }

    #[test]
    fn recovery_shell_tokens_leave_safe_text_bare_and_escape_apostrophes() {
        assert_eq!(shell_quote("cargo-berth"), "cargo-berth");
        assert_eq!(shell_quote("--json"), "--json");
        assert_eq!(shell_quote("holder's checkout"), "'holder'\\''s checkout'");
        assert_eq!(shell_quote(""), "''");
    }

    #[test]
    fn a_mismatch_names_the_check_that_failed() {
        let root = current_root();
        for (issuing_work, ending) in [
            (IssuingWorktreeWork::NotRead, "No state changed.".to_owned()),
            (
                IssuingWorktreeWork::UncheckedFiles,
                format!(
                    "\nBerth could not check the changed files in {root}. They can be files that no active claim covers."
                ),
            ),
            (
                IssuingWorktreeWork::UncheckedCommits,
                format!(
                    "\nBerth could not check the commits in {root}. They can be work that no checkpoint records."
                ),
            ),
        ] {
            let rejection = mismatch_rejection(root.clone(), Vec::new(), issuing_work);
            assert!(rejection.leaves_work_unchecked(), "{rejection}");
            assert!(rejection.to_string().ends_with(&ending), "{rejection}");
        }
    }

    #[test]
    fn non_text_process_arguments_omit_the_rerun_action() {
        let command = RecoveryCommandLine::try_from(vec![
            OsString::from("cargo-berth"),
            OsString::from_vec(vec![b'f', 0x80]),
        ])
        .expect("non-empty recovery command should construct");
        let cwd = current_root();

        assert!(command.runnable_arguments().is_err());
        let recovery_actions = user_command_mismatch_recovery_actions(&command, &cwd);
        assert_eq!(
            recovery_actions,
            [] as [SessionWorktreeMismatchRecoveryAction; 0]
        );
        let diagnostic =
            mismatch_rejection(cwd, recovery_actions, IssuingWorktreeWork::NotRead).to_string();
        assert!(diagnostic.contains("run the original command in the holding folder"));
        assert!(diagnostic.contains("phase_reservation.py claim"));
        assert!(!diagnostic.contains("clear-session"));
        assert!(!diagnostic.contains("CARGO_BERTH_SESSION_ID"));
        assert!(diagnostic.ends_with("No state changed."));
    }

    fn newest_commits(count: usize) -> WarningCommits {
        let id = |n: usize| {
            format!("{n:0<40}")
                .parse::<GitObjectId>()
                .expect("valid object ID")
        };
        WarningCommits {
            newest: id(count),
            older:  (1..count).rev().map(id).collect(),
            extent: if count == HEAD_COMMIT_LIMIT {
                CommitListExtent::AtLimit
            } else {
                CommitListExtent::Complete
            },
        }
    }

    #[test]
    fn a_repeated_mismatch_adds_no_reason_to_new_deferred_maintenance() {
        let directory = TempDir::new().expect("a scratch ledger");
        let rejection = mismatch_rejection(
            current_root(),
            Vec::new(),
            IssuingWorktreeWork::Commits(UnrecordedCommits::Ordinary(newest_commits(1))),
        );
        let output = OutputEnvelope::coordination_identity_rejected(
            CommandVerb::Drift,
            CoordinationIdentityRejection::SessionWorktreeMismatch(Box::new(rejection)),
        );
        let first_new_line = |output: &OutputEnvelope| {
            let PostToolUseRendering::Feedback { detail, .. } = output
                .post_tool_use_rendering()
                .expect("a mismatch needs no incursions")
            else {
                return None;
            };
            match hook::tell_repository_once(directory.path(), &detail) {
                UntoldDetail::NothingNew => None,
                UntoldDetail::Untold(lines) => Some(lines.first_line),
            }
        };
        let first = first_new_line(&output).expect("the mismatch is new");
        assert_eq!(output.mismatch_reasons(first).len(), 1);
        let notice = DeferredMaintenance::CommitRefs(vec!["Maintenance must wait.".to_owned()]);
        let deferred =
            output.with_retention_maintenance(&RetentionMaintenance::Deferred(Box::new(notice)));
        let next = first_new_line(&deferred).expect("only the maintenance notice is new");
        assert_eq!(deferred.mismatch_reasons(next), Vec::<String>::new());
    }

    #[test]
    fn a_folder_with_a_line_break_keeps_the_commit_reason_on_one_line() {
        let root = "/first\nsecond".parse().expect("absolute folder");
        let rejection = mismatch_rejection(
            root,
            Vec::new(),
            IssuingWorktreeWork::UncheckedCoverage(HeadCommitRecord::Unknown),
        );
        assert!(
            rejection
                .to_string()
                .contains("changed files in /first\nsecond.")
        );
        let reasons = rejection.work_reasons();
        assert_eq!(reasons.len(), 1);
        assert_eq!(reasons[0].lines().count(), 1);
        assert!(reasons[0].contains(r"/first\nsecond"));
    }

    #[test]
    fn a_failed_commit_check_with_changed_files_only_explains_the_warning() {
        let root = current_root();
        let message = format!(
            "Berth could not check the commits in {}. They can be work that no checkpoint records.",
            root.to_string().escape_debug()
        );
        let rejection = mismatch_rejection(
            root,
            Vec::new(),
            IssuingWorktreeWork::ChangedFiles {
                unclaimed_files: vec!["local.rs".parse().expect("valid path")],
                covered_files:   Vec::new(),
                commits:         HeadCommitRecord::Unknown,
            },
        );
        assert!(rejection.leaves_work_unchecked());
        assert!(!rejection.to_string().contains(&message));
        assert_eq!(rejection.work_reasons(), vec![message]);
    }

    /// The names that a warning gives for `newest_commits(count)`.
    fn named_commits(count: usize) -> String {
        (1..=count)
            .rev()
            .take(MAXIMUM_NAMED_COMMITS)
            .map(|n| format!("{n:0<COMMIT_ID_CHARACTERS$}"))
            .collect::<Vec<_>>()
            .join(", ")
    }

    #[test]
    fn the_warning_names_three_commits_and_counts_the_rest() {
        assert_eq!(MAXIMUM_NAMED_COMMITS, 3);
        for count in [MAXIMUM_NAMED_COMMITS, MAXIMUM_NAMED_COMMITS + 2] {
            let line = commit_reason(&UnrecordedCommits::Ordinary(newest_commits(count)));
            let names = named_commits(count);
            let other = count - MAXIMUM_NAMED_COMMITS;
            let ending = if other == 0 {
                format!(": {names}.")
            } else {
                format!(": {names}, and {other} more.")
            };
            assert!(line.ends_with(&ending), "{line}");
            assert!(!line.contains("only the newest"), "{line}");
        }
    }

    #[test]
    fn the_warning_limits_the_count_to_the_commits_berth_read() {
        let line = commit_reason(&UnrecordedCommits::Ordinary(newest_commits(
            HEAD_COMMIT_LIMIT,
        )));
        let names = named_commits(HEAD_COMMIT_LIMIT);
        let other = HEAD_COMMIT_LIMIT - MAXIMUM_NAMED_COMMITS;
        assert!(
            line.ends_with(&format!(
                ": {names}, and {other} more. Berth read only the newest {HEAD_COMMIT_LIMIT} commits."
            )),
            "{line}"
        );
    }

    #[test]
    fn the_warning_does_not_judge_more_than_eight_merges() {
        let line = commit_reason(&UnrecordedCommits::UncheckedMerges(
            newest_commits(HEAD_COMMIT_LIMIT),
            SkippedMergeReason::TooManyMerges,
        ));
        let names = named_commits(HEAD_COMMIT_LIMIT);
        let other = HEAD_COMMIT_LIMIT - MAXIMUM_NAMED_COMMITS;
        assert!(line.ends_with(&format!(": {names}, and {other} more. Berth did not check the merge results because there were too many merges. Berth read only the newest {HEAD_COMMIT_LIMIT} commits.")), "{line}");
    }

    #[test]
    fn all_claims_share_the_limit_of_five_named_files() {
        assert_eq!(MAXIMUM_NAMED_COVERED_FILES, 5);
        let paths = (0..MAXIMUM_NAMED_COVERED_FILES + 2)
            .map(|index| format!("file-{index}"))
            .collect::<Vec<_>>();
        let changes = |paths: &[String]| ClaimedChanges {
            reservation_id: ReservationId::new(),
            phase:          ClaimPhase::Unnamed,
            files:          paths
                .iter()
                .map(|path| path.parse().expect("valid path"))
                .collect(),
        };
        let split = MAXIMUM_NAMED_COVERED_FILES - 2;
        for count in [MAXIMUM_NAMED_COVERED_FILES, paths.len()] {
            let last = count.min(MAXIMUM_NAMED_COVERED_FILES + 1);
            let mut claims = vec![changes(&paths[..split]), changes(&paths[split..last])];
            if last < count {
                claims.push(changes(&paths[last..count]));
            }
            let lines = covered_reasons(&claims);
            let other = count - MAXIMUM_NAMED_COVERED_FILES;
            assert_eq!(lines.len(), 2 + usize::from(other > 0));
            assert!(
                lines[0]
                    .ends_with("covers these changed files: \"file-0\", \"file-1\", \"file-2\".")
            );
            assert!(lines[1].ends_with("covers these changed files: \"file-3\", \"file-4\"."));
            if other > 0 {
                assert_eq!(
                    lines[2],
                    format!("Active claims cover {other} more changed files.")
                );
            }
        }
    }

    #[test]
    fn a_mismatch_names_a_limited_number_of_changed_files() {
        let paths = (0..MAXIMUM_NAMED_UNCLAIMED_FILES + 2)
            .map(|index| format!("many/{index:02}.rs"))
            .collect::<Vec<_>>();
        let named = paths[..MAXIMUM_NAMED_UNCLAIMED_FILES]
            .iter()
            .map(|path| format!("{path:?}"))
            .collect::<Vec<_>>()
            .join(", ");
        for (count, ending) in [
            (MAXIMUM_NAMED_UNCLAIMED_FILES, "."),
            (MAXIMUM_NAMED_UNCLAIMED_FILES + 2, ", and 2 more."),
        ] {
            let unclaimed_files = paths[..count]
                .iter()
                .map(|path| path.parse().expect("parse the changed path"))
                .collect();
            let root = current_root();
            let line =
                format!("\nNo active claim in {root} covers these changed files: {named}{ending}");

            let message = mismatch_rejection(
                root,
                Vec::new(),
                IssuingWorktreeWork::ChangedFiles {
                    unclaimed_files,
                    covered_files: Vec::new(),
                    commits: HeadCommitRecord::Complete,
                },
            )
            .to_string();

            assert!(message.ends_with(&line), "{message}");
            // The literal value fixes the documented limit of 20 changed files on purpose.
            assert_eq!(message.matches("\"many/").count(), 20, "{message}");
        }
    }

    /// The trunk gate of Git states this text.
    #[test]
    fn a_mismatch_names_the_cause_that_stops_the_read_of_the_earlier_claims() {
        const UNKNOWN_CLAIM: &str =
            "so it does not know if this session has a claim in the issuing folder. ";
        const REPEAT: &str = "For work in the issuing folder, run the same command again";
        let blocked = EarlierClaimsNotRead::Blocked {
            diagnostic: "Cannot read the journal at /ledger: denied".to_owned(),
        };
        for (not_read, cause) in [
            (EarlierClaimsNotRead::Unfinished, ""),
            (
                blocked,
                "The read of these claims stopped: Cannot read the journal at /ledger: denied. Repair the cause. ",
            ),
        ] {
            let mut rejection =
                mismatch_rejection(current_root(), Vec::new(), IssuingWorktreeWork::NotRead);
            rejection.retry = MismatchRetry::EarlierClaimsNotRead(not_read);
            let message = rejection.to_string();
            let expected = format!("{UNKNOWN_CLAIM}{cause}{REPEAT}");
            assert!(message.contains(&expected), "{message}");
        }
    }

    fn current_root() -> CanonicalWorktreeRoot {
        std::env::current_dir()
            .expect("current directory should resolve")
            .to_str()
            .expect("current directory should be UTF-8")
            .parse()
            .expect("current directory should be canonical")
    }

    fn mismatch_rejection(
        root: CanonicalWorktreeRoot,
        recovery_actions: Vec<SessionWorktreeMismatchRecoveryAction>,
        issuing_work: IssuingWorktreeWork,
    ) -> SessionWorktreeMismatchRejection {
        SessionWorktreeMismatchRejection {
            coordination_run_id: CoordinationRunId::new(),
            reservation_id: ReservationId::new(),
            holding_worktree_id: WorktreeId::new(),
            issuing_worktree_id: WorktreeId::new(),
            holding_root: root.clone(),
            issuing_root: root,
            recovery_actions,
            issuing_session: None,
            other_session: None,
            retry: MismatchRetry::HoldingFolder,
            issuing_work,
        }
    }
}
