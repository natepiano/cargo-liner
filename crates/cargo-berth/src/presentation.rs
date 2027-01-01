//! Render-ready text carried by response envelopes.

use std::borrow::Cow;

use schemars::JsonSchema;
use schemars::Schema;
use schemars::SchemaGenerator;
use serde::Deserialize;
use serde::Deserializer;
use serde::Serialize;
use serde::Serializer;

use crate::alert::IncursionStatement;
use crate::verb::claim::PhaseReservationCandidate;

/// Whether an envelope supplies render-ready output blocks.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum EnvelopePresentation {
    /// The constructor has no presentation contract for this response.
    NotProvided,
    /// The engine considered this response and deliberately supplied no output blocks.
    NothingToShow,
    /// The engine explicitly rendered every block the front end should show.
    RenderedBlocks {
        /// Ordered, self-contained blocks for the front end to publish.
        blocks: NonEmptyRenderedBlocks,
    },
}

impl EnvelopePresentation {
    /// State that the engine considered this response and found nothing to show.
    pub(crate) const fn nothing_to_show() -> Self { Self::NothingToShow }

    pub(crate) fn edit_heading(&mut self, recovery: bool) {
        if let Self::RenderedBlocks { blocks } = self
            && let Some(first) = blocks.0.first_mut()
        {
            first.summary = if recovery {
                "cargo-berth refused this edit.".to_owned()
            } else {
                blocked_refusal_block("edit", "").summary
            };
        }
    }

    /// Replace the current presentation with one rendered block.
    pub(crate) fn replace_with(&mut self, rendered_output_block: RenderedOutputBlock) {
        *self = rendered_output_block.into();
    }
}

impl From<RenderedOutputBlock> for EnvelopePresentation {
    fn from(rendered_output_block: RenderedOutputBlock) -> Self {
        Self::RenderedBlocks {
            blocks: rendered_output_block.into(),
        }
    }
}

impl Serialize for EnvelopePresentation {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        EnvelopePresentationWire::from(self).serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for EnvelopePresentation {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        EnvelopePresentationWire::deserialize(deserializer).map(Into::into)
    }
}

impl JsonSchema for EnvelopePresentation {
    fn schema_name() -> Cow<'static, str> { EnvelopePresentationWire::schema_name() }

    fn schema_id() -> Cow<'static, str> { EnvelopePresentationWire::schema_id() }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        EnvelopePresentationWire::json_schema(generator)
    }
}

/// A rendered-block payload that contains at least one block.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct NonEmptyRenderedBlocks(Vec<RenderedOutputBlock>);

impl NonEmptyRenderedBlocks {
    /// Borrow the blocks while preserving the non-empty construction guarantee.
    pub(crate) fn as_slice(&self) -> &[RenderedOutputBlock] { &self.0 }
}

impl From<RenderedOutputBlock> for NonEmptyRenderedBlocks {
    fn from(rendered_output_block: RenderedOutputBlock) -> Self {
        Self(vec![rendered_output_block])
    }
}

impl TryFrom<Vec<RenderedOutputBlock>> for NonEmptyRenderedBlocks {
    type Error = EmptyRenderedBlocks;

    fn try_from(blocks: Vec<RenderedOutputBlock>) -> Result<Self, Self::Error> {
        if blocks.is_empty() {
            Err(EmptyRenderedBlocks)
        } else {
            Ok(Self(blocks))
        }
    }
}

/// The construction error returned for an empty rendered-block payload.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct EmptyRenderedBlocks;

/// Whether an envelope supplies render-ready output blocks.
#[derive(Deserialize, JsonSchema, Serialize)]
#[schemars(rename = "envelope_presentation")]
#[serde(tag = "kind", rename_all = "snake_case")]
enum EnvelopePresentationWire {
    /// The constructor has no presentation contract for this response.
    NotProvided,
    /// The engine explicitly rendered every block the front end should show.
    RenderedBlocks {
        /// Ordered, self-contained blocks for the front end to publish.
        blocks: Vec<RenderedOutputBlock>,
    },
}

