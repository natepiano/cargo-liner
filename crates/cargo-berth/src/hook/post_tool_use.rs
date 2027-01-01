//! Raw `PostToolUse` payload parsing and post-Bash drift reporting.
//!
//! A foreground Bash call has already completed by the time this event fires;
//! a background launch has no completed write to observe. Every
//! answer is notification or stop feedback rather than a permission gate. The
//! engine performs the drift comparison, reads the current state of the incursions
//! when the drift answer depends on it, and publishes one response object; the
//! harness is never asked to run a second command to complete an answer.

use std::ffi::OsString;
use std::io::Read;
use std::process::ExitCode;

use serde::Deserialize;
use serde_json::Value;

use super::PriorBaseline;
use super::constants::HOLDER_UNREAD_NOTICE_HEADING;
use super::constants::UNCOVERED_WORK_NOTICE_HEADING;
use super::constants::UNFINISHED_CHECK_DETAIL;
use super::constants::UNFINISHED_CHECK_SUMMARY;
use super::constants::UNSAVED_STATE_DETAIL;
use super::constants::UNSAVED_STATE_SUMMARY;
use super::context_notice;
use super::context_notice::HarnessContinuationStatement;
use super::process_binding::HarnessSessionIdentityAvailability;
use super::process_binding::HookWorkingDirectorySelection;
use super::process_binding::HookWorkingDirectoryUnavailable;
use super::quiet_answer::ObservedState;
use super::told_record::HookReader;
use super::told_record::UntoldDetail;
use crate::config::Enrollment;
use crate::constants::KEPT_WORK_SUMMARY;
use crate::coordination_identity::RecoveryCommandLine;
use crate::drift;
use crate::drift::DriftComparisonChoice;
use crate::drift::DriftRequest;
use crate::drift::DriftReservationSelection;
use crate::drift::ForeignHeldFiles;
use crate::drift::PostCommitWideningSelection;
use crate::feedback_effect::FeedbackEffect;
use crate::feedback_effect::StopCause;
use crate::kept_work;
use crate::ledger;
use crate::ledger::Ledger;
use crate::ledger::LedgerError;
use crate::ledger::WorktreeContext;
use crate::ledger::engine;
use crate::ledger::engine::HookPreparation;
use crate::output::DriftCheckEnd;
use crate::output::EngineAnswerOccasion;
use crate::output::OutputEnvelope;
use crate::output::PostToolUseRendering;
use crate::output::UndecidedIncursions;
use crate::pass_times::PassReason;
use crate::presentation;
use crate::reconcile;
use crate::reconcile::ReconciliationReport;
use crate::session;
use crate::told_incursion::ToldIncursions;

const HOOK_EVENT_NAME: &str = "PostToolUse";
const INVALID_PAYLOAD_SUMMARY: &str = "cargo-berth rejected an invalid PostToolUse payload.";
const INVALID_PAYLOAD_DETAIL: &str = "STOP: `cargo-berth hook post-tool-use` requires valid JSON, tool_name Bash, a session_id of 1 to 256 characters with no control characters, and a cwd that is a string when it is present. Run `cargo-berth drift --reservation <id> --json` by hand.";
const UNAVAILABLE_WORKING_DIRECTORY_SUMMARY: &str =
    "cargo-berth could not enter the working directory for this Bash call.";

/// Serde-only representation of one raw `PostToolUse` payload.
///
/// A payload whose `cwd` or `session_id` is present but not a string lands in
/// [`PostToolUseObservationError::InvalidPayload`] rather than being coerced to an empty
/// string, for the reason the pre-edit boundary states: an empty `cwd` silently observes a
/// different repository and an empty `session_id` silently attributes drift to a different
/// session's reservation. An `agent_id` of any other type only names no subagent, so it is read
/// as a raw value and an unusable one leaves the main agent as the reader.
#[derive(Deserialize)]
struct PostToolUsePayloadBoundary {
    tool_name:     Option<String>,
    cwd:           Option<String>,
    session_id:    Option<String>,
    agent_id:      Option<Value>,
    tool_input:    Option<Value>,
    tool_response: Option<Value>,
}

