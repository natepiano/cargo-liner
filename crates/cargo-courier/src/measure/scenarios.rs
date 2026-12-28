//! The scenarios, and those that need no other conversation.

use std::io::ErrorKind;

use super::attempt::Attempt;
use super::claude_scenarios;
use super::codex_scenarios;
use super::constants::COLD_START;
use super::constants::FILL;
use super::constants::HOOK_CHARACTER;
use super::constants::HOOK_CHECK;
use super::constants::HOOK_HEAD;
use super::constants::HOOK_TAIL;
use super::constants::LARGE_TEXT_BYTES;
use super::constants::PLANNER_NAME;
use super::constants::PLANNER_NATIVE_ID;
use super::constants::PROMPT_RECORD;
use super::constants::RESTORE;
use super::constants::SEND;
use super::constants::SHORT_TEXT;
use super::constants::SLEEPER;
use super::constants::SLEEPER_NAME;
use super::constants::SMALL_TEXT_BYTES;
use super::constants::STATUS;
use super::constants::TESTER_NAME;
use super::constants::WARM_START;
use super::limits;
use super::platform;
use super::report::MissingChild;
use super::report::Report;
use super::report::Run;
use super::step;
use super::step::StepError;
use super::storage_scenarios;
use super::usage::MissingReason;
use super::workspace::Workspace;
use crate::constants::FROM;
use crate::constants::ID;
use crate::constants::TO;
use crate::constants::VERSION_OPTION;
use crate::message::Timestamp;
use crate::outcome::DeliveryState;
use crate::outcome::Outcome;
use crate::prompt::AT;
use crate::prompt::NATIVE;
use crate::send::TEXT;
use crate::transport::claude::HOOK_INPUT_BYTES;

#[derive(Clone, Copy)]
pub(super) enum Scenario {
    Startup,
    SendStored,
    SendDirectClaude,
    ClaudeStored,
    HookCheck,
    ListenIdle,
    ListenShort,
    ReceiptChecks,
    Status,
    PromptRecord,
    UrgentDeadline,
    WakeNotLive,
    RestorePaused,
    Limits,
    MailboxFull,
    ReceiptsDay,
    Cleanup,
    WakeEmpty,
    WakeBatch,
    Batches,
    Repair,
    Restore,
    TrafficDay,
    CodexStored,
    SendDirectCodex,
    CodexReceiptLate,
    PromptHoldSettle,
}

impl Scenario {
    const ALL: [Self; 27] = [
        Self::Startup,
        Self::SendStored,
        Self::SendDirectClaude,
        Self::ClaudeStored,
        Self::HookCheck,
        Self::ListenIdle,
        Self::ListenShort,
        Self::ReceiptChecks,
        Self::Status,
        Self::PromptRecord,
        Self::UrgentDeadline,
        Self::WakeNotLive,
        Self::RestorePaused,
        Self::Limits,
        Self::MailboxFull,
        Self::ReceiptsDay,
        Self::Cleanup,
        Self::WakeEmpty,
        Self::WakeBatch,
        Self::Batches,
        Self::Repair,
        Self::Restore,
        Self::TrafficDay,
        Self::CodexStored,
        Self::SendDirectCodex,
        Self::CodexReceiptLate,
        Self::PromptHoldSettle,
    ];