impl From<&EnvelopePresentation> for EnvelopePresentationWire {
    fn from(presentation: &EnvelopePresentation) -> Self {
        match presentation {
            EnvelopePresentation::NotProvided => Self::NotProvided,
            EnvelopePresentation::NothingToShow => Self::RenderedBlocks { blocks: Vec::new() },
            EnvelopePresentation::RenderedBlocks { blocks } => Self::RenderedBlocks {
                blocks: blocks.as_slice().to_vec(),
            },
        }
    }
}

impl From<EnvelopePresentationWire> for EnvelopePresentation {
    fn from(presentation: EnvelopePresentationWire) -> Self {
        match presentation {
            EnvelopePresentationWire::NotProvided => Self::NotProvided,
            EnvelopePresentationWire::RenderedBlocks { blocks } => {
                match NonEmptyRenderedBlocks::try_from(blocks) {
                    Ok(non_empty_rendered_blocks) => Self::RenderedBlocks {
                        blocks: non_empty_rendered_blocks,
                    },
                    Err(EmptyRenderedBlocks) => Self::NothingToShow,
                }
            },
        }
    }
}

/// One complete user-facing summary and its supporting detail.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "rendered_output_block")]
pub(crate) struct RenderedOutputBlock {
    /// The short front-end heading for this response.
    pub(crate) summary: String,
    /// The complete explanation or recovery instruction shown below the heading.
    pub(crate) detail:  String,
}

/// Render a response whose engine message is already the complete detail.
pub(crate) fn engine_message_block(summary: &str, message: &str) -> RenderedOutputBlock {
    RenderedOutputBlock {
        summary: summary.to_owned(),
        detail:  message.to_owned(),
    }
}

/// Render an ambiguity refusal with the candidate reservations kept visible.
pub(crate) fn ambiguous_first_touch_block(
    message: &str,
    candidates: &[PhaseReservationCandidate],
) -> RenderedOutputBlock {
    let candidates = candidates
        .iter()
        .map(|candidate| format!("- {candidate}"))
        .collect::<Vec<_>>()
        .join("\n");
    RenderedOutputBlock {
        summary: "cargo-berth could not select one active reservation for this edit.".to_owned(),
        detail:  format!("{message}\n\nReservations named by this response:\n\n{candidates}"),
    }
}

/// Render the message from coordination-identity validation.
pub(crate) fn coordination_identity_block(
    summary: &str,
    rejection_kind: &str,
    message: &str,
) -> RenderedOutputBlock {
    RenderedOutputBlock {
        summary: summary.to_owned(),
        detail:  format!("COORDINATION IDENTITY: {rejection_kind}. {message}"),
    }
}

/// Render invalid retained history with its typed subject and recovery command.
pub(crate) fn replay_failure_block(
    summary: &str,
    reason: &str,
    subject: &str,
    journal: &str,
) -> RenderedOutputBlock {
    RenderedOutputBlock {
        summary: summary.to_owned(),
        detail:  format!(
            "REPLAY HARD STOP: {reason} for {subject}. Review the cargo-berth journal at {journal}. If the retained order is invalid and may be discarded, run `cargo-berth init --reinitialize-after-review --json`."
        ),
    }
}

/// State the paths a post-write first touch reserved in a new reservation for this worktree.
pub(crate) fn first_touch_reservation_line(reservation_id: &str, paths: &[String]) -> String {
    format!(
        "cargo-berth reserved {} for this worktree (new reservation {reservation_id})",
        paths.join(", ")
    )
}

/// State the paths a drift observation or a post-write first touch added to an existing
/// reservation.
pub(crate) fn automatic_widening_line(reservation_id: &str, added_paths: &[String]) -> String {
    format!(
        "cargo-berth added {} to reservation {reservation_id}",
        added_paths.join(", ")
    )
}