/// Only a foreground completion supplies a Bash call whose writes may be observed.
enum BashLaunch {
    Foreground(ObservedBashCall),
    Background,
}

/// Whether the completed tool call this payload reports is one drift can observe.
///
/// Drift compares a worktree against the commits a shell produced, so a Bash call is
/// the only tool this event has an answer for. A payload naming any other tool, or
/// naming none, is a payload this verb was invoked on by mistake rather than a Bash
/// call with nothing to report, and it is reported as such.
enum PostToolUseObservableToolCall {
    /// The payload reports a completed Bash call.
    BashCall,
    /// The payload reports another tool, or names none, so there is nothing to observe.
    NotABashCall,
}

impl PostToolUseObservableToolCall {
    fn from_boundary(tool_name: Option<&str>) -> Self {
        match tool_name {
            Some("Bash") => Self::BashCall,
            Some(_) | None => Self::NotABashCall,
        }
    }
}

/// The completed Bash call one raw `PostToolUse` payload reports.
struct ObservedBashCall {
    reader:                      HookReader,
    working_directory_selection: HookWorkingDirectorySelection,
}

/// A raw `PostToolUse` payload could not be converted into an observable Bash call.
enum PostToolUseObservationError {
    /// Stdin did not carry a Bash call this verb can attribute to a harness session.
    InvalidPayload,
    /// The payload named a working directory this process could not enter.
    WorkingDirectoryUnavailable(HookWorkingDirectoryUnavailable),
}

/// The complete `PostToolUse` answer this verb publishes for one Bash call.
enum PostToolUseAnswer {
    /// The engine considered this Bash call and has nothing to report.
    Silent,
    /// This hook did not get a lock that it needs, and it appended no journal record. It records
    /// nothing as checked, and the hook of the next Bash call checks again.
    Unchecked,
    /// The engine states this summary and detail for the user to read.
    Stated {
        summary: String,
        detail:  String,
        effect:  FeedbackEffect,
    },
}

/// Whether a reconciliation after drift could establish the current state of the reported
/// incursions.
enum LiveIncursionState {
    /// The reservations of this report state which incidents are still outstanding.
    Read(Box<ReconciliationReport>),
    /// No reconciliation started. The drift report still applies.
    NotStarted,
    /// The reconciliation failed after it could have changed the journal.
    Failed,
}

impl BashLaunch {
    fn from_value(value: &Value) -> Result<Self, PostToolUseObservationError> {
        let boundary = serde_json::from_value::<PostToolUsePayloadBoundary>(value.clone())
            .map_err(|_| PostToolUseObservationError::InvalidPayload)?;
        let PostToolUseObservableToolCall::BashCall =
            PostToolUseObservableToolCall::from_boundary(boundary.tool_name.as_deref())
        else {
            return Err(PostToolUseObservationError::InvalidPayload);
        };
        let HarnessSessionIdentityAvailability::Available(harness_session_id) =
            HarnessSessionIdentityAvailability::from_boundary(boundary.session_id)
        else {
            return Err(PostToolUseObservationError::InvalidPayload);
        };
        // Claude Code documents `run_in_background` in the Bash input. Its structured
        // Bash output also carries `backgroundTaskId`, including automatic backgrounding.
        if boundary
            .tool_input
            .as_ref()
            .and_then(|input| input.get("run_in_background"))
            .and_then(Value::as_bool)
            == Some(true)
            || boundary
                .tool_response
                .as_ref()
                .and_then(|response| response.get("backgroundTaskId"))
                .and_then(Value::as_str)
                .is_some_and(|task_id| !task_id.is_empty())
        {
            return Ok(Self::Background);
        }
        Ok(Self::Foreground(ObservedBashCall {
            reader:                      HookReader::for_payload(
                harness_session_id,
                boundary.agent_id.as_ref().and_then(Value::as_str),
            ),
            working_directory_selection: HookWorkingDirectorySelection::from_boundary(boundary.cwd),
        }))
    }
}

