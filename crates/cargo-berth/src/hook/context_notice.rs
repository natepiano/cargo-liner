//! The one stdout object every hook event publishes when work continues.
//!
//! The three events differ only in whether stating continuation means anything for
//! them, so the object, its writer, and the rendering that fills it live here rather
//! than in any one event's module.

use std::io::Write;

use serde::Serialize;

use crate::drift::CheckedBashFiles;
use crate::drift::ForeignHeldFiles;
use crate::feedback_effect::FeedbackEffect;
use crate::feedback_effect::StopCauses;
use crate::presentation::RenderedOutputBlock;

/// Whether one hook event's response object states that the harness continues.
pub(super) enum HarnessContinuationStatement<'notice> {
    /// The event can stop the harness, so its response says outright that it does not.
    ///
    /// The response also states in `berth.stop` whether its feedback tells the run to stop, and
    /// in `berth.stop_causes` why, so a front end that can stop a run reads fields instead of
    /// matching the prose.
    Stated(&'notice FeedbackEffect, &'notice ForeignHeldFiles),
    /// The event can stop nothing, so its response omits a field whose only value is
    /// the default the harness already applies.
    Omitted,
}

/// The stdout object a hook returns when it publishes context and lets work continue.
///
/// The continuation field is serde-only and carries the absent case for one reason: a
/// `SessionStart` response omits it, and which fields the object carries is what the harness
/// reads. [`HarnessContinuationStatement`] is what callers name it by.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HookContextNotice<'notice> {
    #[serde(rename = "continue", skip_serializing_if = "Option::is_none")]
    harness_continues:    Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    system_message:       Option<&'notice str>,
    hook_specific_output: HookContextNoticeDetail<'notice>,
}

/// The event-specific context carried by one hook context notice.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HookContextNoticeDetail<'notice> {
    hook_event_name:    &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    additional_context: Option<&'notice str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    berth:              Option<BerthVerdict<'notice>>,
}

/// The machine-readable verdict a front end reads to decide whether the run stops.
///
/// The field is serde-only: [`FeedbackEffect`] is what callers name it by.
#[derive(Serialize)]
struct BerthVerdict<'notice> {
    stop:               bool,
    /// Every cause of the stop. A notice has none, so its answer omits the field.
    #[serde(skip_serializing_if = "Option::is_none")]
    stop_causes:        Option<&'notice StopCauses>,
    #[serde(flatten)]
    checked_bash_files: Option<&'notice CheckedBashFiles>,
}

impl<'notice> BerthVerdict<'notice> {
    const fn new(
        effect: &'notice FeedbackEffect,
        foreign_held_files: &'notice ForeignHeldFiles,
    ) -> Self {
        Self {
            stop:               matches!(effect, FeedbackEffect::Stop(_)),
            stop_causes:        effect.stop_causes(),
            checked_bash_files: foreign_held_files.checked_files(),
        }
    }
}

/// Publish one hook response that states context to read and lets the harness continue.
///
/// Every event this engine answers publishes the same object; they differ only in
/// whether stating continuation means anything for that event, so that is the one thing
/// the caller chooses.
pub(super) fn write_context_notice(
    hook_event_name: &'static str,
    continuation: &HarnessContinuationStatement<'_>,
    system_message: &str,
    additional_context: &str,
) {
    publish(&notice(
        hook_event_name,
        continuation,
        system_message,
        additional_context,
    ));
}

pub(super) fn notice<'notice>(
    hook_event_name: &'static str,
    continuation: &HarnessContinuationStatement<'notice>,
    system_message: &'notice str,
    additional_context: &'notice str,
) -> impl Serialize + 'notice {
    let berth = match continuation {
        HarnessContinuationStatement::Stated(effect, foreign_held_files) => {
            Some(BerthVerdict::new(effect, foreign_held_files))
        },
        HarnessContinuationStatement::Omitted => None,
    };
    HookContextNotice {
        harness_continues:    berth.as_ref().map(|_| true),
        system_message:       Some(system_message),
        hook_specific_output: HookContextNoticeDetail {
            hook_event_name,
            additional_context: Some(additional_context),
            berth,
        },
    }
}

/// A completed Bash call with no new message still gives the front end a verdict.
pub(super) fn write_quiet_answer(
    hook_event_name: &'static str,
    foreign_held_files: &ForeignHeldFiles,
) {
    publish(&HookContextNotice {
        harness_continues:    Some(true),
        system_message:       None,
        hook_specific_output: HookContextNoticeDetail {
            hook_event_name,
            additional_context: None,
            berth: Some(BerthVerdict::new(
                &FeedbackEffect::Notice,
                foreign_held_files,
            )),
        },
    });
}

pub(super) fn publish(notice: &impl Serialize) {
    let mut standard_output = std::io::stdout().lock();
    if serde_json::to_writer(&mut standard_output, notice).is_ok() {
        std::mem::drop(standard_output.write_all(b"\n"));
    }
}

pub(super) fn render_blocks(blocks: &[RenderedOutputBlock]) -> String {
    blocks
        .iter()
        .map(|rendered_output_block| {
            format!(
                "{}\n\n{}",
                rendered_output_block.summary, rendered_output_block.detail
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}