/// State the paths a post-write first touch found the acting run's reservation already holds.
pub(crate) fn already_reserved_line(reservation_id: &str, paths: &[String]) -> String {
    format!(
        "cargo-berth found {} already in reservation {reservation_id}",
        paths.join(", ")
    )
}

/// The exact board actions for one reservation's outstanding incursions.
pub(crate) struct IncursionResolutionGuidance<'action> {
    /// How many unresolved incidents remain for the straying reservation.
    pub(crate) outstanding_count: usize,
    /// Resolve only the incident named by the surrounding block.
    pub(crate) incident_action:   &'action str,
    /// Resolve every outstanding incident for the straying reservation.
    pub(crate) every_action:      &'action str,
}

/// Render one drift incursion that the current board still lists as outstanding.
pub(crate) fn outstanding_incursion_block(
    reservation_id: &str,
    entered_paths: &[String],
    foreign_reservation_ids: &[String],
    incident_id: &str,
    commit_context: &str,
) -> String {
    format!(
        "INCURSION: reservation {reservation_id} entered {}, held by {}; incident {incident_id}.{commit_context} STOP. Resolve with `cargo-berth resolve {reservation_id} --incursion {incident_id}` before making more changes.",
        entered_paths.join(", "),
        foreign_reservation_ids.join(", ")
    )
}

/// Render one board incursion with its current single-incident and all-incident actions.
pub(crate) fn outstanding_board_incursion_block(
    reservation_id: &str,
    entered_paths: &[String],
    foreign_reservation_ids: &[String],
    incident_id: &str,
    resolution: &IncursionResolutionGuidance<'_>,
    incursion_statement: IncursionStatement,
) -> String {
    let incident = format!(
        "INCURSION: reservation {reservation_id} entered {}, held by {}; incident {incident_id}.",
        entered_paths.join(", "),
        foreign_reservation_ids.join(", ")
    );
    let outstanding_incursions = match resolution.outstanding_count {
        1 => "1 outstanding incursion".to_owned(),
        outstanding_count => format!("{outstanding_count} outstanding incursions"),
    };
    let commands = format!(
        "Resolve this incident with `cargo-berth {}` or every outstanding incursion with `cargo-berth {}`",
        resolution.incident_action, resolution.every_action
    );
    match incursion_statement {
        IncursionStatement::Stop => format!(
            "{incident} STOP. Reservation {reservation_id} has {outstanding_incursions}. {commands} before making more changes."
        ),
        IncursionStatement::LockedOwnerNotice => format!(
            "{incident} The worktree that holds reservation {reservation_id} is locked. The reservation has {outstanding_incursions}. {commands} after reviewing the work."
        ),
        IncursionStatement::OwnerlessNotice => format!(
            "{incident} No live worktree holds reservation {reservation_id}, which has {outstanding_incursions}. {commands} after reviewing the work."
        ),
    }
}

/// Render one bypass marker recovered and filed during the current board read.
pub(crate) fn recovered_bypass_block(marker_name: &str) -> String {
    format!(
        "Recovered bypass marker {marker_name}: a bypass recorded earlier while the journal was unwritable has now been filed in the journal."
    )
}

/// Name the request that the holder blocks.
pub(crate) fn blocked_refusal_block(request: &str, detail: &str) -> RenderedOutputBlock {
    engine_message_block(
        &format!(
            "cargo-berth refused this {request} because another reservation holds the requested paths."
        ),
        detail,
    )
}

/// Render guidance for a successful edit whose session mapping is not reusable.
pub(crate) fn degraded_session_mapping_block(detail: &str) -> RenderedOutputBlock {
    RenderedOutputBlock {
        summary:
            "cargo-berth protected this edit, but later commands cannot reuse its session mapping."
                .to_owned(),
        detail:  detail.to_owned(),
    }
}

/// Render the stop used when nothing confirms whether a reported incursion is outstanding.
pub(crate) fn unverifiable_incursion_block() -> RenderedOutputBlock {
    RenderedOutputBlock {
        summary: "cargo-berth could not verify the live incursion state.".to_owned(),
        detail:  "STOP: the PostToolUse drift response named an incursion, but a current board read could not confirm whether it still needs resolution."
            .to_owned(),
    }
}