impl ObservedBashCall {
    /// Bind this process to the repository, harness session and occasion of the Bash call.
    ///
    /// This verb is the only route that reaches a completed Bash call, and it binds all
    /// three before it reports anything, so every response it produces names the Bash call
    /// it was taken after. The reader comes back, since what the answer states depends on what
    /// that reader was already told.
    fn enter_current_process(self) -> Result<HookReader, PostToolUseObservationError> {
        self.working_directory_selection
            .enter_current_process()
            .map_err(PostToolUseObservationError::WorkingDirectoryUnavailable)?;
        HarnessSessionIdentityAvailability::Available(self.reader.harness_session_id().clone())
            .select_for_current_process();
        EngineAnswerOccasion::CompletedBashCall.own_this_process();
        Ok(self.reader)
    }

    /// A completed foreground call delegates observation and Git settlement to drift.
    fn answer(
        self,
        foreign_held_files: &mut ForeignHeldFiles,
    ) -> Result<PostToolUseAnswer, PostToolUseObservationError> {
        let reader = self.enter_current_process()?;
        Ledger::limit_bash_hook_waits();
        // The note names the program and the journal, so it stands without a usable saved state.
        let observed_state = ObservedState::read(&reader);
        if let Some(files) = observed_state
            .as_ref()
            .and_then(ObservedState::quiet_answer)
        {
            *foreign_held_files = ForeignHeldFiles::Checked(files);
            return Ok(PostToolUseAnswer::Silent);
        }
        if matches!(prepare_ledger(), HookPreparation::Stopped) {
            return Ok(PostToolUseAnswer::Silent.after_stop());
        }
        let request = DriftRequest {
            comparison:  DriftComparisonChoice::CheapDelta,
            reservation: DriftReservationSelection::EveryActiveForPostCommit {
                widening: PostCommitWideningSelection::SoleRunCandidate,
            },
        };
        let mut prior_baseline = PriorBaseline::default();
        let (output, rendering, told_incursions) = answer_for(
            drift::execute(
                request,
                &drift_recovery(),
                foreign_held_files,
                &mut prior_baseline,
            ),
            &reader,
            foreign_held_files,
        );
        // A lock stopped the drift check or the incursion check.
        // A stopped load looks like an unreadable ledger, so the hook suppresses that error.
        // The hook reports recorded results now because the next call cannot find them again.
        if Ledger::has_stopped_hook() {
            restore_current_baseline(&mut prior_baseline);
            return Ok(PostToolUseAnswer::recorded_by(&output)
                .told_once_to(&reader, &told_incursions, &[])
                .answer
                .after_stop()
                .with_holder_notice(&output));
        }
        // If this call replaced the baseline, try to restore it for the next incursion check.
        let Ok(rendering) = rendering else {
            restore_current_baseline(&mut prior_baseline);
            let recorded = PostToolUseAnswer::recorded_by(&output);
            let effect = recorded.effect();
            return Ok(recorded
                .told_once_to(&reader, &told_incursions, &[])
                .answer
                .with_unverified_incursions(effect)
                .with_holder_notice(&output));
        };
        let stated = PostToolUseAnswer::from(rendering);
        let drift_check_end = output.drift_check_end();
        // The next reconciliation must try the deferred maintenance again.
        let repeats = !output.has_deferred_maintenance() && stated.repeats_after(drift_check_end);
        let answer = stated
            .told_once_to(&reader, &told_incursions, &output.mismatch_warnings())
            .with_work_reasons(&output)
            .with_holder_notice(&output);
        // Drift appended a record, and then another process held the mutation lock.
        if matches!(drift_check_end, DriftCheckEnd::NotCompleted)
            && matches!(answer, PostToolUseAnswer::Silent)
            && Ledger::hook_has_recorded()
        {
            return Ok(PostToolUseAnswer::unfinished_check());
        }
        if repeats
            && !prior_baseline.retry_pending()
            && matches!(answer, PostToolUseAnswer::Silent)
            && let Some(files) = foreign_held_files.checked_files()
            && let Some(observed_state) = observed_state
            && (matches!(drift_check_end, DriftCheckEnd::WorktreeMismatch)
                || (prior_baseline.was_replaced() && observed_state.has_baseline()))
        {
            observed_state.remember_quiet_answer(files);
        }
        Ok(answer)
    }
}

