//! Raw `PreToolUse` payload parsing and edit authorization.

use std::ffi::OsString;
use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::fs;
use std::io::Read;
use std::io::Write;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;
use std::process::ExitCode;

use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;

use super::constants::SAVED_STATE_PREPARATION_MESSAGE;
use super::context_notice;
use super::context_notice::HarnessContinuationStatement;
use super::process_binding::HarnessSessionIdentityAvailability;
use super::process_binding::HookWorkingDirectorySelection;
use crate::coordination_identity::RecoveryCommandLine;
use crate::exit::BerthExit;
use crate::gate::permit;
use crate::gate::permit::EnvironmentBypassRetentionOutcome;
use crate::ledger;
use crate::ledger::AncestorCanonicalizationError;
use crate::ledger::BypassedAction;
use crate::ledger::GitFileLocation;
use crate::ledger::Ledger;
use crate::ledger::LedgerError;
use crate::ledger::ScopeKind;
use crate::ledger::WorktreeContext;
use crate::ledger::engine;
use crate::ledger::engine::HookPreparation;
use crate::output::LEDGER_UNREADABLE_FAIL_OPEN_MESSAGE;
use crate::output::OutputEnvelope;
use crate::presentation::EnvelopePresentation;
use crate::scope::DeclaredReservationScopeSet;
use crate::verb::check;
use crate::verb::check::CheckRequest;
use crate::verb::check::HeldFilePolicy;
use crate::verb::claim::CheckReservationSelection;

const BLOCKING_EXIT_CODE: u8 = 2;
const HOOK_EVENT_NAME: &str = "PreToolUse";
const AUTHORIZED_SYSTEM_MESSAGE: &str =
    "cargo-berth authorized this edit and stated the detail below itself.";
const FAIL_OPEN_SYSTEM_MESSAGE: &str =
    "cargo-berth could not establish edit safety and stated the detail below itself.";
const BYPASSED_SYSTEM_MESSAGE: &str =
    "cargo-berth was bypassed for this edit and stated the detail below itself.";

/// Serde-only representation of one raw harness payload.
#[derive(Deserialize)]
struct PreToolUsePayloadBoundary {
    tool_name:  Option<String>,
    tool_input: Option<PreToolUseToolInputBoundary>,
    cwd:        Option<String>,
    session_id: Option<String>,
}

/// Serde-only representation of the supported edit-path fields.
#[derive(Deserialize)]
struct PreToolUseToolInputBoundary {
    file_path:     Option<String>,
    notebook_path: Option<String>,
}

/// Whether the raw payload requests one supported file-writing authorization.
enum PreToolUseEditAuthorizationRequest {
    /// A supported edit tool supplied the remaining typed request context.
    Requested(SupportedPreToolUseEditAuthorizationRequest),
    /// The payload omitted a supported file-writing tool request.
    NotRequested { reason: String },
}

/// The typed context carried by one supported edit-authorization request.
struct SupportedPreToolUseEditAuthorizationRequest {
    payload_edit_target:             PayloadEditTarget,
    working_directory_selection:     HookWorkingDirectorySelection,
    harness_session_id_availability: HarnessSessionIdentityAvailability,
}

/// The edit path one supported request named, before repository resolution.
enum PayloadEditTarget {
    /// The payload named a path that still needs repository resolution.
    Named(PathBuf),
    /// The payload did not name a usable path for its edit request.
    NotNamed { reason: String },
}

/// Where the hook placed a named edit target relative to the coordination domain.
enum ResolvedEditTarget {
    /// The named path belongs to the repository selected by the hook working directory.
    WithinRepository {
        repository_root:          PathBuf,
        repository_relative_path: String,
    },
    /// Only cargo-berth commands can write the ledger.
    Ledger(PathBuf),
    /// The resolved file needs no reservation.
    OutsideCoordinationDomain,
    /// The hook could not establish where the named path sits, so it refuses the edit.
    Unresolved { reason: String },
}