    pub(super) fn find(word: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|scenario| scenario.word() == word)
    }

    pub(super) const fn word(self) -> &'static str {
        match self {
            Self::Startup => "startup",
            Self::SendStored => "send-stored",
            Self::SendDirectClaude => "send-direct-claude",
            Self::ClaudeStored => "claude-stored",
            Self::HookCheck => "hook-check",
            Self::ListenIdle => "listen-idle",
            Self::ListenShort => "listen-short",
            Self::ReceiptChecks => "receipt-checks",
            Self::Status => "status",
            Self::PromptRecord => "prompt-record",
            Self::UrgentDeadline => "urgent-deadline",
            Self::WakeNotLive => "wake-not-live",
            Self::RestorePaused => "restore-paused",
            Self::Limits => "limits",
            Self::MailboxFull => "mailbox-full",
            Self::ReceiptsDay => "receipts-day",
            Self::Cleanup => "cleanup",
            Self::WakeEmpty => "wake-empty",
            Self::WakeBatch => "wake-batch",
            Self::Batches => "batches-20",
            Self::Repair => "repair",
            Self::Restore => "restore-130",
            Self::TrafficDay => "traffic-day",
            Self::CodexStored => "codex-stored",
            Self::SendDirectCodex => "send-direct-codex",
            Self::CodexReceiptLate => "codex-receipt-late",
            Self::PromptHoldSettle => "prompt-hold-settle",
        }
    }

    /// Does one run and adds its result to `report`.
    pub(super) fn measure(
        self,
        workspace: &Workspace,
        report: &mut Report,
    ) -> Result<(), StepError> {
        let run = match self {
            Self::Startup => startup(workspace),
            Self::SendStored => send_stored(workspace),
            Self::SendDirectClaude => claude_scenarios::send_direct(workspace),
            Self::ClaudeStored => claude_scenarios::stored(workspace),
            Self::HookCheck => hook_check(workspace),
            Self::ListenIdle => claude_scenarios::listen_idle(workspace),
            Self::ListenShort => claude_scenarios::listen_short(workspace),
            Self::ReceiptChecks => claude_scenarios::receipt_checks(workspace),
            Self::Status => status(workspace),
            Self::PromptRecord => prompt_record(workspace),
            Self::UrgentDeadline => claude_scenarios::urgent_deadline(workspace),
            Self::WakeNotLive => claude_scenarios::wake_not_live(workspace),
            Self::RestorePaused => restore_paused(workspace),
            Self::Limits => Ok(limits::run(workspace, report)),
            Self::MailboxFull => storage_scenarios::mailbox_full(workspace),
            Self::ReceiptsDay => storage_scenarios::receipts_day(workspace),
            Self::Cleanup => storage_scenarios::cleanup(workspace),
            Self::WakeEmpty => storage_scenarios::wake_empty(workspace),
            Self::WakeBatch => storage_scenarios::wake_batch(workspace),
            Self::Batches => storage_scenarios::batches(workspace),
            Self::Repair => storage_scenarios::repair(workspace),
            Self::Restore => storage_scenarios::restore(workspace),
            Self::TrafficDay => storage_scenarios::traffic_day(workspace),
            Self::CodexStored => codex_scenarios::stored(workspace),
            Self::SendDirectCodex => codex_scenarios::send_direct(workspace),
            Self::CodexReceiptLate => codex_scenarios::receipt_late(workspace),
            Self::PromptHoldSettle => codex_scenarios::prompt_hold_settle(workspace),
        }?;
        report.runs.push(run);
        Ok(())
    }
}

/// The word of each scenario.
pub(super) fn names() -> String { Scenario::ALL.map(Scenario::word).join(", ") }

/// The start and the end of the program, first with no page of it in the file cache.
fn startup(workspace: &Workspace) -> Result<Run, StepError> {
    let attempt = Attempt::new(workspace, "")?;
    let start = |name: &str| -> Result<(), StepError> {
        let output = attempt.run(name, &[VERSION_OPTION], b"")?;
        step::require_success(name, &output)
    };
    let mut missing = Vec::new();
    match platform::remove_from_cache(&workspace.program) {
        Ok(()) => start(COLD_START)?,
        Err(error) if error.kind() == ErrorKind::Unsupported => missing.push(MissingChild {
            name:   COLD_START,
            reason: MissingReason::System,
        }),
        Err(error) => return Err(error.into()),
    }
    start(WARM_START)?;
    let mut run = attempt.finish()?;
    run.missing = missing;
    Ok(run)
}

/// Sends `text` to planner, whose mailbox stores it, and gives the ID of the message.
pub(super) fn send_to_planner(
    attempt: &Attempt,
    name: &str,
    text: &str,
) -> Result<String, StepError> {
    send_stored_to(attempt, name, PLANNER_NAME, text)
}