impl PostToolUseObservationError {
    /// State a rejected payload in the same response object a drift answer uses.
    ///
    /// The Bash call already ran, so a payload this verb cannot read is still reported
    /// rather than swallowed: the user is owed the fact that no drift check covered it.
    fn answer(&self) -> PostToolUseAnswer {
        let (summary, detail, cause) = match self {
            Self::InvalidPayload => (
                INVALID_PAYLOAD_SUMMARY,
                INVALID_PAYLOAD_DETAIL.to_owned(),
                StopCause::PayloadUnreadable,
            ),
            Self::WorkingDirectoryUnavailable(unavailable) => (
                UNAVAILABLE_WORKING_DIRECTORY_SUMMARY,
                format!(
                    "STOP: cargo-berth could not enter {}: {}.",
                    unavailable.working_directory.display(),
                    unavailable.error,
                ),
                StopCause::FolderUnavailable,
            ),
        };
        PostToolUseAnswer::Stated {
            summary: summary.to_owned(),
            detail,
            effect: FeedbackEffect::stop(cause),
        }
    }
}

impl From<PostToolUseRendering> for PostToolUseAnswer {
    fn from(rendering: PostToolUseRendering) -> Self {
        match rendering {
            PostToolUseRendering::NoFeedback => Self::Silent,
            PostToolUseRendering::Feedback {
                summary,
                detail,
                effect,
            } => Self::Stated {
                summary,
                detail,
                effect,
            },
        }
    }
}

/// The answer after the hook removes lines that this reader already knows.
struct ReaderAnswer {
    answer:         PostToolUseAnswer,
    first_new_line: usize,
}

impl ReaderAnswer {
    /// Reasons explain a new mismatch line. They never cause a notice.
    fn with_work_reasons(mut self, output: &OutputEnvelope) -> PostToolUseAnswer {
        if let PostToolUseAnswer::Stated { detail, .. } = &mut self.answer {
            for reason in output.mismatch_reasons(self.first_new_line) {
                detail.push('\n');
                detail.push_str(&reason);
            }
        }
        self.answer
    }
}

impl PostToolUseAnswer {
    /// State what drift recorded, without the incursions.
    fn recorded_by(output: &OutputEnvelope) -> Self {
        output
            .post_tool_use_rendering_without_live_incursions()
            .into()
    }

    /// The answer of a hook that stopped at a lock, where `self` is what it can state.
    ///
    /// The reader must know about a check that did not finish after a record, and about a saved
    /// state whose last store failed. Each other stop ends soon, so it has no text.
    fn after_stop(self) -> Self {
        match self {
            Self::Stated {
                summary,
                detail,
                effect,
            } if Ledger::hook_has_recorded() => Self::Stated {
                summary,
                detail: format!("{detail}\n{UNFINISHED_CHECK_SUMMARY} {UNFINISHED_CHECK_DETAIL}"),
                effect,
            },
            Self::Silent if Ledger::hook_has_recorded() => Self::unfinished_check(),
            Self::Silent
                if current_worktree().is_ok_and(|worktree_context| {
                    Ledger::checkpoint_store_failed(&worktree_context)
                }) =>
            {
                Self::notice(UNSAVED_STATE_SUMMARY, UNSAVED_STATE_DETAIL)
            },
            Self::Silent => Self::Unchecked,
            Self::Stated { .. } | Self::Unchecked => self,
        }
    }