/// A raw payload could not be converted into the semantic hook request.
enum PreToolUsePayloadParseError {
    /// Serde could not read the expected payload object and boundary field types.
    ///
    /// A payload whose `cwd` or `session_id` is present but not a string lands here and
    /// refuses the edit. The shell hook this verb replaces coerced such a value to an
    /// empty string and continued; that coercion is deliberately not restored. A safety
    /// gate that cannot understand its input must refuse rather than proceed on a coerced
    /// value, because an empty `cwd` silently selects a different repository and an empty
    /// `session_id` silently selects a different session's reservations.
    InvalidPayload,
}

impl Display for PreToolUsePayloadParseError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPayload => formatter.write_str(
                "stdin was invalid JSON or did not contain the expected PreToolUse fields",
            ),
        }
    }
}

impl PreToolUseEditAuthorizationRequest {
    fn from_value(value: &Value) -> Result<Self, PreToolUsePayloadParseError> {
        let boundary = serde_json::from_value::<PreToolUsePayloadBoundary>(value.clone())
            .map_err(|_| PreToolUsePayloadParseError::InvalidPayload)?;
        let Some(tool_name) = boundary.tool_name else {
            return Ok(Self::NotRequested {
                reason: "stdin did not name a supported file-writing tool".to_owned(),
            });
        };
        if !matches!(tool_name.as_str(), "Edit" | "Write" | "NotebookEdit") {
            return Ok(Self::NotRequested {
                reason: format!("unsupported tool_name {tool_name}"),
            });
        }
        Ok(Self::Requested(
            SupportedPreToolUseEditAuthorizationRequest {
                payload_edit_target:             PayloadEditTarget::from_boundary(
                    &tool_name,
                    boundary.tool_input,
                ),
                working_directory_selection:     HookWorkingDirectorySelection::from_boundary(
                    boundary.cwd,
                ),
                harness_session_id_availability: HarnessSessionIdentityAvailability::from_boundary(
                    boundary.session_id,
                ),
            },
        ))
    }
}

impl PayloadEditTarget {
    fn from_boundary(tool_name: &str, tool_input: Option<PreToolUseToolInputBoundary>) -> Self {
        let Some(tool_input) = tool_input else {
            return Self::NotNamed {
                reason: format!("{tool_name} did not supply tool_input"),
            };
        };
        let (path_field, edit_path) = match tool_name {
            "Edit" | "Write" => ("file_path", tool_input.file_path),
            "NotebookEdit" => ("notebook_path", tool_input.notebook_path),
            _ => {
                return Self::NotNamed {
                    reason: "the supported edit request lost its path field".to_owned(),
                };
            },
        };
        edit_path
            .filter(|edit_path| !edit_path.is_empty())
            .map_or_else(
                || Self::NotNamed {
                    reason: format!("{tool_name} requires a non-empty tool_input.{path_field}"),
                },
                |edit_path| Self::Named(PathBuf::from(edit_path)),
            )
    }

    fn resolve(
        self,
        hook_working_directory_selection: &HookWorkingDirectorySelection,
    ) -> ResolvedEditTarget {
        match self {
            Self::Named(edit_path) => {
                resolve_named_edit_target(&edit_path, hook_working_directory_selection)
            },
            Self::NotNamed { reason } => ResolvedEditTarget::Unresolved { reason },
        }
    }
}