/// Render a released reservation whose integration evidence no longer proves its work is in trunk.
pub(crate) fn lost_integration_evidence_block(detail: &str) -> RenderedOutputBlock {
    RenderedOutputBlock {
        summary: "cargo-berth detected lost integration evidence for released work.".to_owned(),
        detail:  detail.to_owned(),
    }
}

/// Render every actionable board notice with the count computed from the rendered entries.
pub(crate) fn actionable_board_notices_block(details: &[String]) -> RenderedOutputBlock {
    RenderedOutputBlock {
        summary: format!(
            "cargo-berth found {} actionable coordination notice(s).",
            details.len()
        ),
        detail:  details.join("\n"),
    }
}

/// Render an orphaned outstanding reservation and its evidence-supported recovery commands.
pub(crate) fn orphaned_outstanding_block(
    reservation_id: &str,
    protected_tip: &str,
    recoverability: &str,
    recovery_commands: &[String],
) -> String {
    let commands = recovery_commands
        .iter()
        .map(|command| format!("`cargo-berth {command}`"))
        .collect::<Vec<_>>()
        .join(" or ");
    format!(
        "ORPHANED OUTSTANDING: reservation {reservation_id} at protected tip {protected_tip} is {recoverability}. Answer it with {commands} after reviewing the work."
    )
}

#[cfg(test)]
mod tests {
    use serde_json::Error;
    use serde_json::Value;

    use super::EmptyRenderedBlocks;
    use super::EnvelopePresentation;
    use super::NonEmptyRenderedBlocks;
    use super::actionable_board_notices_block;
    use super::ambiguous_first_touch_block;
    use super::automatic_widening_line;
    use super::coordination_identity_block;
    use super::engine_message_block;
    use super::first_touch_reservation_line;
    use super::lost_integration_evidence_block;
    use super::orphaned_outstanding_block;
    use super::outstanding_incursion_block;
    use super::replay_failure_block;
    use super::unverifiable_incursion_block;
    use crate::constants::IMMEDIATE_STOP_SUMMARY;
    use crate::verb::claim::PhaseReservationCandidate;

    const FRONT_END_CORPUS: &str = include_str!("../tests/fixtures/front_end_corpus.json");

    #[test]
    fn explicit_nothing_is_distinct_from_missing_presentation() {
        assert_ne!(
            EnvelopePresentation::nothing_to_show(),
            EnvelopePresentation::NotProvided
        );
    }

    #[test]
    fn explicit_nothing_keeps_the_frozen_wire_object() -> Result<(), Error> {
        const NOTHING_TO_SHOW_JSON: &str = r#"{"kind":"rendered_blocks","blocks":[]}"#;

        let presentation = EnvelopePresentation::NothingToShow;
        assert_eq!(serde_json::to_string(&presentation)?, NOTHING_TO_SHOW_JSON);
        assert_eq!(
            serde_json::from_str::<EnvelopePresentation>(NOTHING_TO_SHOW_JSON)?,
            presentation
        );
        Ok(())
    }

    #[test]
    fn empty_rendered_blocks_cannot_be_constructed() {
        assert_eq!(
            NonEmptyRenderedBlocks::try_from(Vec::new()),
            Err(EmptyRenderedBlocks)
        );
    }

    #[test]
    fn engine_message_block_keeps_the_engine_words() {
        let block = engine_message_block("Engine heading.", "Engine detail.");
        assert_eq!(block.summary, "Engine heading.");
        assert_eq!(block.detail, "Engine detail.");
    }