    fn effect(&self) -> FeedbackEffect {
        match self {
            Self::Stated { effect, .. } => effect.clone(),
            Self::Silent | Self::Unchecked => FeedbackEffect::Notice,
        }
    }

    fn unfinished_check() -> Self {
        Self::notice(UNFINISHED_CHECK_SUMMARY, UNFINISHED_CHECK_DETAIL)
    }

    fn notice(summary: &str, detail: &str) -> Self {
        Self::Stated {
            summary: summary.to_owned(),
            detail:  detail.to_owned(),
            effect:  FeedbackEffect::Notice,
        }
    }

    /// Add caller alerts after the hook removes repeated lines and before it saves a quiet answer.
    fn with_holder_notice(self, output: &OutputEnvelope) -> Self {
        let answer = if let Some(text) = output.caller_alert_text() {
            self.with_notice(
                output.caller_alert_heading(UNCOVERED_WORK_NOTICE_HEADING),
                &text,
            )
        } else {
            self
        };
        let Some(message) = output.drift_holder_notice() else {
            return answer;
        };
        answer.with_notice(HOLDER_UNREAD_NOTICE_HEADING, message)
    }

    fn with_notice(self, heading: &str, message: &str) -> Self {
        match self {
            Self::Stated {
                summary,
                mut detail,
                effect,
            } => {
                if !detail.contains(message) {
                    detail.push('\n');
                    detail.push_str(message);
                }
                Self::Stated {
                    summary,
                    detail,
                    effect,
                }
            },
            Self::Silent | Self::Unchecked => Self::notice(heading, message),
        }
    }

    /// Add the stop for incursions whose current state the hook could not read.
    ///
    /// Add it after [`Self::told_once_to`], so that each call that cannot read the state stops the
    /// run again. `recorded` is the effect before that call, so the stop also names a cause whose
    /// line the reader was already told.
    fn with_unverified_incursions(self, recorded: FeedbackEffect) -> Self {
        let block = presentation::unverifiable_incursion_block();
        let detail = match self {
            Self::Stated { detail, .. } => format!("{detail}\n{}", block.detail),
            Self::Silent | Self::Unchecked => block.detail,
        };
        Self::Stated {
            summary: block.summary,
            detail,
            effect: recorded.with_cause(StopCause::IncursionUnverified),
        }
    }

    /// Whether a new check of the same state would state the same answer again.
    ///
    /// Each answer of a [`DriftCheckEnd::Completed`] repeats, also a stop or an alert. An alert
    /// about unreadable Git data can end without a journal record: the repair of a ref changes the
    /// digest of the note, and the age limit of the note ends each other case. The caller excludes
    /// deferred maintenance. The notice of a [`DriftCheckEnd::WorktreeMismatch`]
    /// also repeats, because the complete check fails in the same way and protects nothing. Its
    /// silence repeats too: the first dirty file and the first commit change the digest. Every
    /// other failure can end by itself, and a refused claim must be asked for again.
    const fn repeats_after(&self, drift_check_end: DriftCheckEnd) -> bool {
        match drift_check_end {
            DriftCheckEnd::Completed => true,
            DriftCheckEnd::WorktreeMismatch => matches!(
                self,
                Self::Silent
                    | Self::Stated {
                        effect: FeedbackEffect::Notice,
                        ..
                    }
            ),
            DriftCheckEnd::ClaimRefused | DriftCheckEnd::NotCompleted => false,
        }
    }