/// Read and execute one raw `PreToolUse` edit-authorization payload.
///
/// `CARGO_BERTH_BYPASS=1` is honored before the payload is read or any ledger state is
/// touched, so an engine that cannot finish a check is never the thing standing between a
/// user and a write. The bypass is still audited, through the journal when it accepts
/// the event and through a pending marker otherwise.
pub(crate) fn execute() -> ExitCode {
    if permit::environment_bypass_requested() {
        Ledger::skip_hook_waits();
        return render_environment_bypass();
    }
    Ledger::limit_edit_hook_waits();
    let request = match read_request() {
        Ok(request) => request,
        Err(error) => return refuse(&error.to_string()),
    };
    let SupportedPreToolUseEditAuthorizationRequest {
        payload_edit_target,
        working_directory_selection,
        harness_session_id_availability,
    } = match request {
        PreToolUseEditAuthorizationRequest::Requested(request) => request,
        PreToolUseEditAuthorizationRequest::NotRequested { reason } => return refuse(&reason),
    };
    let (repository_root, repository_relative_path) = match payload_edit_target
        .resolve(&working_directory_selection)
    {
        ResolvedEditTarget::WithinRepository {
            repository_root,
            repository_relative_path,
        } => (repository_root, repository_relative_path),
        ResolvedEditTarget::OutsideCoordinationDomain => return ExitCode::SUCCESS,
        ResolvedEditTarget::Ledger(path) => {
            write_stderr_line(&format!(
                "cargo-berth refused the edit to {}. cargo-berth writes these files itself. Use cargo-berth commands.",
                path.display()
            ));
            return ExitCode::from(BLOCKING_EXIT_CODE);
        },
        ResolvedEditTarget::Unresolved { reason } => return refuse(&reason),
    };
    if let Err(error) = std::env::set_current_dir(&repository_root) {
        return refuse(&format!(
            "cannot enter repository working directory {}: {error}",
            repository_root.display(),
        ));
    }
    // `check::execute` reports a worktree that `discover` cannot read.
    if let Ok(context) = WorktreeContext::discover(&repository_root)
        && matches!(engine::prepare_for_hook(&context), HookPreparation::Stopped)
    {
        return refuse_during_preparation();
    }
    harness_session_id_availability.select_for_current_process();
    let recovery_command_line = match check_recovery_command_line(&repository_relative_path) {
        Ok(recovery_command_line) => recovery_command_line,
        Err(reason) => return refuse(&reason),
    };
    let check_request = match check_request(&repository_relative_path) {
        Ok(check_request) => check_request,
        Err(reason) => return refuse(&reason),
    };
    let output_envelope = check::execute(check_request, &recovery_command_line);
    // The envelope reports the stopped load as an unreadable ledger, which permits the edit.
    if Ledger::has_stopped_hook() {
        return refuse_during_preparation();
    }
    render_pre_tool_use_answer(&output_envelope, &repository_relative_path)
}

fn read_request() -> Result<PreToolUseEditAuthorizationRequest, PreToolUsePayloadParseError> {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .map_err(|_| PreToolUsePayloadParseError::InvalidPayload)?;
    let value = serde_json::from_str::<Value>(&input)
        .map_err(|_| PreToolUsePayloadParseError::InvalidPayload)?;
    PreToolUseEditAuthorizationRequest::from_value(&value)
}

#[expect(
    clippy::unnecessary_debug_formatting,
    reason = "Keep quotes, escaped control characters, and invalid Unicode in path diagnostics."
)]
fn quoted_hook_path(path: &Path) -> String { format!("{path:?}") }

/// Place one named edit path in the repository selected by the hook working directory.
fn resolve_named_edit_target(
    edit_path: &Path,
    working_directory: &HookWorkingDirectorySelection,
) -> ResolvedEditTarget {
    if !edit_path.is_absolute() {
        return ResolvedEditTarget::Unresolved {
            reason: format!(
                "the edit target {} must be an absolute path",
                quoted_hook_path(edit_path)
            ),
        };
    }
    let working_directory = match working_directory.resolve() {
        Ok(directory) => directory,
        Err(error) => {
            return ResolvedEditTarget::Unresolved {
                reason: format!(
                    "cannot read the hook process working directory for {}: {error}",
                    quoted_hook_path(edit_path)
                ),
            };
        },
    };
    let Ok(normalized_working_directory) = ledger::normalize_absolute_path(&working_directory)
    else {
        return ResolvedEditTarget::Unresolved {
            reason: format!(
                "the hook working directory {} must be an absolute path",
                quoted_hook_path(&working_directory)
            ),
        };
    };
    let worktree_context = match WorktreeContext::discover(&normalized_working_directory) {
        Ok(worktree_context) => worktree_context,
        Err(LedgerError::RepositoryNotFound(_)) => {
            return ResolvedEditTarget::OutsideCoordinationDomain;
        },
        Err(error) => {
            return ResolvedEditTarget::Unresolved {
                reason: format!(
                    "cannot read the repository for hook working directory {}: {error}",
                    quoted_hook_path(&working_directory)
                ),
            };
        },
    };
    place_in_repository(edit_path, &worktree_context, &normalized_working_directory)
}