    #[test]
    fn ambiguous_first_touch_block_names_every_candidate() -> Result<(), Box<dyn std::error::Error>>
    {
        let first = "01a054d8-6797-7ec2-8907-07a71169d947";
        let second = "01a054d8-67f0-7d73-b6af-1c5016b1e9ef";
        let third = "01a054d8-67f0-7d73-b6af-1c5016b1e9f0";
        let block = ambiguous_first_touch_block(
            "Choose one reservation.",
            &[
                PhaseReservationCandidate::from_sessions(first.parse()?, vec!["phase-A".parse()?]),
                PhaseReservationCandidate::from_sessions(
                    second.parse()?,
                    vec!["phase-B".parse()?, "director".parse()?, "phase-B".parse()?],
                ),
                PhaseReservationCandidate::from_sessions(third.parse()?, Vec::new()),
            ],
        );
        assert_eq!(
            block.detail,
            format!(
                "Choose one reservation.\n\nReservations named by this response:\n\n- `{first}` (session phase-A)\n- `{second}` (sessions director, phase-B)\n- `{third}` (no session)"
            )
        );
        Ok(())
    }

    #[test]
    fn coordination_identity_block_carries_the_recovery_action() {
        let block = coordination_identity_block(
            "Identity rejected.",
            "stale_session_mapping",
            "Clear the mapping only after the work ends.",
        );
        assert_eq!(
            block.detail,
            "COORDINATION IDENTITY: stale_session_mapping. Clear the mapping only after the work ends."
        );
    }

    #[test]
    fn replay_failure_block_names_the_subject_and_command() {
        let block = replay_failure_block(
            "Invalid history.",
            "unknown_reservation",
            "reservation reservation-a",
            "/ledger/journal",
        );
        assert_eq!(
            block.detail,
            "REPLAY HARD STOP: unknown_reservation for reservation reservation-a. Review the cargo-berth journal at /ledger/journal. If the retained order is invalid and may be discarded, run `cargo-berth init --reinitialize-after-review --json`."
        );
        assert!(
            block
                .detail
                .contains("unknown_reservation for reservation reservation-a")
        );
        assert!(
            block
                .detail
                .contains("cargo-berth init --reinitialize-after-review --json")
        );
    }

    #[test]
    fn automatic_widening_line_names_the_reservation_and_paths() {
        let line = automatic_widening_line(
            "reservation-a",
            &["first.rs".to_owned(), "second.rs".to_owned()],
        );
        assert_eq!(
            line,
            "cargo-berth added first.rs, second.rs to reservation reservation-a"
        );
    }

    #[test]
    fn first_touch_reservation_line_names_the_paths_and_the_new_reservation() {
        let line =
            first_touch_reservation_line("reservation-a", &["crates/x/typography.rs".to_owned()]);
        assert_eq!(
            line,
            "cargo-berth reserved crates/x/typography.rs for this worktree (new reservation reservation-a)"
        );
    }

    #[test]
    fn outstanding_incursion_block_names_the_board_confirmed_incursion() {
        let block = outstanding_incursion_block(
            "reservation-a",
            &["foreign.rs".to_owned()],
            &["reservation-b".to_owned()],
            "incident-a",
            "",
        );
        assert!(block.contains("reservation reservation-a entered foreign.rs"));
        assert!(block.contains("incident incident-a"));
    }

    #[test]
    fn unverifiable_incursion_block_requires_an_immediate_stop() {
        let block = unverifiable_incursion_block();
        assert!(block.detail.starts_with("STOP:"));
    }

    #[test]
    fn lost_integration_evidence_block_preserves_the_recovery_command() {
        let block = lost_integration_evidence_block(
            "Run `cargo-berth resolve reservation-a --integrated-as trunk-a`.",
        );
        assert!(block.detail.contains("--integrated-as trunk-a"));
    }

    #[test]
    fn actionable_board_notices_block_counts_its_details() {
        let block = actionable_board_notices_block(&[
            "First notice.".to_owned(),
            "Second notice.".to_owned(),
        ]);
        assert_eq!(
            block.summary,
            "cargo-berth found 2 actionable coordination notice(s)."
        );
        assert_eq!(block.detail, "First notice.\nSecond notice.");
    }