    /// Keep only the lines `reader` has not been told, and nothing when every line was told.
    ///
    /// When [`HookReader::tell_once`] returns [`UntoldDetail::Untold`], a [`FeedbackEffect::Stop`]
    /// keeps its complete `detail`, so the reader finds in that answer what stops the run. A
    /// [`FeedbackEffect::Notice`] keeps only the untold lines.
    /// The `summary` stays as the engine stated it, so the user still reads the whole state.
    /// `told_incursions` gives the facts of the incursion lines in `detail`.
    fn told_once_to(
        self,
        hook_reader: &HookReader,
        told_incursions: &ToldIncursions,
        mismatch_warnings: &[String],
    ) -> ReaderAnswer {
        let mut first_new_line = 0;
        let answer = match self {
            Self::Silent => Self::Silent,
            Self::Unchecked => Self::Unchecked,
            Self::Stated {
                summary,
                detail,
                effect,
            } => match hook_reader.tell_once(&detail, told_incursions, mismatch_warnings) {
                UntoldDetail::NothingNew => Self::Silent,
                UntoldDetail::Untold(lines) => {
                    first_new_line = lines.first_line;
                    Self::Stated {
                        summary,
                        detail: match effect {
                            FeedbackEffect::Stop(_) => detail,
                            FeedbackEffect::Notice => lines.text,
                        },
                        effect,
                    }
                },
            },
        };
        ReaderAnswer {
            answer,
            first_new_line,
        }
    }

    /// Add the messages about kept commits, which each owner gets one time.
    fn with_kept_work(self, messages: &[String]) -> Self {
        if messages.is_empty() {
            return self;
        }
        let messages = messages.join("\n");
        match self {
            Self::Stated {
                summary,
                detail,
                effect,
            } => Self::Stated {
                summary,
                detail: format!("{detail}\n{messages}"),
                effect,
            },
            Self::Silent | Self::Unchecked => Self::notice(KEPT_WORK_SUMMARY, &messages),
        }
    }

    fn publish(&self, foreign_held_files: &ForeignHeldFiles) {
        match self {
            Self::Silent => context_notice::write_quiet_answer(HOOK_EVENT_NAME, foreign_held_files),
            Self::Unchecked => {},
            Self::Stated {
                summary,
                detail,
                effect,
            } => {
                context_notice::write_context_notice(
                    HOOK_EVENT_NAME,
                    &HarnessContinuationStatement::Stated(effect, foreign_held_files),
                    summary,
                    detail,
                );
            },
        }
    }
}

/// Read and answer one raw `PostToolUse` payload for a completed Bash call.
///
/// The Bash call is already done, so nothing this verb reports can block it. Every
/// answer therefore leaves the process status successful and speaks through the
/// response object alone. A drift answer states each line once to each reader; a payload this
/// verb cannot read has no reader to record against, so its refusal is always stated.
pub(crate) fn execute() -> ExitCode {
    let mut foreign_held_files = ForeignHeldFiles::Unavailable;
    let answer = match read_observed_bash_call() {
        Ok(BashLaunch::Background) => return ExitCode::SUCCESS,
        Ok(BashLaunch::Foreground(call)) => call
            .answer(&mut foreign_held_files)
            .unwrap_or_else(|error| error.answer()),
        Err(error) => error.answer(),
    };
    answer
        .with_kept_work(&kept_work::take_messages())
        .publish(&foreign_held_files);
    ExitCode::SUCCESS
}

fn read_observed_bash_call() -> Result<BashLaunch, PostToolUseObservationError> {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .map_err(|_| PostToolUseObservationError::InvalidPayload)?;
    let value = serde_json::from_str::<Value>(&input)
        .map_err(|_| PostToolUseObservationError::InvalidPayload)?;
    BashLaunch::from_value(&value)
}

/// Prepare the ledger of the current repository. A Bash hook does not wait for another process that
/// prepares it.
///
/// `drift::execute` reports a directory that has no repository.
fn prepare_ledger() -> HookPreparation {
    current_worktree().map_or(HookPreparation::Ready, |context| {
        engine::prepare_for_hook(&context)
    })
}

fn current_worktree() -> Result<WorktreeContext, LedgerError> {
    WorktreeContext::discover(&ledger::current_directory()?)
}