/// The repository the hook resolved, in the filesystem's namespace and the payload's.
///
/// A payload names paths in whatever namespace the harness runs in, which need not be the
/// canonical one the repository root is discovered in: on macOS a worktree under `/tmp` is
/// discovered as `/private/tmp/...`. Keeping both lets an edit be placed by canonical
/// identity first and still be recognized as in-repository when canonicalization escapes.
struct CoordinationDomain {
    repository_root:                     PathBuf,
    payload_working_directory:           PathBuf,
    working_directory_within_repository: WorkingDirectoryPlacement,
}

/// Whether the hook working directory could be placed inside its own repository root.
enum WorkingDirectoryPlacement {
    /// The working directory is this path relative to the repository root.
    WithinRepository(PathBuf),
    /// The working directory could not be expressed relative to the repository root.
    Unplaceable,
}

impl CoordinationDomain {
    fn around(repository_root: &Path, payload_working_directory: &Path) -> Self {
        let working_directory_within_repository = fs::canonicalize(payload_working_directory)
            .ok()
            .and_then(|canonical_working_directory| {
                canonical_working_directory
                    .strip_prefix(repository_root)
                    .map(Path::to_path_buf)
                    .ok()
            })
            .map_or(
                WorkingDirectoryPlacement::Unplaceable,
                WorkingDirectoryPlacement::WithinRepository,
            );
        Self {
            repository_root: repository_root.to_path_buf(),
            payload_working_directory: payload_working_directory.to_path_buf(),
            working_directory_within_repository,
        }
    }
}

/// Decide whether one payload-named edit path lies inside the resolved coordination domain.
///
/// The path arrives exactly as the payload named it, `..` components included, because only
/// the filesystem can say what a `..` means: `alias/../held.rs` is `held.rs` when `alias` is
/// a real directory and something else entirely when `alias` is a symlink, so collapsing it
/// textually would coordinate a name no write ever reaches.
///
/// Canonical placement runs first so a file reached through a symlink keeps the single
/// coordination identity it has always had. Only when canonicalization lands outside the
/// repository does the payload-namespace comparison run: a symlinked directory inside the
/// worktree that points elsewhere is still an edit inside this worktree, and letting it
/// skip the gate is the regression this ordering exists to prevent.
fn place_in_repository(
    payload_edit_path: &Path,
    worktree_context: &WorktreeContext,
    working_directory: &Path,
) -> ResolvedEditTarget {
    let resolved_edit_path =
        match ledger::canonicalize_through_nearest_existing_ancestor(payload_edit_path) {
            Ok(resolved_edit_path) => resolved_edit_path,
            Err(error) => {
                return ResolvedEditTarget::Unresolved {
                    reason: edit_ancestor_failure(payload_edit_path, &error),
                };
            },
        };
    let repository_root = worktree_context.repository_root();
    let Ok(relative_path) = resolved_edit_path.strip_prefix(repository_root) else {
        return place_within_payload_namespace(
            payload_edit_path,
            &CoordinationDomain::around(repository_root, working_directory),
        );
    };
    match worktree_context.git_file_location(&resolved_edit_path) {
        GitFileLocation::Worktree => {
            repository_relative_edit_target(repository_root, relative_path)
        },
        GitFileLocation::Metadata => ResolvedEditTarget::OutsideCoordinationDomain,
        GitFileLocation::Ledger => ResolvedEditTarget::Ledger(relative_path.to_owned()),
    }
}