    #[test]
    fn orphaned_outstanding_block_carries_every_recovery_command() {
        let block = orphaned_outstanding_block(
            "reservation-a",
            "protected-tip-a",
            "commit_unavailable",
            &[
                "resolve reservation-a --retire-orphan --why <reason>".to_owned(),
                "resolve reservation-a --abandon --why <reason>".to_owned(),
            ],
        );
        assert!(block.contains("--retire-orphan --why <reason>"));
        assert!(block.contains("--abandon --why <reason>"));
    }

    #[test]
    fn corpus_contains_the_fifty_independent_rendering_cases() -> Result<(), String> {
        let corpus = parsed_front_end_corpus()?;
        let entries = corpus["entries"]
            .as_array()
            .ok_or_else(|| "front-end corpus should contain entries".to_owned())?;
        let unfamiliar_fallbacks = entries
            .iter()
            .filter(|entry| {
                entry["expected"]["stdout"]
                    .as_str()
                    .is_some_and(|stdout| stdout.contains("does not yet render"))
            })
            .count();
        assert_eq!(entries.len(), 50);
        assert_eq!(unfamiliar_fallbacks, 3);
        Ok(())
    }

    #[test]
    fn corpus_generic_message_matches_the_named_engine_block() -> Result<(), String> {
        let block = engine_message_block(
            "cargo-berth could not establish coordination state after Bash.",
            "An outcome this installation has never been told about.",
        );
        assert_corpus_stdout_block(
            "test_every_hook_route_states_the_engines_words_for_an_unfamiliar_response#7",
            &block,
        )
    }

    #[test]
    fn corpus_widening_matches_the_named_engine_block() -> Result<(), String> {
        let line = automatic_widening_line("reservation-widened", &["widened.rs".to_owned()]);
        let block = engine_message_block(&line, &line);
        assert_corpus_stdout_block("test_incursion_board_read_cost_is_constant#4", &block)
    }

    #[test]
    fn corpus_outstanding_incursion_matches_the_named_engine_block() -> Result<(), String> {
        let detail = outstanding_incursion_block(
            "reservation-straying",
            &["path-0.rs".to_owned()],
            &["foreign-0".to_owned()],
            "incident-0",
            "",
        );
        let block = engine_message_block(IMMEDIATE_STOP_SUMMARY, &detail);
        assert_corpus_stdout_block("test_outstanding_incursion_emits_stop_text", &block)
    }

    #[test]
    fn corpus_unverifiable_incursion_matches_the_named_engine_block() -> Result<(), String> {
        let block = unverifiable_incursion_block();
        assert_corpus_stdout_block("test_invalid_live_board_fails_closed", &block)
    }

    #[test]
    fn corpus_ambiguity_matches_the_named_engine_block() -> Result<(), String> {
        let corpus = parsed_front_end_corpus()?;
        let entry = corpus_entry(
            &corpus,
            "test_pre_edit_renders_an_ambiguous_first_touch_from_the_engine_message",
        )?;
        let message = entry["engine_responses"]["check"]["body"]["message"]
            .as_str()
            .ok_or_else(|| "ambiguity corpus response should carry a message".to_owned())?;
        let candidates = vec![
            PhaseReservationCandidate::from_sessions(
                "01a054d8-6797-7ec2-8907-07a71169d947"
                    .parse()
                    .map_err(|error| format!("{error}"))?,
                Vec::new(),
            ),
            PhaseReservationCandidate::from_sessions(
                "01a054d8-67f0-7d73-b6af-1c5016b1e9ef"
                    .parse()
                    .map_err(|error| format!("{error}"))?,
                Vec::new(),
            ),
        ];
        let block = ambiguous_first_touch_block(message, &candidates);
        let expected_stderr = entry["expected"]["stderr"]
            .as_str()
            .ok_or_else(|| "ambiguity corpus entry should carry expected stderr".to_owned())?;
        assert_eq!(expected_stderr.trim_end_matches('\n'), block.detail);
        Ok(())
    }