/// Restore the prior baseline so the next call can retry.
fn restore_current_baseline(prior_baseline: &mut PriorBaseline) {
    if let Ok(directory) = ledger::current_directory() {
        prior_baseline.restore_for_retry(&directory);
    }
}

/// Decide what the response carries, reading the current incursions only when drift needs them.
///
/// The incursions stay undecided when nothing confirms their current state. The returned output
/// also holds the notices of the second reconciliation, because no later call finds its releases
/// again. The returned incursions are those that the reader was told and those that the rendering
/// states.
fn answer_for(
    output: OutputEnvelope,
    reader: &HookReader,
    foreign_held_files: &mut ForeignHeldFiles,
) -> (
    OutputEnvelope,
    Result<PostToolUseRendering, UndecidedIncursions>,
    ToldIncursions,
) {
    let rendering = output.post_tool_use_rendering();
    if rendering.is_ok() {
        return (output, rendering, ToldIncursions::default());
    }
    let live_report = match live_incursion_state() {
        LiveIncursionState::Read(report) => report,
        LiveIncursionState::NotStarted => return (output, rendering, ToldIncursions::default()),
        LiveIncursionState::Failed => {
            foreign_held_files.invalidate_holders();
            return (output, rendering, ToldIncursions::default());
        },
    };
    foreign_held_files.refresh_holders(&live_report.journal_snapshot);
    let output = output
        .with_retention_maintenance(&live_report.retention_maintenance)
        .with_automatic_releases(&live_report.settlements);
    let mut told_incursions = reader.told_incursions();
    let rendering = output.post_tool_use_rendering_with_live_incursions(
        live_report.journal_snapshot.reservations(),
        &mut told_incursions,
    );
    (output, rendering, told_incursions)
}

/// Reconcile again before the hook states an incursion, because an answer can resolve the incident
/// after drift recorded it.
fn live_incursion_state() -> LiveIncursionState {
    let Ok(directory) = session::command_directory() else {
        return LiveIncursionState::NotStarted;
    };
    let _reason = PassReason::Incursion.enter();
    match reconcile::reconcile_for_incursion_alert(&directory) {
        Ok(Enrollment::Enrolled(report)) => LiveIncursionState::Read(Box::new(report)),
        Ok(Enrollment::Unconfigured { .. }) => LiveIncursionState::NotStarted,
        Err(_) => LiveIncursionState::Failed,
    }
}