fn edit_ancestor_failure(path: &Path, error: &AncestorCanonicalizationError) -> String {
    let (operation, cause) = match error {
        AncestorCanonicalizationError::NoExistingAncestor(cause) => {
            ("find an existing ancestor", cause)
        },
        AncestorCanonicalizationError::AncestorUnavailable(cause) => {
            ("resolve the nearest existing ancestor", cause)
        },
    };
    format!(
        "cannot {operation} of edit target {}: {cause}",
        quoted_hook_path(path)
    )
}

/// Place an edit path that escaped the repository when canonicalized, using payload names.
fn place_within_payload_namespace(
    payload_edit_path: &Path,
    coordination_domain: &CoordinationDomain,
) -> ResolvedEditTarget {
    let WorkingDirectoryPlacement::WithinRepository(working_directory_within_repository) =
        &coordination_domain.working_directory_within_repository
    else {
        return ResolvedEditTarget::OutsideCoordinationDomain;
    };
    let Ok(working_directory_relative_path) =
        payload_edit_path.strip_prefix(&coordination_domain.payload_working_directory)
    else {
        return ResolvedEditTarget::OutsideCoordinationDomain;
    };
    let WorktreeRelativeEditName::NamesOneWorktreeFile(working_directory_relative_path) =
        WorktreeRelativeEditName::from_payload_name(working_directory_relative_path)
    else {
        return ResolvedEditTarget::OutsideCoordinationDomain;
    };
    repository_relative_edit_target(
        &coordination_domain.repository_root,
        &working_directory_within_repository.join(working_directory_relative_path),
    )
}

/// Whether the name a payload gave an edit is one a single worktree file answers to.
enum WorktreeRelativeEditName {
    /// Every component names one directory entry, so this name reaches one worktree file.
    NamesOneWorktreeFile(PathBuf),
    /// A `..` component sends the name somewhere the filesystem already placed outside the
    /// repository, so no worktree file answers to it and no scope may be formed from it.
    NamesNoWorktreeFile,
}

impl WorktreeRelativeEditName {
    /// Rebuild a payload-named relative path from the components a worktree file can have.
    ///
    /// The result is assembled only from `Component::Normal`, so it carries no `..` by
    /// construction. That matters twice over: a `..` reaching this point means canonicalization
    /// already placed the write outside the repository, and a scope carrying one would name a
    /// file the write never touches while refusing a peer who really is editing it.
    fn from_payload_name(payload_relative_path: &Path) -> Self {
        let mut worktree_relative_name = PathBuf::new();
        for component in payload_relative_path.components() {
            match component {
                Component::Normal(component) => worktree_relative_name.push(component),
                Component::CurDir => {},
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Self::NamesNoWorktreeFile;
                },
            }
        }
        Self::NamesOneWorktreeFile(worktree_relative_name)
    }
}

/// Convert a repository-relative path into the outcome the check request needs.
fn repository_relative_edit_target(
    repository_root: &Path,
    repository_relative_path: &Path,
) -> ResolvedEditTarget {
    if repository_relative_path.as_os_str().is_empty() {
        return ResolvedEditTarget::OutsideCoordinationDomain;
    }
    let Some(repository_relative_path) = repository_relative_path.to_str() else {
        return ResolvedEditTarget::Unresolved {
            reason: format!(
                "the repository-relative edit target {} must be valid Unicode",
                quoted_hook_path(repository_relative_path)
            ),
        };
    };
    ResolvedEditTarget::WithinRepository {
        repository_root:          repository_root.to_path_buf(),
        repository_relative_path: repository_relative_path.to_owned(),
    }
}

fn check_request(repository_relative_path: &str) -> Result<CheckRequest, String> {
    DeclaredReservationScopeSet::parse(
        vec![PathBuf::from(format!("file:{repository_relative_path}"))],
        ScopeKind::File,
    )
    .map(|declared_reservation_scope_set| CheckRequest {
        held_file_policy:      HeldFilePolicy::CheckConflicts,
        declared_scopes:       declared_reservation_scope_set,
        reservation_selection: CheckReservationSelection::EditHook,
    })
    .map_err(|error| error.to_string())
}