/// Sends `text` to the mailbox of `recipient` and gives the ID of the message.
pub(super) fn send_stored_to(
    attempt: &Attempt,
    name: &str,
    recipient: &str,
    text: &str,
) -> Result<String, StepError> {
    let words = [SEND, FROM, TESTER_NAME, TO, recipient, TEXT, text];
    let output = attempt.run(name, &words, b"")?;
    step::require_result(name, &output, Outcome::Kept, DeliveryState::Saved)
}

fn send_stored(workspace: &Workspace) -> Result<Run, StepError> {
    let attempt = Attempt::new(workspace, "")?;
    for (name, text) in [
        ("send a short text", FILL.repeat(SMALL_TEXT_BYTES)),
        ("send a long text", FILL.repeat(LARGE_TEXT_BYTES)),
        // JSON writes two bytes for each quotation mark.
        (
            "send a long text of quotation marks",
            "\"".repeat(LARGE_TEXT_BYTES),
        ),
    ] {
        send_to_planner(&attempt, name, &text)?;
    }
    attempt.finish()
}

/// The largest input of the hook, for a tool call that is not a request of the program.
fn hook_check(workspace: &Workspace) -> Result<Run, StepError> {
    let attempt = Attempt::new(workspace, "")?;
    let message_bytes = HOOK_INPUT_BYTES - HOOK_HEAD.len() - HOOK_TAIL.len();
    let characters = HOOK_CHARACTER.repeat(message_bytes / HOOK_CHARACTER.len());
    let spaces = " ".repeat(message_bytes % HOOK_CHARACTER.len());
    let input = [HOOK_HEAD, &characters, &spaces, HOOK_TAIL].concat();
    let output = attempt.run(HOOK_CHECK, &[HOOK_CHECK], input.as_bytes())?;
    step::require(
        output.status.success() && output.stdout.is_empty(),
        HOOK_CHECK,
        format_args!("{output:?}"),
    )?;
    attempt.finish()
}

fn status(workspace: &Workspace) -> Result<Run, StepError> {
    let attempt = Attempt::new(workspace, "")?;
    let id = send_to_planner(&attempt, SEND, SHORT_TEXT)?;
    let output = attempt.run(STATUS, &status_words(&id), b"")?;
    step::require_result(STATUS, &output, Outcome::Kept, DeliveryState::Saved)?;
    attempt.finish()
}

/// The words that ask for the message `id` of `send_to_planner`.
pub(super) const fn status_words(id: &str) -> [&str; 7] { status_words_to(PLANNER_NAME, id) }

/// The words of the question about the message `id` from tester to `recipient`.
pub(super) const fn status_words_to<'a>(recipient: &'a str, id: &'a str) -> [&'a str; 7] {
    [STATUS, ID, id, TO, recipient, FROM, TESTER_NAME]
}

fn prompt_record(workspace: &Workspace) -> Result<Run, StepError> {
    let name = PROMPT_RECORD.join(" ");
    let attempt = Attempt::new(workspace, "")?;
    send_to_planner(&attempt, SEND, SHORT_TEXT)?;
    let now = Timestamp::now().to_string();
    let [prompt, record] = PROMPT_RECORD;
    let words = [prompt, record, NATIVE, PLANNER_NATIVE_ID, AT, &now];
    let output = attempt.run(&name, &words, b"")?;
    step::require_success(&name, &output)?;
    attempt.finish()
}

/// The check of a mailbox whose mail waits for the end of a pause.
fn restore_paused(workspace: &Workspace) -> Result<Run, StepError> {
    let attempt = Attempt::new(workspace, "")?;
    send_stored_to(&attempt, SEND, SLEEPER_NAME, SHORT_TEXT)?;
    let output = attempt.run(RESTORE, &[RESTORE], b"")?;
    step::require_success(RESTORE, &output)?;
    attempt.require_one_pending(RESTORE, SLEEPER)?;
    attempt.finish()
}