/// The command a coordination-identity rejection tells the user to rerun.
///
/// This process reads its payload from standard input, so its own argv is not a command
/// anyone can rerun by hand. The drift comparison it performs is.
fn drift_recovery() -> RecoveryCommandLine {
    RecoveryCommandLine::try_from(vec![
        OsString::from("cargo-berth"),
        OsString::from("drift"),
        OsString::from("--json"),
    ])
    .unwrap_or_else(|_| RecoveryCommandLine::current_process())
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use super::BashLaunch;
    use super::ObservedBashCall;
    use super::PostToolUseAnswer;
    use super::PostToolUseObservationError;
    use super::answer_for;
    use crate::drift::DriftNotCheckedReason;
    use crate::drift::DriftOutcome;
    use crate::drift::ForeignHeldFiles;
    use crate::feedback_effect::FeedbackEffect;
    use crate::feedback_effect::StopCause;
    use crate::hook::process_binding::HookWorkingDirectorySelection;
    use crate::hook::told_record::HookReader;
    use crate::output::DriftCheckEnd;
    use crate::output::OutputEnvelope;
    use crate::output::PostToolUseRendering;
    use crate::session::HarnessSessionId;

    #[test]
    fn a_silent_check_that_git_stopped_is_not_a_completed_check() {
        let output = OutputEnvelope::drift(DriftOutcome::NotChecked {
            not_checked: DriftNotCheckedReason::GitOperationInProgress,
        });

        let reader = HookReader::for_payload(
            "stopped-check-session"
                .parse::<HarnessSessionId>()
                .expect("the session id should be valid"),
            None,
        );

        let (output, rendering, _) =
            answer_for(output, &reader, &mut ForeignHeldFiles::Unavailable);

        assert!(matches!(rendering, Ok(PostToolUseRendering::NoFeedback)));
        assert_eq!(output.drift_check_end(), DriftCheckEnd::NotCompleted);
    }

    /// The reader can already have each other line, and the stop still names its cause.
    #[test]
    fn an_unverified_incursion_keeps_the_causes_of_told_lines() {
        let answer = PostToolUseAnswer::Silent
            .with_unverified_incursions(FeedbackEffect::stop(StopCause::ScopeOverlap));

        assert_eq!(
            serde_json::to_value(answer.effect().stop_causes())
                .expect("the causes should serialize"),
            serde_json::json!(["scope_overlap", "incursion_unverified"])
        );
    }

    #[test]
    fn multibyte_harness_session_id_uses_character_limit() {
        let accepted_session_id = "é".repeat(HarnessSessionId::MAXIMUM_CHARACTERS);
        let accepted_payload = serde_json::json!({
            "tool_name": "Bash",
            "session_id": accepted_session_id,
        });
        let expected_harness_session_id = accepted_session_id.parse::<HarnessSessionId>();

        assert!(matches!(
            (
                BashLaunch::from_value(&accepted_payload),
                expected_harness_session_id,
            ),
            (
                Ok(BashLaunch::Foreground(ObservedBashCall { reader, .. })),
                Ok(expected_harness_session_id),
            ) if *reader.harness_session_id() == expected_harness_session_id
        ));

        let rejected_session_id = "é".repeat(HarnessSessionId::MAXIMUM_CHARACTERS + 1);
        let rejected_payload = serde_json::json!({
            "tool_name": "Bash",
            "session_id": rejected_session_id,
        });

        assert!(matches!(
            BashLaunch::from_value(&rejected_payload),
            Err(PostToolUseObservationError::InvalidPayload)
        ));
    }

    #[test]
    fn overlong_harness_session_id_is_an_invalid_payload() {
        let payload = serde_json::json!({
            "tool_name": "Bash",
            "session_id": "a".repeat(HarnessSessionId::MAXIMUM_CHARACTERS + 1),
        });

        assert!(matches!(
            BashLaunch::from_value(&payload),
            Err(PostToolUseObservationError::InvalidPayload)
        ));
    }

    #[test]
    fn control_character_harness_session_id_is_an_invalid_payload() {
        let payload = serde_json::json!({
            "tool_name": "Bash",
            "session_id": "session\u{0000}",
        });

        assert!(matches!(
            BashLaunch::from_value(&payload),
            Err(PostToolUseObservationError::InvalidPayload)
        ));
    }

    #[test]
    fn a_payload_without_a_bash_call_is_an_invalid_payload() {
        let payload = serde_json::json!({
            "tool_name": "Edit",
            "session_id": "post-tool-use-session",
        });

        assert!(matches!(
            BashLaunch::from_value(&payload),
            Err(PostToolUseObservationError::InvalidPayload)
        ));
    }

    #[test]
    fn an_empty_working_directory_selects_the_process_directory() {
        let payload = serde_json::json!({
            "tool_name": "Bash",
            "session_id": "post-tool-use-session",
            "cwd": "",
        });

        assert!(matches!(
            BashLaunch::from_value(&payload),
            Ok(BashLaunch::Foreground(ObservedBashCall {
                working_directory_selection: HookWorkingDirectorySelection::CurrentProcess,
                ..
            }))
        ));
    }

    #[test]
    fn a_non_string_working_directory_is_an_invalid_payload() {
        let payload = serde_json::json!({
            "tool_name": "Bash",
            "session_id": "post-tool-use-session",
            "cwd": 7,
        });

        assert!(matches!(
            BashLaunch::from_value(&payload),
            Err(PostToolUseObservationError::InvalidPayload)
        ));
    }
}