fn check_recovery_command_line(
    repository_relative_path: &str,
) -> Result<RecoveryCommandLine, String> {
    RecoveryCommandLine::try_from(vec![
        OsString::from("cargo-berth"),
        OsString::from("check"),
        OsString::from("--json"),
        OsString::from("--path"),
        OsString::from(format!("file:{repository_relative_path}")),
    ])
    .map_err(|error| error.to_string())
}

fn refuse(reason: &str) -> ExitCode {
    refuse_hook_request(reason);
    ExitCode::from(BLOCKING_EXIT_CODE)
}

/// Refuse an edit because another process still prepares the ledger or its saved state.
fn refuse_during_preparation() -> ExitCode {
    write_stderr_line(SAVED_STATE_PREPARATION_MESSAGE);
    ExitCode::from(BLOCKING_EXIT_CODE)
}

fn render_environment_bypass() -> ExitCode {
    let retention = std::env::current_dir().map_or_else(
        |error| EnvironmentBypassRetentionOutcome::Unrecorded {
            cause: format!("Cannot read the hook process working directory: {error}"),
        },
        |invocation_directory| {
            permit::record_environment_bypass(&invocation_directory, BypassedAction::Editing)
        },
    );
    let audit = match retention {
        EnvironmentBypassRetentionOutcome::Journalled => {
            "The journal records the bypass.".to_owned()
        },
        EnvironmentBypassRetentionOutcome::PendingMarker => {
            "A pending-bypass marker records it for the next journal write.".to_owned()
        },
        EnvironmentBypassRetentionOutcome::Unenrolled => {
            "The repository has no enrollment, so cargo-berth recorded nothing.".to_owned()
        },
        EnvironmentBypassRetentionOutcome::Unrecorded { cause } => format!(
            "Cargo-berth could not record the bypass. {cause}. Restore repository write access, then rerun cargo-berth init."
        ),
    };
    write_environment_bypass(&format!(
        "CARGO_BERTH_BYPASS=1 allowed this write without a check. {audit}"
    ))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct EnvironmentBypass<'detail> {
    system_message:       &'static str,
    hook_specific_output: EnvironmentBypassDetail<'detail>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct EnvironmentBypassDetail<'detail> {
    hook_event_name:            &'static str,
    permission_decision:        &'static str,
    permission_decision_reason: &'detail str,
}

/// Map one engine check answer onto the Claude `PreToolUse` hook protocol.
fn render_pre_tool_use_answer(output_envelope: &OutputEnvelope, path: &str) -> ExitCode {
    match output_envelope.exit_code() {
        BerthExit::Clear | BerthExit::LedgerUnreadable => {
            if let Some((system_message, detail)) = edit_notice(output_envelope) {
                context_notice::write_context_notice(
                    HOOK_EVENT_NAME,
                    &HarnessContinuationStatement::Omitted,
                    system_message,
                    &detail,
                );
            }
            ExitCode::SUCCESS
        },
        BerthExit::BlockedByOverlap
        | BerthExit::BlockedByOrdering
        | BerthExit::UsageError
        | BerthExit::BlockedByContention
        | BerthExit::TerminalViewFailed
        | BerthExit::ReservationOpen
        | BerthExit::ReservationUnjudged => {
            let exit = render_refusal(&output_envelope.presentation());
            let recovery = output_envelope.edit_hook_ambiguity_recovery(path);
            if !recovery.is_empty() {
                write_stderr_line(&recovery);
            }
            exit
        },
    }
}

fn edit_notice(output_envelope: &OutputEnvelope) -> Option<(&'static str, String)> {
    let exit = output_envelope.exit_code();
    match output_envelope.presentation() {
        EnvelopePresentation::RenderedBlocks { blocks } => {
            let system_message = if exit == BerthExit::LedgerUnreadable {
                FAIL_OPEN_SYSTEM_MESSAGE
            } else {
                AUTHORIZED_SYSTEM_MESSAGE
            };
            Some((
                system_message,
                context_notice::render_blocks(blocks.as_slice()),
            ))
        },
        EnvelopePresentation::NotProvided if exit == BerthExit::LedgerUnreadable => Some((
            LEDGER_UNREADABLE_FAIL_OPEN_MESSAGE,
            output_envelope.render_text(),
        )),
        EnvelopePresentation::NothingToShow | EnvelopePresentation::NotProvided => None,
    }
}

fn render_refusal(presentation: &EnvelopePresentation) -> ExitCode {
    match presentation {
        EnvelopePresentation::RenderedBlocks { blocks } => {
            write_stderr_line(&context_notice::render_blocks(blocks.as_slice()));
        },
        EnvelopePresentation::NothingToShow => refuse_hook_request(
            "the engine returned a blocking check answer marked as deliberate silence",
        ),
        EnvelopePresentation::NotProvided => refuse_hook_request(
            "the engine returned a blocking check answer without a presentation",
        ),
    }
    ExitCode::from(BLOCKING_EXIT_CODE)
}

fn write_environment_bypass(detail: &str) -> ExitCode {
    let notice = EnvironmentBypass {
        system_message:       BYPASSED_SYSTEM_MESSAGE,
        hook_specific_output: EnvironmentBypassDetail {
            hook_event_name:            HOOK_EVENT_NAME,
            permission_decision:        "allow",
            permission_decision_reason: detail,
        },
    };
    context_notice::publish(&notice);
    ExitCode::SUCCESS
}

fn refuse_hook_request(reason: &str) {
    write_stderr_line(&format!(
        "cargo-berth refused this edit hook request: {}. Correct the hook request. Run `cargo-berth hook pre-tool-use` with the corrected JSON on standard input.",
        reason.trim_end_matches('.')
    ));
}

fn write_stderr_line(detail: &str) {
    let mut standard_error = std::io::stderr().lock();
    std::mem::drop(standard_error.write_all(detail.as_bytes()));
    std::mem::drop(standard_error.write_all(b"\n"));
}

#[cfg(test)]
mod tests {
    use std::io::Error;
    use std::path::Path;

    use super::HOOK_EVENT_NAME;
    use super::HarnessContinuationStatement;
    use super::context_notice;
    use super::edit_ancestor_failure;
    use super::edit_notice;
    use crate::ledger::AncestorCanonicalizationError;
    use crate::output::CommandVerb;
    use crate::output::LEDGER_UNREADABLE_FAIL_OPEN_MESSAGE;
    use crate::output::OutputEnvelope;

    #[test]
    fn an_unreadable_ledger_without_blocks_gives_context_without_a_decision()
    -> Result<(), Box<dyn std::error::Error>> {
        // Init supplies an unreadable ledger without a hook presentation.
        let envelope =
            OutputEnvelope::ledger_unreadable(CommandVerb::Init, &Error::other("ledger"));
        let (summary, detail) = edit_notice(&envelope).ok_or("missing edit notice")?;
        let notice = serde_json::to_value(context_notice::notice(
            HOOK_EVENT_NAME,
            &HarnessContinuationStatement::Omitted,
            summary,
            &detail,
        ))?;
        let answer = &notice["hookSpecificOutput"];
        assert_eq!(notice["systemMessage"], LEDGER_UNREADABLE_FAIL_OPEN_MESSAGE);
        assert_eq!(answer["additionalContext"], envelope.render_text());
        assert!(answer.get("permissionDecision").is_none());
        assert!(answer.get("permissionDecisionReason").is_none());
        Ok(())
    }

    #[test]
    fn unavailable_edit_ancestor_names_the_path_and_filesystem_error() {
        let error = AncestorCanonicalizationError::AncestorUnavailable(Error::other(
            "ancestor disappeared",
        ));
        assert_eq!(
            edit_ancestor_failure(Path::new("/work/new/target.rs"), &error),
            "cannot resolve the nearest existing ancestor of edit target \"/work/new/target.rs\": ancestor disappeared"
        );
    }
}