    #[test]
    fn corpus_replay_failure_matches_the_named_engine_block() -> Result<(), String> {
        let block = replay_failure_block(
            "cargo-berth stopped on invalid reservation history after Bash.",
            "unknown_reservation",
            "reservation 01991f4d-77d8-7f5f-9a1f-000000000001",
            "/ledger/journal",
        );
        assert_corpus_stdout_block(
            "test_typed_replay_failure_routes_without_message_in_every_consumer#2",
            &block,
        )
    }

    #[test]
    fn corpus_lost_evidence_matches_the_named_engine_block() -> Result<(), String> {
        let entry_name = "test_hooks_render_both_lost_evidence_recoveries";
        let detail = corpus_stdout_context(entry_name)?;
        let block = lost_integration_evidence_block(&detail);
        assert_corpus_stdout_block(entry_name, &block)
    }

    #[test]
    fn corpus_orphan_recovery_matches_the_named_engine_blocks() -> Result<(), String> {
        let first = orphaned_outstanding_block(
            "01a057cf-550b-7e81-a469-a0dc171c82af",
            "c13950fb8e8eb52e6ecdd9e0e2d70da8e358ab1d",
            "recoverable_from_branch",
            &["resolve 01a057cf-550b-7e81-a469-a0dc171c82af --recovered".to_owned()],
        );
        let second = orphaned_outstanding_block(
            "01a057cf-576a-79b2-b292-c29fd9d77620",
            "812d1b215ec9a351334cff53148a69e4ee4a0fb2",
            "recoverable_from_branch",
            &["resolve 01a057cf-576a-79b2-b292-c29fd9d77620 --recovered".to_owned()],
        );
        let block = actionable_board_notices_block(&[first, second]);
        assert_corpus_stdout_block(
            "test_session_start_renders_real_orphan_recovery_actions",
            &block,
        )
    }

    fn assert_corpus_stdout_block(
        entry_name: &str,
        block: &super::RenderedOutputBlock,
    ) -> Result<(), String> {
        let corpus = parsed_front_end_corpus()?;
        let entry = corpus_entry(&corpus, entry_name)?;
        let stdout = entry["expected"]["stdout"]
            .as_str()
            .ok_or_else(|| format!("{entry_name} should carry expected stdout"))?;
        let rendered = serde_json::from_str::<Value>(stdout)
            .map_err(|error| format!("{entry_name} stdout should be JSON: {error}"))?;
        assert_eq!(
            rendered["systemMessage"].as_str(),
            Some(block.summary.as_str())
        );
        assert_eq!(
            rendered["hookSpecificOutput"]["additionalContext"].as_str(),
            Some(block.detail.as_str())
        );
        Ok(())
    }

    fn corpus_stdout_context(entry_name: &str) -> Result<String, String> {
        let corpus = parsed_front_end_corpus()?;
        let entry = corpus_entry(&corpus, entry_name)?;
        let stdout = entry["expected"]["stdout"]
            .as_str()
            .ok_or_else(|| format!("{entry_name} should carry expected stdout"))?;
        let rendered = serde_json::from_str::<Value>(stdout)
            .map_err(|error| format!("{entry_name} stdout should be JSON: {error}"))?;
        rendered["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| format!("{entry_name} should carry additional context"))
    }

    fn parsed_front_end_corpus() -> Result<Value, String> {
        serde_json::from_str(FRONT_END_CORPUS)
            .map_err(|error| format!("front-end corpus should parse: {error}"))
    }

    fn corpus_entry<'corpus>(
        corpus: &'corpus Value,
        entry_name: &str,
    ) -> Result<&'corpus Value, String> {
        corpus["entries"]
            .as_array()
            .ok_or_else(|| "front-end corpus should contain entries".to_owned())?
            .iter()
            .find(|entry| entry["name"].as_str() == Some(entry_name))
            .ok_or_else(|| format!("front-end corpus should contain {entry_name}"))
    }
}
