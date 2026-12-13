//! Compare next outcomes and apply their effects to a copy of the initial state.

#[path = "support/ledger_revision.rs"]
mod ledger_revision;
#[path = "../src/stage_times_constants.rs"]
mod stage_times_constants;
#[path = "support/parity.rs"]
mod support;

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::path::PathBuf;
use std::process::Output;
use std::time::Duration;

use cargo_berth_test_support::FixtureCommand;
use cargo_berth_test_support::fixture_tempdir;
use ledger_revision::observed_revision;
use rusqlite::Connection;
use serde::Deserialize;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Map;
use serde_json::Value;
use serde_json::json;
use stage_times_constants::STAGE_TIMES_ENV;
use stage_times_constants::STAGE_TIMES_SCHEMA;
use support::ParityPython;
use support::STATE_DIRECTORY;
use support::TestResult;
use support::output_with_input;
use support::parity_checkout;
use support::process::start;

const ORACLE: &[u8] = include_bytes!("next/oracle.py");
const GIT_REPLAY_DELAY: Duration = Duration::from_secs(2);
const STAGE_ROUNDING_TOLERANCE_SECONDS: f64 = 1e-9;

#[derive(Deserialize)]
struct StageReport {
    schema:        u32,
    total_seconds: f64,
    stages:        Vec<StageTime>,
}

#[derive(Deserialize)]
struct StageTime {
    name:    String,
    seconds: f64,
}

#[derive(Debug)]
enum ProgramRecordFormat {
    WithKind,
    Legacy,
}

#[derive(Deserialize)]
struct NextCase {
    name:           String,
    unit:           String,
    #[serde(default)]
    staff_source:   StaffSource,
    decisions_read: Option<Vec<DecisionRead>>,
    #[serde(flatten)]
    expected:       ExpectedResult,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct DecisionRead {
    path:       String,
    sha256:     String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    store:      Option<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    production: Option<String>,
    source:     DecisionReadSource,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum DecisionReadSource {
    Scan,
    Direct,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StaffSource {
    #[default]
    Local,
    CaseFile,
    Remote,
    RemoteNamedHome(PathBuf),
    RemoteEmptyHome(PathBuf),
}

#[derive(Deserialize)]
#[serde(tag = "expectation", rename_all = "snake_case")]
enum ExpectedResult {
    Parity {
        outcome:  Value,
        observed: Value,
        before:   Box<Projection>,
        after:    Box<Projection>,
        effects:  Vec<Value>,
        notes:    Vec<Value>,
    },
    Refusal {
        exit_code:  i32,
        diagnostic: Vec<String>,
    },
    OutcomeOnly {
        outcome: Value,
    },
}

#[derive(Debug, Deserialize, Eq, PartialEq)]
struct Projection {
    tickets:           BTreeMap<String, Map<String, Value>>,
    sync_waits:        BTreeSet<String>,
    pending_sync:      PendingSync,
    ticket_counter:    i64,
    #[serde(default)]
    findings:          BTreeMap<String, FindingRow>,
    #[serde(default)]
    judgments:         JudgmentsById,
    #[serde(default)]
    decision_commands: Vec<Vec<String>>,
    #[serde(default)]
    decision_files:    BTreeMap<PathBuf, Vec<u8>>,
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
struct FindingRow {
    path:                 String,
    line:                 usize,
    state:                String,
    build_ticket:         String,
    followed_at:          String,
    followed_from:        String,
    followed_from_line:   i64,
    followed_from_commit: String,
    declaration_gone_at:  String,
    waive_provenance:     String,
    waived_by:            String,
    updated_at:           String,
    built_at:             String,
    person_read_by:       String,
}

#[derive(Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(try_from = "BTreeMap<String, JudgmentRow>")]
struct JudgmentsById(BTreeMap<i64, JudgmentRow>);

impl TryFrom<BTreeMap<String, JudgmentRow>> for JudgmentsById {
    type Error = std::num::ParseIntError;

    fn try_from(rows: BTreeMap<String, JudgmentRow>) -> Result<Self, Self::Error> {
        rows.into_iter()
            .map(|(id, row)| Ok((id.parse()?, row)))
            .collect::<Result<_, _>>()
            .map(Self)
    }
}

#[derive(Debug, Deserialize, Eq, PartialEq)]
struct JudgmentRow {
    rule:           String,
    path:           String,
    verdict:        String,
    verdict_detail: String,
    recorded_at:    String,
}

#[derive(Debug, Deserialize, Eq, PartialEq)]
#[serde(untagged)]
enum PendingSync {
    Present(String),
    Absent,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Effect {
    AdvanceTicketCounter {
        value: i64,
    },
    TicketAdd {
        row: Map<String, Value>,
    },
    TicketAssign {
        ticket: String,
        branch: String,
    },
    TicketDrop {
        ticket: String,
    },
    WaitForSync {
        unit: String,
    },
    ClearSyncWait {
        unit: String,
    },
    WritePendingSync {
        target: String,
    },
    DeletePendingSync,
    FollowDeclarations {
        tip:      String,
        outcomes: Vec<FollowedFinding>,
    },
    Waive {
        finding_ids: Vec<String>,
        reason:      String,
    },
    Close {
        issue:  String,
        reason: String,
    },
    Refresh {
        issue:  String,
        parent: String,
    },
    Start {
        issue: String,
    },
    Renumber,
}

#[derive(Deserialize)]
struct FollowedFinding {
    finding_id:    String,
    anchor:        Anchor,
    declaration:   FollowOutcome,
    site_evidence: SiteProof,
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Anchor {
    Anchored { commit: String },
    NeedsJudgment,
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum FollowOutcome {
    DeclarationMoved { path: String, line: usize },
    DeclarationRemoved,
    DeclarationRenamed { path: String, line: usize },
    FindingSite,
    DeclarationNotRead,
    DeclarationInPlace,
    DeclaredInSeveralFiles,
    DeclaredInAnotherCrate,
    DeclarationGoneFromFile,
    RenameAwaitingApproval,
    KeptForOpenBuild,
    TraitIdentityUncertain,
    OutsideRenameUnresolved,
    StatementNotFollowed,
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum SiteProof {
    Unchanged {
        site: SiteCoordinate,
    },
    #[serde(other)]
    UnchangedNotProved,
}

#[derive(Deserialize)]
struct SiteCoordinate {
    path: String,
    line: usize,
}

struct DecisionReplay<'a> {
    checkout: &'a ParityPython,
    root:     &'a Path,
    case:     &'a Path,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum DecisionReplayEffect<'a> {
    Refresh {
        issue:  &'a str,
        parent: &'a str,
    },
    Waive {
        finding_ids: &'a [String],
        reason:      &'a str,
        updated_at:  &'a str,
    },
}

#[derive(Debug, Eq, PartialEq)]
enum Entry {
    Directory,
    File(Vec<u8>),
    Symlink(PathBuf),
}

#[test]
fn parity_next_selects_new_retained_and_structure_tickets() -> TestResult<()> {
    compare_group("selected")
}

#[test]
fn parity_next_reports_exclusive_stage_times_without_changing_the_reply() -> TestResult<()> {
    let fixture = fixture_tempdir("cargo-style-next-timing-");
    let root = fixture.path();
    let reports = root.join("reports");
    fs::create_dir(&reports)?;
    let unset = root.join("unset-state");
    let empty = root.join("empty-state");
    let timed = root.join("timed-state");
    let fresh_stores = [unset.as_path(), empty.as_path(), timed.as_path()];
    let mut refusal = FixtureCommand::new(env!("CARGO_BIN_EXE_cargo-style"));
    refusal.current_dir(&reports).arg("next");
    check_stage_report(
        &mut refusal,
        &reports,
        fresh_stores,
        1,
        &["request", "reply"],
    )?;

    let checkout = parity_checkout()?;
    let cases = oracle_cases(&checkout, root, "selected")?;
    let selected = cases
        .iter()
        .find(|case| case.name == "new-read")
        .ok_or("no new-read case")?;
    let directory = root.join(&selected.name);
    let mut command = next_command(root, &directory, &selected.unit, StaffSource::Local)?;
    install_replay_git_wrapper(&mut command, root, &directory.join("repo"))?;
    check_stage_report(
        &mut command,
        &reports,
        fresh_stores,
        0,
        &["request", "ledger", "git", "cache", "selection", "reply"],
    )?;

    let answers = StoredAnswers {
        root,
        directory: &directory,
        unit: &selected.unit,
        store: &timed,
    };
    answers.mark_reply()?;
    command.env("FIXTURE_GIT_DELAY", GIT_REPLAY_DELAY.as_secs().to_string());
    for format in [ProgramRecordFormat::WithKind, ProgramRecordFormat::Legacy] {
        if matches!(format, ProgramRecordFormat::Legacy) {
            answers.remove_saved_program_kinds()?;
        }
        let (stored, report) = check_stage_report(
            &mut command,
            &reports,
            [&timed; 3],
            0,
            &["request", "ledger", "git", "cache", "reply"],
        )?;
        assert_eq!(stored, STORED_MARK_LINE, "{format:?}");
        let stages: BTreeMap<_, _> = report
            .stages
            .iter()
            .map(|stage| (stage.name.as_str(), stage.seconds))
            .collect();
        let delay = GIT_REPLAY_DELAY.as_secs_f64();
        assert!(stages["git"] >= delay, "{format:?}: {stages:?}");
        assert!(stages["cache"] < delay, "{format:?}: {stages:?}");
    }
    Ok(())
}

fn install_replay_git_wrapper(
    command: &mut FixtureCommand,
    root: &Path,
    repo: &Path,
) -> TestResult<()> {
    let bin = root.join("replay-git");
    fs::create_dir(&bin)?;
    let git = bin.join("git");
    fs::write(
        &git,
        format!(
            r#"#!/bin/sh
export PATH="$FIXTURE_GIT_PATH"
if [ -n "${{FIXTURE_GIT_DELAY:-}}" ] && [ -n "${{{STAGE_TIMES_ENV}:-}}" ] &&
    [ "$#" -eq 3 ] && [ "$1" = "-C" ] && [ "$2" = "$FIXTURE_REPLAY_REPO" ] && [ "$3" = "remote" ]; then
    sleep "$FIXTURE_GIT_DELAY" || exit
fi
exec git "$@"
"#
        ),
    )?;
    fs::set_permissions(&git, fs::Permissions::from_mode(0o700))?;
    let path = env::var_os("PATH").ok_or("PATH is unset")?;
    let search_path = env::join_paths(std::iter::once(bin).chain(env::split_paths(&path)))?;
    command
        .env("PATH", search_path)
        .env("FIXTURE_GIT_PATH", path)
        .env("FIXTURE_REPLAY_REPO", repo)
        .env_remove("FIXTURE_GIT_DELAY");
    Ok(())
}

fn check_stage_report(
    command: &mut FixtureCommand,
    reports: &Path,
    [unset, empty, timed_store]: [&Path; 3],
    exit_code: i32,
    active: &[&str],
) -> TestResult<(Vec<u8>, StageReport)> {
    let baseline = start(
        command
            .env_remove(STAGE_TIMES_ENV)
            .env(STATE_DIRECTORY, unset),
    )?
    .wait_with_output()?;
    assert_eq!(fs::read_dir(reports)?.count(), 0);
    let empty =
        start(command.env(STAGE_TIMES_ENV, "").env(STATE_DIRECTORY, empty))?.wait_with_output()?;
    assert_eq!(fs::read_dir(reports)?.count(), 0);
    assert_eq!(baseline.status, empty.status);
    assert_eq!(baseline.stdout, empty.stdout);
    assert_eq!(baseline.stderr, empty.stderr);

    let mut child = start(
        command
            .env(STAGE_TIMES_ENV, reports)
            .env(STATE_DIRECTORY, timed_store),
    )?;
    let pid = child.child_mut().id();
    let timed = child.wait_with_output()?;
    assert_eq!(
        timed.status.code(),
        Some(exit_code),
        "{}",
        String::from_utf8_lossy(&timed.stderr)
    );
    assert_eq!(baseline.status, timed.status);
    assert_eq!(baseline.stdout, timed.stdout);
    assert_eq!(baseline.stderr, timed.stderr);

    let path = reports.join(format!("cargo-style-{pid}.json"));
    let report: StageReport = serde_json::from_slice(&fs::read(&path)?)?;
    fs::remove_file(path)?;
    assert_eq!(fs::read_dir(reports)?.count(), 0);
    assert_eq!(report.schema, STAGE_TIMES_SCHEMA);
    let names: Vec<_> = report
        .stages
        .iter()
        .map(|stage| stage.name.as_str())
        .collect();
    assert_eq!(
        names,
        [
            "request",
            "ledger",
            "git",
            "cache",
            "facts",
            "selection",
            "reply"
        ]
    );
    assert!(report.total_seconds > 0.0);
    for stage in &report.stages {
        assert!(stage.seconds >= 0.0, "negative time in {}", stage.name);
        if active.contains(&stage.name.as_str()) {
            assert!(stage.seconds > 0.0, "no time in {}", stage.name);
        }
    }
    let stage_sum = report.stages.iter().map(|stage| stage.seconds).sum::<f64>();
    assert!(
        (stage_sum - report.total_seconds).abs() <= STAGE_ROUNDING_TOLERANCE_SECONDS,
        "stages sum to {stage_sum}, total is {}",
        report.total_seconds,
    );
    Ok((timed.stdout, report))
}

#[test]
fn parity_next_reads_read_windows_and_crate_targets() -> TestResult<()> {
    compare_group("phase-read")
}

#[test]
fn parity_next_reads_structure_held_and_waived_findings() -> TestResult<()> {
    compare_group("phase-structure")
}

#[test]
fn parity_next_reads_proposal_cells_scope_needs_and_widened_paths() -> TestResult<()> {
    compare_group("phase-proposal")
}

#[test]
fn parity_next_drops_or_keeps_queued_tickets() -> TestResult<()> { compare_group("queued") }

#[test]
fn parity_next_resumes_assigned_tickets_at_capacity() -> TestResult<()> {
    compare_group("resume-capacity")
}

#[test]
fn parity_next_resumes_assigned_tickets_with_pending_sync() -> TestResult<()> {
    compare_group("resume-pending-sync")
}

#[test]
fn parity_next_waits_for_checkpoint_footprints() -> TestResult<()> { compare_group("merge") }

#[test]
fn parity_next_waits_when_the_synced_tip_is_missing_or_outside_main() -> TestResult<()> {
    compare_group("sync-tip-state")
}

#[test]
fn parity_next_waits_when_main_moves_or_changes_a_ticket_file() -> TestResult<()> {
    compare_group("sync-main-changes")
}

#[test]
fn parity_next_reports_an_unsynced_change_to_a_unit_file() -> TestResult<()> {
    compare_group("sync-unit-file")
}

#[test]
fn parity_next_rechecks_the_board_after_a_sync_wait() -> TestResult<()> {
    compare_group("sync-second-board")
}

#[test]
fn parity_next_waits_for_structure_when_no_work_is_ready() -> TestResult<()> {
    compare_group("idle-structure")
}

#[test]
fn parity_next_reports_when_the_style_branch_or_unit_needs_sync() -> TestResult<()> {
    compare_group("idle-style-branch")
}

#[test]
fn parity_next_reports_idle_families_and_an_unavailable_board() -> TestResult<()> {
    compare_group("idle-family-and-board")
}

#[test]
fn parity_next_builds_an_approved_decision() -> TestResult<()> {
    compare_group("approved-decision-build")
}

#[test]
fn parity_next_builds_a_queued_proposal() -> TestResult<()> {
    compare_group("queued-proposal-build")
}

#[test]
fn parity_next_waits_for_structure_on_a_build_turn() -> TestResult<()> {
    compare_group("build-turn-structure-wait")
}

#[test]
fn parity_next_checks_queued_reads_and_legacy_proposals_during_decision_build() -> TestResult<()> {
    compare_group("queued-reads-with-decisions")
}

#[test]
fn parity_next_limits_the_number_of_structure_files_in_a_decision_batch() -> TestResult<()> {
    compare_group("decision-batch-files")
}

#[test]
fn parity_next_limits_read_lines_in_a_decision_batch() -> TestResult<()> {
    compare_group("decision-batch-lines")
}

#[test]
fn parity_next_includes_the_secondary_rule_in_a_decision_batch() -> TestResult<()> {
    compare_group("decision-batch-secondary-rule")
}

#[test]
fn parity_next_drops_extra_tickets_for_a_queued_proposal() -> TestResult<()> {
    compare_group("queued-proposal-drops-extras")
}

#[test]
fn parity_next_saves_a_sync_wait_on_a_build_turn() -> TestResult<()> {
    compare_group("build-turn-saved-waits")
}

#[test]
fn parity_next_keeps_queued_structure_on_a_build_turn() -> TestResult<()> {
    compare_group("build-turn-queued-structure")
}

#[test]
fn parity_next_checks_the_decision_owner_and_rule_family() -> TestResult<()> {
    compare_group("decision-owner-and-family")
}

#[test]
fn parity_next_checks_decision_ownership_in_a_former_store() -> TestResult<()> {
    compare_group("decision-former-store")
}

#[test]
fn parity_next_checks_decision_approval_and_the_finding_pin() -> TestResult<()> {
    compare_group("decision-approval-and-pin")
}

#[test]
fn parity_next_follows_a_moved_declaration() -> TestResult<()> {
    compare_group("follow-moved-declaration")
}

#[test]
fn parity_next_applies_withdrawals_during_declaration_follow() -> TestResult<()> {
    compare_group("follow-withdrawals")
}

#[test]
fn parity_next_handles_a_missing_decision_body_during_declaration_follow() -> TestResult<()> {
    compare_group("follow-missing-body")
}

#[test]
fn parity_next_waits_for_approval_before_following_a_rename() -> TestResult<()> {
    compare_group("follow-unapproved-rename")
}

#[test]
fn parity_next_keeps_a_declaration_filed_when_several_files_match() -> TestResult<()> {
    compare_group("left-several-files")
}

#[test]
fn parity_next_keeps_a_declaration_filed_when_it_moves_to_another_crate() -> TestResult<()> {
    compare_group("left-another-crate")
}

#[test]
fn parity_next_keeps_a_finding_filed_when_its_declaration_is_missing() -> TestResult<()> {
    compare_group("left-missing-declaration")
}

#[test]
fn parity_next_checks_waivers_for_removed_and_moved_sites() -> TestResult<()> {
    compare_group("decision-waive-absent-sites")
}

#[test]
fn parity_next_checks_waivers_against_a_later_judgment() -> TestResult<()> {
    compare_group("decision-waive-later-judgment")
}

#[test]
fn parity_next_waives_the_newest_held_judgment() -> TestResult<()> {
    compare_group("decision-waive-held-judgment")
}

#[test]
fn parity_next_checks_decision_scope_and_rank() -> TestResult<()> {
    compare_group("decision-scope-and-rank")
}

#[test]
fn parity_next_checks_decision_rank_exemptions() -> TestResult<()> {
    compare_group("decision-rank-exemption")
}

#[test]
fn parity_next_waits_for_pending_structure_and_busy_files() -> TestResult<()> {
    compare_group("decision-structure-and-busy")
}

#[test]
fn parity_next_checks_unsynced_files_and_busy_footprints_for_decisions() -> TestResult<()> {
    compare_group("decision-unsynced-and-footprint")
}

#[test]
fn parity_next_returns_decision_checkpoint_and_sync_waits() -> TestResult<()> {
    compare_group("decision-wait")
}

#[test]
fn parity_next_checks_queued_structure_with_an_approved_finding() -> TestResult<()> {
    compare_group("queued-structure-decision")
}

#[test]
fn parity_next_waits_for_a_queued_proposal_reference_added_on_main() -> TestResult<()> {
    compare_group("queued-proposal-main-reference")
}

#[test]
fn parity_refused_queued_renames_do_not_block_on_checkpoint_or_sync() -> TestResult<()> {
    compare_group("refused-queued-renames")
}

#[test]
fn parity_next_refuses_a_queued_rename_that_reuses_a_path() -> TestResult<()> {
    compare_group("queued-rename-reused-path")
}

#[test]
fn parity_next_cleans_up_an_invalid_queued_rename() -> TestResult<()> {
    compare_group("queued-rename-cleanup")
}

#[test]
fn parity_next_skips_an_unparsed_rename_when_it_forms_new_work() -> TestResult<()> {
    compare_group("new-proposal-skips-unparsed-rename")
}

#[test]
fn parity_next_selects_a_read_after_a_waiver_releases_rank() -> TestResult<()> {
    compare_group("waiver-releases-rank")
}

#[test]
fn parity_next_waits_for_a_reserved_split_destination_named_in_the_finding() -> TestResult<()> {
    compare_group("reserved-split-destination")
}

#[test]
fn parity_next_waits_for_structure_at_crate_source_relative_split_destinations() -> TestResult<()> {
    compare_group("split-destinations-structure")
}

#[test]
fn parity_next_keeps_a_followed_finding_after_its_queued_proposal_drops() -> TestResult<()> {
    compare_group("drop-keeps-followed-finding")
}

#[test]
fn parity_next_follows_a_released_finding_on_the_second_board_read() -> TestResult<()> {
    compare_group("follow-after-queue-drop")
}

#[test]
fn parity_next_rechecks_site_evidence_after_dropping_a_lower_rank_ticket() -> TestResult<()> {
    compare_group("site-after-queue-drop")
}

#[test]
fn parity_next_checks_the_followed_site_before_taking_a_queued_proposal() -> TestResult<()> {
    compare_group("queued-rank-after-follow")
}

#[test]
fn parity_next_keeps_a_queued_proposal_when_another_unit_holds_its_need() -> TestResult<()> {
    compare_group("queued-proposal-blocked-need")
}

#[test]
fn parity_next_reports_rank_waits_at_a_followed_path() -> TestResult<()> {
    compare_group("rank-notes-after-follow")
}

#[test]
fn parity_next_selects_coverage_on_a_path_released_by_follow() -> TestResult<()> {
    compare_group("coverage-after-follow")
}

#[test]
fn parity_next_selects_a_decision_candidate_at_a_free_followed_path() -> TestResult<()> {
    compare_group("candidates-after-follow")
}

#[test]
fn parity_next_admits_a_decision_when_follow_holds_the_stale_structure_cell() -> TestResult<()> {
    compare_group("stale-structure-after-follow")
}

#[test]
fn parity_next_checks_removal_history_at_a_followed_destination() -> TestResult<()> {
    compare_group("followed-site-removals")
}

#[test]
fn parity_next_checks_a_stored_finding_against_divergent_history() -> TestResult<()> {
    compare_group("stored-site-divergent-history")
}

#[test]
fn parity_next_checks_removal_and_legacy_history_for_a_stored_finding() -> TestResult<()> {
    compare_group("stored-site-removal-and-legacy-history")
}

#[test]
fn parity_next_checks_the_holder_pin_and_fingerprint_for_a_stored_finding() -> TestResult<()> {
    compare_group("stored-site-holder-pin-and-fingerprint")
}

#[test]
fn parity_next_checks_the_holder_ancestry_for_a_stored_finding() -> TestResult<()> {
    compare_group("stored-site-holder-ancestry")
}

#[test]
fn parity_next_checks_if_the_holder_predates_removal_of_a_stored_finding_site() -> TestResult<()> {
    compare_group("stored-site-holder-removal")
}

#[test]
fn parity_next_checks_manifest_inputs_for_a_stored_finding() -> TestResult<()> {
    compare_group("stored-site-manifest-inputs")
}

#[test]
fn parity_next_checks_explicit_inputs_for_a_stored_finding() -> TestResult<()> {
    compare_group("stored-site-explicit-inputs")
}

#[test]
fn parity_next_checks_the_holder_file_scope_for_a_stored_finding() -> TestResult<()> {
    compare_group("stored-site-file-scope")
}

#[test]
fn parity_next_checks_rule_pins_and_generations_for_a_stored_finding() -> TestResult<()> {
    compare_group("stored-site-pins")
}

#[test]
fn parity_next_reports_rank_for_a_released_finding_without_a_pending_cell() -> TestResult<()> {
    compare_group("rank-after-queue-drop")
}

#[test]
fn parity_next_keeps_the_values_exemption_in_a_spaced_test_attribute() -> TestResult<()> {
    compare_group("spaced-test-attribute")
}

#[test]
fn parity_next_uses_rank_order_for_decision_rank_notes() -> TestResult<()> {
    compare_group("decision-rank-order")
}

#[test]
fn parity_next_skips_a_decision_when_the_rule_link_cannot_be_read() -> TestResult<()> {
    compare_group("refresh-without-origin")
}

#[test]
fn parity_next_uses_the_original_finding_path_for_rank_when_the_queue_is_empty() -> TestResult<()> {
    compare_group("rank-before-unqueued-follow")
}

#[test]
fn parity_next_sets_the_build_time_for_a_followed_rename() -> TestResult<()> {
    compare_group("followed-rename-new-build-time")
}

#[test]
fn parity_next_keeps_the_saved_build_time_for_a_followed_rename() -> TestResult<()> {
    compare_group("followed-rename-saved-build-time")
}

#[test]
fn parity_next_refuses_a_missing_pushed_branch_point() -> TestResult<()> {
    compare_group("missing-branch")
}

#[test]
fn parity_next_checks_decision_store_ownership() -> TestResult<()> {
    let checkout = parity_checkout()?;
    let fixture = fixture_tempdir("cargo-style-decision-stores-");
    let root = fixture.path();
    for case in oracle_cases(&checkout, root, "decision-stores")? {
        if case.name == "decision-in-former-store" {
            check_document_history_without_temp(root, &root.join(&case.name), &case.unit)?;
        }
        compare_case(&checkout, root, case)?;
    }
    Ok(())
}

fn check_document_history_without_temp(
    root: &Path,
    directory: &Path,
    unit: &str,
) -> TestResult<()> {
    let registered = run_next(root, directory, unit, StaffSource::Local)?;
    assert!(
        registered.status.success(),
        "{}",
        String::from_utf8_lossy(&registered.stderr)
    );
    let _ = git(root, &["init", "-qb", "main"])?;
    let doc = root.join("production.md");
    let current = fs::read_to_string(&doc)?;
    let former = directory.join("former-proposals");
    fs::write(
        &doc,
        format!("{current}\n- **Proposals:** `{}`\n", former.display()),
    )?;
    let _ = git(root, &["add", "--", "production.md"])?;
    let _ = git(root, &["commit", "-qm", "Record the former proposal store"])?;
    fs::write(&doc, current)?;
    let _ = git(
        root,
        &["commit", "-qam", "Remove the former proposal store"],
    )?;
    fs::remove_dir_all(directory.join("showrunners/review-folders"))?;

    let fallback = output_with_input(
        next_command(root, directory, unit, StaffSource::Local)?
            .env("TMPDIR", root.join("missing-temp"))
            .env(STATE_DIRECTORY, root.join("fallback-state")),
        &[],
    )?;
    assert_eq!(fallback.stderr, registered.stderr);
    assert_eq!(fallback.status, registered.status);
    assert_eq!(fallback.stdout, registered.stdout);
    Ok(())
}

#[test]
fn parity_next_checks_legacy_decision_store_ownership() -> TestResult<()> {
    compare_group("legacy-decision-stores")
}

#[test]
fn parity_next_reads_former_decision_store_without_production_document() -> TestResult<()> {
    compare_group("former-decision-store-without-document")
}

#[test]
fn parity_next_reads_queued_decision_outside_the_stores() -> TestResult<()> {
    compare_group("queued-decision-outside-stores")
}

#[test]
fn parity_next_scans_queued_decision_named_dot_md() -> TestResult<()> {
    compare_group("queued-decision-named-dot-md")
}

#[test]
fn parity_next_skips_symlinked_archive_subdirectories() -> TestResult<()> {
    compare_group("linked-decision-archive")
}

#[test]
fn parity_next_resolves_relative_decision_stores_from_the_checkout() -> TestResult<()> {
    compare_group("relative-decision-store")
}

#[test]
fn parity_next_resolves_relative_decision_stores_with_git_work_tree() -> TestResult<()> {
    let checkout = parity_checkout()?;
    let fixture = fixture_tempdir("cargo-style-decision-work-tree-");
    let root = fixture.path();
    for case in oracle_cases(&checkout, root, "relative-decision-store")? {
        let work_tree = root.join(&case.name).join("repo");
        compare_case_with_work_tree(&checkout, root, case, Some(&work_tree))?;
    }
    Ok(())
}

#[test]
fn parity_next_keeps_legacy_decisions_when_staff_has_a_visitor() -> TestResult<()> {
    compare_group("visitor-staff")
}

#[test]
fn parity_next_reads_staff_from_the_remote_authority() -> TestResult<()> {
    compare_group("remote-staff")
}

#[test]
fn parity_next_refuses_an_unsupported_staff_schema() -> TestResult<()> {
    compare_group("unsupported-staff-schema")
}

#[test]
fn parity_next_checks_the_merged_predecessors_footprint() -> TestResult<()> {
    compare_group("merged-predecessor")
}

#[test]
fn parity_next_expands_a_merged_predecessors_reference_paths() -> TestResult<()> {
    compare_group("merged-predecessor-reference")
}

#[test]
fn parity_next_checks_the_reservation_for_an_empty_structure_ticket() -> TestResult<()> {
    compare_group("crate-reservation")
}

#[test]
fn parity_next_preserves_all_rules_of_a_retained_listed_ticket() -> TestResult<()> {
    compare_group("retained-listed")
}

#[test]
fn parity_next_advances_the_ticket_counter_and_refuses_legacy_ids() -> TestResult<()> {
    compare_group("ticket-counter")
}

#[test]
fn parity_next_returns_a_stored_answer_only_while_its_inputs_hold() -> TestResult<()> {
    let checkout = parity_checkout()?;
    let fixture = fixture_tempdir("cargo-style-next-");
    let root = fixture.path();
    let case = oracle_cases(&checkout, root, "selected")?
        .into_iter()
        .find(|case| {
            matches!(case.staff_source, StaffSource::Local)
                && matches!(case.expected, ExpectedResult::Parity { .. })
        })
        .ok_or("the selected group has no parity case with local staff")?;
    let answers = StoredAnswers {
        root,
        directory: &root.join(&case.name),
        unit: &case.unit,
        store: &root.join("store"),
    };

    let (first, second) = std::thread::scope(|scope| {
        let first = scope.spawn(|| answers.next(&case.unit).map_err(|error| error.to_string()));
        let second = scope.spawn(|| answers.next(&case.unit).map_err(|error| error.to_string()));
        (first.join(), second.join())
    });
    let first = first.map_err(|_| "the first cold request panicked")??;
    let second = second.map_err(|_| "the second cold request panicked")??;
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert_eq!(first.stdout, second.stdout, "two cold requests at once");
    answers.assert_stored_answer_is_the_reply()?;

    let other = answers.next("another-unit")?;
    assert_ne!(
        other.stdout, STORED_MARK_LINE,
        "another unit read the stored answer"
    );
    answers.assert_stored_answer_is_the_reply()?;

    answers.change_staff_field("paused", json!(true))?;
    let unchanged = answers.next(&case.unit)?;
    assert_eq!(
        unchanged.stdout, STORED_MARK_LINE,
        "the staff pause keeps the stored answer"
    );
    let moved = answers.next_with_moved_state()?;
    assert_eq!(
        moved.stdout, STORED_MARK_LINE,
        "the same state bytes at another path keep the stored answer"
    );

    for change in [
        AnswerInput::StateFile,
        AnswerInput::StaffParent,
        AnswerInput::LedgerRevision,
        AnswerInput::BranchTip,
        AnswerInput::DamagedRow,
        AnswerInput::ObsoleteProgram,
    ] {
        answers.change(change)?;
        let changed = answers.next(&case.unit)?;
        assert!(
            changed.status.success(),
            "{change:?}: {}",
            String::from_utf8_lossy(&changed.stderr)
        );
        let fresh = answers.next_without_store()?;
        assert_eq!(
            changed.stdout, fresh.stdout,
            "{change:?}: the reply after the change"
        );
        answers.assert_stored_answer_is_the_reply()?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum FollowMemoResult {
    Reused,
    Replaced,
    Bypassed,
    Deleted,
}

#[test]
fn parity_follow_memo_reuses_unaffected_synced_tip_reads() -> TestResult<()> {
    with_follow_memo(|answers| {
        let old_tip = answers.memo_tip()?;
        let tip = answers.commit_after(
            &old_tip,
            "Add an unrelated file",
            &[(
                "README.md",
                "note
",
            )],
        )?;
        answers.sync_to(&tip)?;
        answers.check_follow_memo(FollowMemoResult::Reused)?;
        assert_eq!(answers.memo_tip()?, tip);

        let database = Connection::open(answers.directory.join("ledger.sqlite"))?;
        let removed = database.execute("UPDATE held_findings SET state = 'waived'", [])?;
        assert!(removed > 0, "the ledger had no finding to remove");
        answers.check_follow_memo(FollowMemoResult::Deleted)
    })
}

#[test]
fn parity_follow_memo_invalidates_changed_tip_reads() -> TestResult<()> {
    with_follow_memo(|answers| {
        let changed_path = answers.memo_path()?;
        let source = answers.directory.join("repo").join(&changed_path);
        let changed_text = fs::read_to_string(source)? + "\n// Change a recorded source.\n";
        let changes = [
            (changed_path.as_str(), changed_text.as_str()),
            (
                "crates/alpha/src/extra.md",
                "New crate file.
",
            ),
            (
                "new-probe.rs",
                "struct Parent;
",
            ),
            (
                "crates/alpha/src/dependency.rs",
                "fn dependency() {}
",
            ),
            (
                "rustfmt.toml",
                "max_width = 95
",
            ),
        ];
        let recorded = [
            json!({"read": "path", "path": changed_path}),
            json!({"read": "folder", "folder": "crates/alpha/src"}),
            json!({"read": "name", "name": "Parent", "files": "rust"}),
            json!({"read": "path", "path": "crates/alpha/src/dependency.rs"}),
            json!({"read": "path", "path": "unrelated.md"}),
        ];
        let baseline = answers.memo_tip()?;
        for (change, read) in changes.into_iter().zip(recorded) {
            answers.sync_to(&baseline)?;
            answers.clear_answer()?;
            let _ = answers.next(answers.unit)?;
            answers.mark_follow_memo()?;
            answers.add_memo_read(read)?;
            let tip = answers.commit_after(&baseline, "Change a memo input", &[change])?;
            answers.sync_to(&tip)?;
            answers.check_follow_memo(FollowMemoResult::Replaced)?;
        }
        answers.sync_to(&baseline)?;
        answers.clear_answer()?;
        let _ = answers.next(answers.unit)?;
        answers.mark_follow_memo()?;
        let manifest = answers.directory.join("repo/Cargo.toml");
        let manifest = fs::read_to_string(manifest)? + "\n# Change the manifest.\n";
        let tip = answers.commit_after(
            &baseline,
            "Change the manifest",
            &[("Cargo.toml", &manifest)],
        )?;
        answers.sync_to(&tip)?;
        answers.check_follow_memo(FollowMemoResult::Replaced)?;
        Ok(())
    })?;
    with_follow_memo(check_replayed_rename_reads)
}

fn check_replayed_rename_reads(answers: &StoredAnswers<'_>) -> TestResult<()> {
    let path = answers.memo_path()?;
    let dependency = "crates/alpha/src/dependency.rs";
    let tip = answers.commit_after(
        &answers.memo_tip()?,
        "Remove the filed declaration",
        &[
            (&path, "// Declaration removed.\n"),
            (dependency, "struct Renamed;\n"),
        ],
    )?;
    answers.sync_to(&tip)?;
    let ledger = Connection::open(answers.directory.join("ledger.sqlite"))?;
    let inserted = ledger.execute(
        "INSERT INTO tickets (id, unit, kind, family, rule, crate, files, sites, rules,
                              rule_blobs, state, branch, checkpoint, created_at, updated_at)
         SELECT '9991', t.unit, t.kind, t.family, t.rule, t.crate, t.files, t.sites, t.rules,
                t.rule_blobs, 'merged', '', ?1, t.created_at, t.updated_at
         FROM tickets t JOIN held_findings h ON h.ticket = t.id WHERE h.state = 'filed'",
        [&tip],
    )?;
    assert_eq!(inserted, 1);
    let columns = "finding_id, rule, path, line, text, kind, before, after,
                   rule_blob, ticket, state, proposal, created_at, updated_at, anchor_commit";
    let inserted = ledger.execute(
        &format!(
            "INSERT INTO held_findings ({columns})
             SELECT 'memo-built-rename', rule, ?1, 1, 'struct Renamed;', 'rename', 'Old', 'Renamed',
                    rule_blob, '9991', 'built', '', created_at, updated_at, ?2
             FROM held_findings WHERE state = 'filed'"
        ),
        [dependency, &tip],
    )?;
    assert_eq!(inserted, 1);
    let inserted = ledger.execute(
        &format!(
            "INSERT INTO held_findings ({columns})
             SELECT 'memo-replayed-rename', rule, path, line, text, kind, before, after,
                    rule_blob, ticket, state, proposal, created_at, updated_at, anchor_commit
             FROM held_findings WHERE state = 'filed'"
        ),
        [],
    )?;
    assert_eq!(inserted, 1);
    answers.clear_answer()?;
    let database = answers.database()?;
    database.execute_batch("DELETE FROM follow_memos")?;
    let output = answers.next(answers.unit)?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut statement = database.prepare("SELECT reads FROM follow_memos ORDER BY finding_id")?;
    let reads = statement
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(reads.len(), 2);
    let expected = json!({"read": "path", "path": dependency});
    for record in reads {
        let record: Value = serde_json::from_str(&record)?;
        assert!(
            record["tip"]
                .as_array()
                .ok_or("no tip reads")?
                .contains(&expected),
            "{record}"
        );
    }
    Ok(())
}

#[test]
fn parity_follow_memo_rejects_unproved_tip_history() -> TestResult<()> {
    with_follow_memo(|answers| {
        let baseline = answers.memo_tip()?;
        let repo = answers.directory.join("repo");
        let tree = git(&repo, &["rev-parse", &format!("{baseline}^{{tree}}")])?;
        let path = answers.memo_path()?;
        let changed = answers.commit_after(
            &baseline,
            "Change a recorded path",
            &[(
                &path,
                "// A transient change.
",
            )],
        )?;
        let reverted = git(
            &repo,
            &["commit-tree", &tree, "-p", &changed, "-m", "Revert"],
        )?;
        let rewritten = git(
            &repo,
            &["commit-tree", &tree, "-m", "Rewrite without a parent"],
        )?;
        let pruned = git(
            &repo,
            &["commit-tree", &tree, "-p", &baseline, "-m", "Prune"],
        )?;
        let (prefix, suffix) = pruned.split_at(2);
        fs::remove_file(repo.join(".git/objects").join(prefix).join(suffix))?;

        for (stored, tip) in [
            (baseline.as_str(), reverted.as_str()),
            (rewritten.as_str(), baseline.as_str()),
            ("invalid commit", baseline.as_str()),
            (pruned.as_str(), baseline.as_str()),
        ] {
            answers.sync_to(&baseline)?;
            answers.clear_answer()?;
            let _ = answers.next(answers.unit)?;
            answers.mark_follow_memo()?;
            answers.add_memo_read(json!({"read": "path", "path": path}))?;
            let changed = answers
                .database()?
                .execute("UPDATE follow_memos SET tip = ?1", [stored])?;
            assert_eq!(changed, 1);
            answers.sync_to(tip)?;
            answers.check_follow_memo(FollowMemoResult::Replaced)?;
        }
        Ok(())
    })
}

#[test]
fn parity_follow_memo_checks_fixed_inputs() -> TestResult<()> {
    with_follow_memo(|answers| {
        let tip = answers.memo_tip()?;
        let repo = answers.directory.join("repo");
        let tree = git(&repo, &["rev-parse", &format!("{tip}^{{tree}}")])?;
        let anchor = git(
            &repo,
            &["commit-tree", &tree, "-p", &tip, "-m", "Fixed anchor"],
        )?;
        let recorded = answers.memo_reads()?;
        let ledger = Connection::open(answers.directory.join("ledger.sqlite"))?;
        let anchor_commit: String =
            ledger.query_row("SELECT anchor_commit FROM held_findings", [], |row| {
                row.get(0)
            })?;
        assert_eq!(
            recorded["fixed"][&anchor_commit],
            json!({"Resolved": anchor_commit})
        );
        let mut extended = recorded.clone();
        extended["fixed"][&anchor] = json!({"Resolved": anchor});
        let changed = answers
            .database()?
            .execute("UPDATE follow_memos SET reads = ?1", [extended.to_string()])?;
        assert_eq!(changed, 1);
        answers.check_follow_memo(FollowMemoResult::Reused)?;
        let commits: String = answers.database()?.query_row(
            "SELECT commits FROM next_answers WHERE unit = ?1",
            [answers.unit],
            |row| row.get(0),
        )?;
        let commits: Value = serde_json::from_str(&commits)?;
        assert_eq!(commits[&anchor], json!({"Resolved": anchor}));

        let (prefix, suffix) = anchor.split_at(2);
        fs::remove_file(repo.join(".git/objects").join(prefix).join(suffix))?;
        answers.check_follow_memo(FollowMemoResult::Replaced)?;
        assert_eq!(answers.memo_reads()?, recorded);

        answers.mark_follow_memo()?;
        let changed = answers
            .database()?
            .execute("UPDATE follow_memos SET program_version = 'old'", [])?;
        assert_eq!(changed, 1);
        answers.check_follow_memo(FollowMemoResult::Replaced)?;

        answers.mark_follow_memo()?;
        let changed = ledger.execute("UPDATE held_findings SET line = line + 1", [])?;
        assert_eq!(changed, 1);
        answers.check_follow_memo(FollowMemoResult::Replaced)?;
        let _ = ledger.execute("UPDATE held_findings SET line = line - 1", [])?;
        answers.clear_answer()?;
        let _ = answers.next(answers.unit)?;

        answers.check_built_and_approval_inputs(&ledger)?;
        answers.mark_follow_memo()?;
        let tip = answers.commit_after(
            &tip,
            "Add an independent rule pin",
            &[(
                "docs/style/memo-review.md",
                "---\ntier: E\n---\n# Review the fixture.\n",
            )],
        )?;
        answers.sync_to(&tip)?;
        answers.check_follow_memo(FollowMemoResult::Replaced)
    })
}

#[test]
fn parity_follow_memo_checks_same_tip_ancestry() -> TestResult<()> {
    with_follow_memo(|answers| {
        let repo = answers.directory.join("repo");
        let tip = answers.memo_tip()?;
        let shallow = repo.join(".git/shallow");
        fs::write(
            &shallow,
            format!(
                "{tip}
"
            ),
        )?;
        answers.check_follow_memo(FollowMemoResult::Bypassed)?;
        assert_eq!(
            answers.answer_count()?,
            0,
            "shallow history stored an answer"
        );
        assert_eq!(answers.memo_tip()?, tip);
        fs::remove_file(shallow)?;
        answers.check_follow_memo(FollowMemoResult::Reused)
    })
}

#[test]
fn parity_follow_memo_rechecks_a_pruned_removal_at_the_same_tip() -> TestResult<()> {
    with_follow_memo(|answers| {
        let repo = answers.directory.join("repo");
        let tip = answers.memo_tip()?;
        let tree = format!("{tip}^{{tree}}");
        let removal = git(&repo, &["commit-tree", &tree, "-p", &tip, "-m", "Removal"])?;
        let ledger = Connection::open(answers.directory.join("ledger.sqlite"))?;
        let inserted = ledger.execute(
            r#"INSERT INTO judgments (rule, rule_blob, input_scope, input_fingerprint, path,
                    "commit", verdict, verdict_detail, ticket, worker, recorded_at)
               SELECT rule, rule_blob, 'file', '', path, ?1, 'removed', '', ticket,
                    'fixture', '2024-01-01' FROM held_findings"#,
            [&removal],
        )?;
        assert_eq!(inserted, 1);
        answers.clear_answer()?;
        let filled = answers.next(answers.unit)?;
        assert!(
            filled.status.success(),
            "{}",
            String::from_utf8_lossy(&filled.stderr)
        );
        let reads = answers.memo_reads()?;
        let ancestry = json!({"read": "ancestor", "commit": removal, "ancestor": false});
        assert!(
            reads["tip"]
                .as_array()
                .ok_or("no tip reads")?
                .contains(&ancestry),
            "{reads}"
        );
        answers.mark_follow_memo()?;
        answers.check_follow_memo(FollowMemoResult::Reused)?;

        answers.assert_stored_answer_is_the_reply()?;
        let (prefix, suffix) = removal.split_at(2);
        fs::remove_file(repo.join(".git/objects").join(prefix).join(suffix))?;
        let warm = answers.next(answers.unit)?;
        let fresh = answers.next_without_store()?;
        assert!(!fresh.status.success());
        assert_eq!(warm.status, fresh.status);
        assert_eq!(warm.stdout, fresh.stdout);
        assert_eq!(warm.stderr, fresh.stderr);
        Ok(())
    })
}

#[test]
fn parity_document_history_rechecks_its_inputs() -> TestResult<()> {
    with_follow_memo(|answers| {
        let doc = answers.root.join("production.md");
        let current = fs::read_to_string(&doc)?;
        let home = answers.root.join("home");
        let alternate = answers.root.join("another-home");
        let first_target = answers.root.join("first-store");
        let second_target = answers.root.join("second-store");
        for folder in [&home, &alternate, &first_target, &second_target] {
            fs::create_dir_all(folder)?;
        }
        symlink(&first_target, home.join("historic"))?;
        symlink(&second_target, alternate.join("historic"))?;
        fs::write(
            &doc,
            format!(
                "{current}
- **Proposals:** `~/historic`
"
            ),
        )?;
        let _ = git(answers.root, &["add", "--", "production.md"])?;
        let _ = git(
            answers.root,
            &["commit", "-qm", "Record the former proposal store"],
        )?;
        fs::write(&doc, &current)?;
        let _ = git(
            answers.root,
            &["commit", "-qam", "Remove the former store setting"],
        )?;

        answers.clear_answer()?;
        let initial = answers.next(answers.unit)?;
        assert!(
            initial.status.success(),
            "{}",
            String::from_utf8_lossy(&initial.stderr)
        );
        let history: String = answers.database()?.query_row(
            "SELECT folders FROM document_histories WHERE document = ?1",
            [&doc.to_string_lossy()],
            |row| row.get(0),
        )?;
        assert_eq!(
            serde_json::from_str::<Value>(&history)?,
            json!(["~/historic"])
        );
        answers.assert_answer_read(&first_target)?;

        answers.clear_answer()?;
        let warm = answers.next_under(&alternate, answers.store)?;
        let fresh_store = fixture_tempdir("cargo-style-fresh-history-");
        let fresh = answers.next_under(&alternate, fresh_store.path())?;
        assert_eq!(warm.status, fresh.status);
        assert_eq!(warm.stdout, fresh.stdout);
        assert_eq!(warm.stderr, fresh.stderr);
        answers.assert_answer_read(&second_target)?;

        fs::remove_file(alternate.join("historic"))?;
        symlink(&first_target, alternate.join("historic"))?;
        answers.clear_answer()?;
        let warm = answers.next_under(&alternate, answers.store)?;
        let fresh_store = fixture_tempdir("cargo-style-fresh-history-");
        let fresh = answers.next_under(&alternate, fresh_store.path())?;
        assert_eq!(warm.status, fresh.status);
        assert_eq!(warm.stdout, fresh.stdout);
        assert_eq!(warm.stderr, fresh.stderr);
        answers.assert_answer_read(&first_target)?;

        let current_tip = git(answers.root, &["rev-parse", "HEAD"])?;
        let shallow = answers.root.join(".git/shallow");
        fs::write(
            &shallow,
            format!(
                "{current_tip}
"
            ),
        )?;
        answers.clear_answer()?;
        let warm = answers.next(answers.unit)?;
        let fresh = answers.next_without_store()?;
        assert_eq!(warm.status, fresh.status);
        assert_eq!(warm.stdout, fresh.stdout);
        assert_eq!(warm.stderr, fresh.stderr);
        assert_eq!(
            answers.answer_count()?,
            0,
            "shallow document history stored an answer"
        );
        fs::remove_file(shallow)?;

        answers.check_document_history_ref_change(&current_tip)
    })
}

impl StoredAnswers<'_> {
    fn check_document_history_ref_change(&self, current_tip: &str) -> TestResult<()> {
        let next_tip = git(
            self.root,
            &[
                "commit-tree",
                "HEAD^{tree}",
                "-p",
                current_tip,
                "-m",
                "Move the log input ref",
            ],
        )?;
        let raced = self.read_during_history_ref_change(&next_tip, "")?;
        let fresh = self.next_without_store()?;
        assert_eq!(raced.status, fresh.status);
        assert_eq!(raced.stdout, fresh.stdout);
        assert_eq!(raced.stderr, fresh.stderr);
        assert_eq!(git(self.root, &["rev-parse", "HEAD"])?, next_tip);
        let rows: i64 =
            self.database()?
                .query_row("SELECT count(*) FROM document_histories", [], |row| {
                    row.get(0)
                })?;
        assert_eq!(rows, 0, "a ref move during the log read stored a history");
        Ok(())
    }

    fn read_during_history_ref_change(&self, next_tip: &str, restore: &str) -> TestResult<Output> {
        self.database()?
            .execute_batch("DELETE FROM document_histories")?;
        let bin = self.root.join("git-wrapper");
        fs::create_dir(&bin)?;
        let git_script = bin.join("git");
        fs::write(
            &git_script,
            r#"#!/bin/sh
export PATH="$FIXTURE_GIT_PATH"
if [ "$1" = "-C" ] && [ "$2" = "$FIXTURE_DOC_REPO" ] &&
    { [ "$3" = "log" ] || [ "$4" = "log" ]; }; then
    git -C "$2" update-ref refs/heads/main "$FIXTURE_LOG_REF" || exit
    if [ -n "$FIXTURE_LOG_RESTORE" ]; then
        git "$@"
        status=$?
        git -C "$2" update-ref refs/heads/main "$FIXTURE_LOG_RESTORE" || exit
        printf '%s\n' "$FIXTURE_LOG_REF" > "$FIXTURE_DOC_REPO/log-race"
        exit "$status"
    fi
fi
exec git "$@"
"#,
        )?;
        fs::set_permissions(&git_script, fs::Permissions::from_mode(0o700))?;
        let path = env::var_os("PATH").ok_or("PATH is unset")?;
        let search_path = env::join_paths(std::iter::once(bin).chain(env::split_paths(&path)))?;
        self.clear_answer()?;
        let mut command = next_command(self.root, self.directory, self.unit, StaffSource::Local)?;
        Ok(start(
            command
                .env(STATE_DIRECTORY, self.store)
                .env("PATH", search_path)
                .env("FIXTURE_GIT_PATH", path)
                .env("FIXTURE_DOC_REPO", self.root)
                .env("FIXTURE_LOG_REF", next_tip)
                .env("FIXTURE_LOG_RESTORE", restore),
        )?
        .output_with_input(&[])?)
    }
}

#[test]
fn parity_document_history_reads_the_pinned_commits_during_a_ref_race() -> TestResult<()> {
    with_follow_memo(|answers| {
        let head = answers.commit_document_baseline()?;
        let other = answers.commit_document_path("intervening-store")?;
        let _ = git(answers.root, &["reset", "--hard", "-q", &head])?;
        let fresh_store = fixture_tempdir("cargo-style-fresh-history-");
        let expected = answers.next_under(&answers.root.join("home"), fresh_store.path())?;
        let raced = answers.read_during_history_ref_change(&other, &head)?;
        assert_eq!(
            fs::read_to_string(answers.root.join("log-race"))?.trim(),
            other
        );
        assert_eq!(git(answers.root, &["rev-parse", "HEAD"])?, head);
        assert_eq!(raced.status, expected.status);
        assert_eq!(raced.stdout, expected.stdout);
        assert_eq!(raced.stderr, expected.stderr);
        assert_eq!(answers.document_history_paths()?, BTreeSet::new());
        Ok(())
    })
}

#[test]
fn parity_document_history_rechecks_patch_inputs() -> TestResult<()> {
    with_follow_memo(|answers| {
        let head = answers.commit_document_baseline()?;
        let former = answers.commit_document_path("historic-store")?;
        let _ = git(answers.root, &["update-ref", "refs/heads/former", &former])?;
        let _ = git(answers.root, &["reset", "--hard", "-q", &head])?;
        let info = answers.root.join(".git/info/attributes");
        let global = answers.root.join("global-attributes");
        let _ = git(
            answers.root,
            &[
                "config",
                "core.attributesFile",
                global.to_str().ok_or("attribute path is not UTF-8")?,
            ],
        )?;
        let expected = BTreeSet::from(["~/historic-store".to_owned()]);
        for attributes in [info, global] {
            fs::create_dir_all(attributes.parent().ok_or("no attributes folder")?)?;
            answers.clear_answer()?;
            let output = answers.next(answers.unit)?;
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(answers.document_history_paths()?, expected);
            fs::write(&attributes, "production.md -diff\n")?;
            let warm = answers.next(answers.unit)?;
            let fresh = answers.next_without_store()?;
            assert_eq!(warm.status, fresh.status);
            assert_eq!(warm.stdout, fresh.stdout);
            assert_eq!(warm.stderr, fresh.stderr);
            assert_eq!(answers.document_history_paths()?, BTreeSet::new());
            fs::remove_file(attributes)?;
        }
        Ok(())
    })
}

impl StoredAnswers<'_> {
    fn commit_document_baseline(&self) -> TestResult<String> {
        let _ = git(self.root, &["add", "--", "production.md"])?;
        let _ = git(self.root, &["commit", "-qm", "Record the current document"])?;
        git(self.root, &["rev-parse", "HEAD"])
    }

    fn commit_document_path(&self, folder: &str) -> TestResult<String> {
        let doc = self.root.join("production.md");
        let text = fs::read_to_string(&doc)?;
        fs::write(&doc, format!("{text}\n- **Proposals:** `~/{folder}`\n"))?;
        let _ = git(self.root, &["add", "--", "production.md"])?;
        let _ = git(self.root, &["commit", "-qm", "Record a proposal store"])?;
        git(self.root, &["rev-parse", "HEAD"])
    }

    fn document_history_paths(&self) -> TestResult<BTreeSet<String>> {
        let paths: String = self.database()?.query_row(
            "SELECT folders FROM document_histories WHERE document = ?1",
            [self.root.join("production.md").to_string_lossy()],
            |row| row.get(0),
        )?;
        Ok(serde_json::from_str(&paths)?)
    }
}

#[test]
fn parity_follow_memo_keeps_outside_refusal_evidence() -> TestResult<()> {
    with_follow_memo_case("left-missing-declaration", |answers| {
        let reply: Value = serde_json::from_slice(&answers.next_without_store()?.stdout)?;
        let notes = reply["notes"].as_array().ok_or("no follow notes")?;
        let note = notes
            .iter()
            .find(|note| note["kind"] == "follow")
            .ok_or("no follow note")?;
        assert_eq!(
            note["outcome"]["declaration"]["status"],
            "declaration_gone_from_file"
        );
        assert_eq!(note["outside_refusal"]["proof"]["status"], "not_proven");
        let database = answers.database()?;
        let stored: Vec<u8> =
            database.query_row("SELECT result FROM follow_memos", [], |row| row.get(0))?;
        let memo: Value = serde_json::from_slice(&stored)?;
        let refusal = &memo["outside_refusal"];
        let mut note_proof = refusal["proof"].clone();
        if let Some(items) = refusal["proof"]["candidates"]["items"].as_array() {
            let mut check_counts = BTreeMap::<&str, usize>::new();
            let mut no_checks = 0;
            for item in items {
                let checks = item["checks"].as_array().ok_or("no candidate checks")?;
                no_checks += usize::from(checks.is_empty());
                let distinct_checks = checks
                    .iter()
                    .map(|check| check.as_str().ok_or("invalid candidate check"))
                    .collect::<Result<BTreeSet<_>, _>>()?;
                for check in distinct_checks {
                    *check_counts.entry(check).or_default() += 1;
                }
            }
            note_proof["candidates"] = json!({
                "kind": "examined_candidates",
                "total": items.len(),
                "passed": no_checks,
                "check_counts": check_counts,
                "no_checks": no_checks,
            });
        } else {
            assert_eq!(note_proof["candidates"]["kind"], "no_candidates");
        }
        assert_eq!(note_proof, note["outside_refusal"]["proof"]);
        assert!(refusal.get("summary").is_none());
        database.execute(
            "UPDATE follow_memos SET result = CAST(
                 json_set(CAST(result AS TEXT), '$.outside_refusal.summary', 'stale summary')
                 AS BLOB
             )",
            [],
        )?;
        drop(database);
        answers.check_follow_memo(FollowMemoResult::Reused)
    })
}

fn with_follow_memo(check: impl FnOnce(&StoredAnswers<'_>) -> TestResult<()>) -> TestResult<()> {
    with_follow_memo_case("followed-rename-new-build-time", check)
}

fn with_follow_memo_case(
    group: &str,
    check: impl FnOnce(&StoredAnswers<'_>) -> TestResult<()>,
) -> TestResult<()> {
    let checkout = parity_checkout()?;
    let fixture = fixture_tempdir("cargo-style-follow-memo-");
    let root = fixture.path();
    let case = oracle_cases(&checkout, root, group)?
        .into_iter()
        .next()
        .ok_or("no follow fixture")?;
    let answers = StoredAnswers {
        root,
        directory: &root.join(&case.name),
        unit: &case.unit,
        store: &root.join("store"),
    };
    Connection::open(answers.directory.join("ledger.sqlite"))?.execute_batch(
        "CREATE TABLE IF NOT EXISTS ledger_revision (id INTEGER PRIMARY KEY, revision INTEGER NOT NULL);
         INSERT OR IGNORE INTO ledger_revision VALUES (1, 1);",
    )?;
    let output = answers.next(answers.unit)?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    answers.mark_follow_memo()?;
    check(&answers)
}

impl StoredAnswers<'_> {
    fn check_built_and_approval_inputs(&self, ledger: &Connection) -> TestResult<()> {
        let proposal: String = ledger.query_row(
            "SELECT proposal FROM held_findings WHERE state = 'filed'",
            [],
            |row| row.get(0),
        )?;
        let proposal = PathBuf::from(proposal);
        let prior = proposal.with_file_name("memo-approval.md");
        let approved = fs::read_to_string(&proposal)?;
        let assignment = format!("unit: {}\n", self.unit);
        assert!(approved.contains(&assignment));
        fs::write(&prior, approved.replace(&assignment, ""))?;
        for (id, created) in [
            ("memo-built-first", "2020-01-01"),
            ("memo-built-second", "2020-01-02"),
        ] {
            let inserted = ledger.execute(
                "INSERT INTO held_findings (finding_id, rule, path, line, text, kind, before, after,
                 rule_blob, ticket, state, proposal, created_at, updated_at, anchor_commit)
                 SELECT ?1, rule, path, line, text, 'restructure', before, after, rule_blob, ticket, 'built',
                        ?2, ?3, updated_at, anchor_commit FROM held_findings WHERE state = 'filed'",
                [id, prior.to_str().ok_or("proposal path is not UTF-8")?, created],
            )?;
            assert_eq!(inserted, 1);
        }
        self.mark_follow_memo()?;
        self.check_follow_memo(FollowMemoResult::Replaced)?;

        self.mark_follow_memo()?;
        let moved = ledger.execute(
            "UPDATE held_findings SET created_at = '2020-01-03' WHERE finding_id = 'memo-built-first'", [],
        )?;
        assert_eq!(moved, 1);
        self.check_follow_memo(FollowMemoResult::Replaced)?;

        self.mark_follow_memo()?;
        fs::write(prior, approved)?;
        self.check_follow_memo(FollowMemoResult::Replaced)
    }

    fn next_under(&self, home: &Path, state: &Path) -> TestResult<Output> {
        let mut command = next_command(self.root, self.directory, self.unit, StaffSource::Local)?;
        Ok(start(command.env("HOME", home).env(STATE_DIRECTORY, state))?.output_with_input(&[])?)
    }

    fn answer_count(&self) -> TestResult<i64> {
        Ok(self
            .database()?
            .query_row("SELECT count(*) FROM next_answers", [], |row| row.get(0))?)
    }

    fn assert_answer_read(&self, path: &Path) -> TestResult<()> {
        let reads: String = self.database()?.query_row(
            "SELECT reads FROM next_answers WHERE unit = ?1",
            [self.unit],
            |row| row.get(0),
        )?;
        assert!(
            reads.contains(path.to_str().ok_or("path is not UTF-8")?),
            "{reads}"
        );
        Ok(())
    }

    fn clear_answer(&self) -> TestResult<()> {
        self.database()?.execute_batch("DELETE FROM next_answers")?;
        Ok(())
    }

    fn memo_tip(&self) -> TestResult<String> {
        Ok(self
            .database()?
            .query_row("SELECT tip FROM follow_memos", [], |row| row.get(0))?)
    }

    fn memo_path(&self) -> TestResult<String> {
        let ledger = Connection::open(self.directory.join("ledger.sqlite"))?;
        Ok(ledger.query_row("SELECT path FROM held_findings", [], |row| row.get(0))?)
    }

    fn memo_reads(&self) -> TestResult<Value> {
        let reads: String =
            self.database()?
                .query_row("SELECT reads FROM follow_memos", [], |row| row.get(0))?;
        Ok(serde_json::from_str(&reads)?)
    }

    fn add_memo_read(&self, read: Value) -> TestResult<()> {
        let mut reads = self.memo_reads()?;
        reads["tip"]
            .as_array_mut()
            .ok_or("no tip reads")?
            .push(read);
        let changed = self
            .database()?
            .execute("UPDATE follow_memos SET reads = ?1", [reads.to_string()])?;
        assert_eq!(changed, 1);
        Ok(())
    }

    fn mark_follow_memo(&self) -> TestResult<()> {
        let changed = self.database()?.execute(
            "UPDATE follow_memos SET result = CAST(json_set(CAST(result AS TEXT), '$.memo_probe', 1) AS BLOB)",
            [],
        )?;
        assert_eq!(changed, 1, "one memo for the followed finding");
        Ok(())
    }

    #[track_caller]
    fn check_follow_memo(&self, expected: FollowMemoResult) -> TestResult<()> {
        self.clear_answer()?;
        let warm = self.next(self.unit)?;
        let fresh = self.next_without_store()?;
        assert_eq!(warm.status, fresh.status);
        assert_eq!(warm.stderr, fresh.stderr);
        assert_eq!(warm.stdout, fresh.stdout);
        let database = self.database()?;
        let (rows, marked): (i64, i64) = database.query_row(
            "SELECT count(*), count(json_extract(CAST(result AS TEXT), '$.memo_probe')) FROM follow_memos",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        match expected {
            FollowMemoResult::Reused | FollowMemoResult::Bypassed => {
                assert_eq!((rows, marked), (1, 1));
            },
            FollowMemoResult::Replaced => assert_eq!(
                (rows, marked),
                (1, 0),
                "{}",
                String::from_utf8_lossy(&warm.stderr)
            ),
            FollowMemoResult::Deleted => assert_eq!((rows, marked), (0, 0)),
        }
        Ok(())
    }

    fn sync_to(&self, tip: &str) -> TestResult<()> {
        let repo = self.directory.join("repo");
        for name in ["HEAD", "refs/heads/main", "refs/heads/style/main"] {
            let _ = git(&repo, &["update-ref", name, tip])?;
        }
        for name in ["refs/remotes/origin/main", "refs/remotes/origin/style/main"] {
            if git(&repo, &["rev-parse", "--verify", name]).is_ok() {
                let _ = git(&repo, &["update-ref", name, tip])?;
            }
        }
        let _ = git(&repo, &["reset", "--hard", "-q", tip])?;
        let ledger = Connection::open(self.directory.join("ledger.sqlite"))?;
        let updated = ledger.execute("UPDATE sync SET tip = ?1", [tip])?;
        assert_eq!(updated, 1);
        Ok(())
    }

    fn commit_after(
        &self,
        parent: &str,
        message: &str,
        files: &[(&str, &str)],
    ) -> TestResult<String> {
        let repo = self.directory.join("repo");
        let _ = git(&repo, &["reset", "--hard", "-q", parent])?;
        for &(path, text) in files {
            let file = repo.join(path);
            if let Some(directory) = file.parent() {
                fs::create_dir_all(directory)?;
            }
            fs::write(&file, text)?;
            let _ = git(&repo, &["add", "--", path])?;
        }
        let tree = git(&repo, &["write-tree"])?;
        git(&repo, &["commit-tree", &tree, "-p", parent, "-m", message])
    }
}

/// A reply that only a stored answer can give.
const STORED_MARK: &str = r#"{"stored":"mark"}"#;
const STORED_MARK_LINE: &[u8] = b"{\"stored\":\"mark\"}\n";

/// One input of a stored answer, changed alone.
#[derive(Clone, Copy, Debug)]
enum AnswerInput {
    StateFile,
    StaffParent,
    LedgerRevision,
    BranchTip,
    DamagedRow,
    ObsoleteProgram,
}

struct StoredAnswers<'a> {
    root:      &'a Path,
    directory: &'a Path,
    unit:      &'a str,
    store:     &'a Path,
}

impl StoredAnswers<'_> {
    fn next(&self, unit: &str) -> TestResult<Output> {
        let mut command = next_command(self.root, self.directory, unit, StaffSource::Local)?;
        Ok(start(command.env(STATE_DIRECTORY, self.store))?.output_with_input(&[])?)
    }

    /// Request with the same state bytes at another path, as the adapter does on each call. The
    /// original path is absent during the call, as the adapter removes each temporary state file.
    fn next_with_moved_state(&self) -> TestResult<Output> {
        let original = self.directory.join("state.json");
        let moved = self.root.join("moved-state.json");
        fs::rename(&original, &moved)?;
        let mut command = next_command_with_state(
            self.root,
            self.directory,
            self.unit,
            StaffSource::Local,
            &moved,
        )?;
        let output = start(command.env(STATE_DIRECTORY, self.store))?.output_with_input(&[]);
        fs::rename(&moved, &original)?;
        Ok(output?)
    }

    fn next_without_store(&self) -> TestResult<Output> {
        run_next(self.root, self.directory, self.unit, StaffSource::Local)
    }

    fn database(&self) -> TestResult<Connection> {
        Ok(Connection::open(self.store.join("repo/selection.sqlite"))?)
    }

    /// Replace the stored reply with a mark, and prove that the next request returns the mark.
    fn assert_stored_answer_is_the_reply(&self) -> TestResult<()> {
        self.mark_reply()?;
        let output = self.next(self.unit)?;
        assert_eq!(
            output.stdout,
            STORED_MARK_LINE,
            "the stored answer: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }

    fn mark_reply(&self) -> TestResult<()> {
        let marked = self.database()?.execute(
            "UPDATE next_answers SET reply = CAST(?1 AS BLOB) WHERE unit = ?2",
            [STORED_MARK, self.unit],
        )?;
        assert_eq!(marked, 1, "one stored answer for {}", self.unit);
        Ok(())
    }

    fn remove_saved_program_kinds(&self) -> TestResult<()> {
        let database = self.database()?;
        let reads: String = database.query_row(
            "SELECT reads FROM next_answers WHERE unit = ?1",
            [self.unit],
            |row| row.get(0),
        )?;
        let mut reads: Value = serde_json::from_str(&reads)?;
        for read in reads["outside"]
            .as_array_mut()
            .ok_or("no saved outside reads")?
        {
            if read["read"] == "program"
                && let Some(fields) = read.as_object_mut()
            {
                let _ = fields.remove("kind");
            }
        }
        let _ = database.execute(
            "UPDATE next_answers SET reads = ?1 WHERE unit = ?2",
            [serde_json::to_string(&reads)?.as_str(), self.unit],
        )?;
        Ok(())
    }

    fn change(&self, input: AnswerInput) -> TestResult<()> {
        match input {
            AnswerInput::StateFile => append_line(&self.directory.join("state.json")),
            AnswerInput::StaffParent => self.change_staff_field("parent", Value::Null),
            AnswerInput::LedgerRevision => {
                let _ = Connection::open(self.directory.join("ledger.sqlite"))?
                    .execute("UPDATE ticket_counter SET value = value WHERE id = 1", [])?;
                Ok(())
            },
            AnswerInput::BranchTip => self.move_a_resolved_ref(),
            AnswerInput::DamagedRow => {
                let _ = self
                    .database()?
                    .execute("UPDATE next_answers SET reads = 'damaged'", [])?;
                Ok(())
            },
            AnswerInput::ObsoleteProgram => {
                let _ = self
                    .database()?
                    .execute("UPDATE next_answers SET program_version = 'obsolete'", [])?;
                Ok(())
            },
        }
    }

    fn change_staff_field(&self, field: &str, value: Value) -> TestResult<()> {
        let path = self.root.join("staff.json");
        let mut staff: Value = serde_json::from_slice(&fs::read(&path)?)?;
        let row = staff["rows"]
            .as_array_mut()
            .ok_or("no staff rows")?
            .iter_mut()
            .find(|row| row["id"] == self.unit)
            .ok_or("no staff row for the unit")?;
        assert_ne!(row[field], value, "{field} must change");
        row[field] = value;
        Ok(fs::write(path, serde_json::to_vec(&staff)?)?)
    }

    /// Move one ref that the stored answer resolved to a new commit with the same tree.
    fn move_a_resolved_ref(&self) -> TestResult<()> {
        let commits: String = self.database()?.query_row(
            "SELECT commits FROM next_answers WHERE unit = ?1",
            [self.unit],
            |row| row.get(0),
        )?;
        let commits: BTreeMap<String, Value> = serde_json::from_str(&commits)?;
        let repository = self.directory.join("repo");
        let (reference, commit) = commits
            .iter()
            .find_map(|(revision, resolution)| {
                let commit = resolution.get("Resolved")?.as_str()?;
                let reference = git(
                    &repository,
                    &["rev-parse", "--symbolic-full-name", revision],
                )
                .ok()
                .filter(|reference| reference.starts_with("refs/"))?;
                Some((reference, commit.to_owned()))
            })
            .ok_or("the stored answer resolved no ref")?;
        let moved = git(
            &repository,
            &[
                "commit-tree",
                &format!("{commit}^{{tree}}"),
                "-p",
                &commit,
                "-m",
                "moved",
            ],
        )?;
        let _ = git(&repository, &["update-ref", &reference, &moved])?;
        Ok(())
    }
}

fn append_line(path: &Path) -> TestResult<()> {
    let mut bytes = fs::read(path)?;
    bytes.push(b'\n');
    Ok(fs::write(path, bytes)?)
}

fn git(repository: &Path, arguments: &[&str]) -> TestResult<String> {
    let output = output_with_input(
        FixtureCommand::new("git")
            .arg("-C")
            .arg(repository)
            .args(arguments)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Next Test")
            .env("GIT_AUTHOR_EMAIL", "next@example.invalid")
            .env("GIT_COMMITTER_NAME", "Next Test")
            .env("GIT_COMMITTER_EMAIL", "next@example.invalid"),
        &[],
    )?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

fn compare_group(group: &str) -> TestResult<()> {
    let checkout = parity_checkout()?;
    let fixture = fixture_tempdir("cargo-style-next-");
    let root = fixture.path();
    for case in oracle_cases(&checkout, root, group)? {
        compare_case(&checkout, root, case)?;
    }
    Ok(())
}

/// Build the fixtures of one oracle group under `root` and return its cases.
fn oracle_cases(checkout: &ParityPython, root: &Path, group: &str) -> TestResult<Vec<NextCase>> {
    fs::create_dir(root.join("home"))?;
    let output = output_with_input(
        oracle_command(checkout, root)?
            .arg("-")
            .arg(root)
            .arg(group),
        ORACLE,
    )?;
    assert!(
        output.status.success(),
        "Python next oracle ({group}): {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let cases: Vec<NextCase> = serde_json::from_slice(&output.stdout)?;
    assert!(
        !cases.is_empty(),
        "Python returned no next cases for {group}"
    );
    Ok(cases)
}

fn oracle_command(checkout: &ParityPython, root: &Path) -> TestResult<FixtureCommand> {
    let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let helpers = env::join_paths([tests.join("queue"), tests.join("oracle")])?;
    let mut command = checkout.command();
    command
        .env("HOME", root.join("home"))
        .env("XDG_CACHE_HOME", root.join("python-cache"))
        .env("XDG_CONFIG_HOME", root.join("xdg-config"))
        .env("CONF_DIR", root.join("config"))
        .env("STYLE_HISTORY_NATE_STYLE_DIR", root.join("global-rules"))
        .env("PYTHONPATH", helpers)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null");
    Ok(command)
}

fn compare_case(checkout: &ParityPython, root: &Path, case: NextCase) -> TestResult<()> {
    compare_case_with_work_tree(checkout, root, case, None)
}

fn compare_case_with_work_tree(
    checkout: &ParityPython,
    root: &Path,
    case: NextCase,
    git_work_tree: Option<&Path>,
) -> TestResult<()> {
    let NextCase {
        name,
        unit,
        staff_source,
        decisions_read,
        expected,
    } = case;
    let directory = root.join(&name);
    let output = run_read_only_next(root, &directory, &name, &unit, staff_source, git_work_tree)?;

    let diagnostic = String::from_utf8_lossy(&output.stderr);
    if let ExpectedResult::Refusal {
        exit_code,
        diagnostic: expected,
    } = expected
    {
        assert_eq!(
            output.status.code(),
            Some(exit_code),
            "{name}: {diagnostic}"
        );
        assert!(output.stdout.is_empty(), "{name} returned a reply");
        assert!(
            !expected.is_empty()
                && expected
                    .iter()
                    .all(|fragment| diagnostic.contains(fragment)),
            "{name}: expected {expected:?} in {diagnostic}"
        );
        return Ok(());
    }
    let mut reply: Map<String, Value> =
        serde_json::from_slice(&output.stdout).map_err(|error| {
            format!(
                "{name}: {error}; status {}; diagnostic {diagnostic}",
                output.status
            )
        })?;
    let expected_code = if reply.get("status") == Some(&json!("unavailable")) {
        4
    } else {
        0
    };
    assert_eq!(
        output.status.code(),
        Some(expected_code),
        "{name}: {diagnostic}"
    );
    assert!(diagnostic.is_empty(), "{name}: {diagnostic}");
    assert_eq!(reply.remove("schema"), Some(json!(1)), "{name}");
    check_decisions_read(&name, &mut reply, decisions_read)?;
    let observed = reply
        .remove("observed")
        .ok_or_else(|| format!("{name}: missing observed data"))?;
    let _ = reply.remove("changed");
    let effects = reply
        .remove("effects")
        .ok_or_else(|| format!("{name}: missing effects"))?;
    let notes = reply
        .remove("notes")
        .ok_or_else(|| format!("{name}: missing notes"))?;
    match expected {
        ExpectedResult::Parity {
            outcome,
            observed: mut expected_observed,
            before,
            after,
            effects: expected,
            notes: expected_notes,
        } => {
            assert_eq!(Value::Object(reply), outcome, "{name} outcome");
            expected_observed["ledger_revision"] =
                observed_revision(&directory.join("ledger.sqlite"))?;
            assert_eq!(observed, expected_observed, "{name} observed data");
            assert_eq!(effects, Value::Array(expected), "{name} effects");
            assert_eq!(notes, Value::Array(expected_notes), "{name} notes");
            before.assert_decision_files()?;
            let effects = serde_json::from_value::<Vec<Effect>>(effects)?;
            let decision_replay = DecisionReplay {
                checkout,
                root,
                case: &directory,
            };
            assert_eq!(
                before.apply(effects, &decision_replay)?,
                *after,
                "{name} final state"
            );
        },
        ExpectedResult::OutcomeOnly { outcome } => {
            assert_eq!(Value::Object(reply), outcome, "{name} outcome");
            assert_eq!(effects, json!([]), "{name} effects");
        },
        ExpectedResult::Refusal { .. } => return Err("a refusal cannot return a reply".into()),
    }
    Ok(())
}

fn check_decisions_read(
    name: &str,
    reply: &mut Map<String, Value>,
    expected: Option<Vec<DecisionRead>>,
) -> TestResult<()> {
    let reads: Vec<DecisionRead> = serde_json::from_value(
        reply
            .remove("decisions_read")
            .ok_or("missing decisions_read")?,
    )?;
    assert!(
        reads.windows(2).all(|pair| pair[0].path < pair[1].path),
        "{name}"
    );
    if let Some(expected) = expected {
        assert_eq!(reads, expected, "{name} decisions read");
    }
    Ok(())
}

fn run_read_only_next(
    root: &Path,
    directory: &Path,
    name: &str,
    unit: &str,
    staff_source: StaffSource,
    git_work_tree: Option<&Path>,
) -> TestResult<Output> {
    let mut before = BTreeMap::new();
    read_entries(directory, &mut before)?;
    let mut command = next_command(root, directory, unit, staff_source)?;
    if let Some(work_tree) = git_work_tree {
        command.env("GIT_WORK_TREE", work_tree);
    }
    let output = output_with_input(&mut command, &[])?;
    let mut after = BTreeMap::new();
    read_entries(directory, &mut after)?;
    assert!(after == before, "{name}: next changed its input files");
    Ok(output)
}

fn run_next(
    root: &Path,
    directory: &Path,
    unit: &str,
    staff_source: StaffSource,
) -> TestResult<Output> {
    output_with_input(&mut next_command(root, directory, unit, staff_source)?, &[])
}

fn next_command(
    root: &Path,
    directory: &Path,
    unit: &str,
    staff_source: StaffSource,
) -> TestResult<FixtureCommand> {
    next_command_with_state(
        root,
        directory,
        unit,
        staff_source,
        &directory.join("state.json"),
    )
}

fn next_command_with_state(
    root: &Path,
    directory: &Path,
    unit: &str,
    staff_source: StaffSource,
    state: &Path,
) -> TestResult<FixtureCommand> {
    let mut command = FixtureCommand::new(env!("CARGO_BIN_EXE_cargo-style"));
    command
        .current_dir(directory)
        .env("HOME", root.join("home"))
        .env("XDG_CONFIG_HOME", root.join("xdg-config"))
        .env("SHOWRUNNER_STATE_DIR", directory.join("showrunners"))
        .env("STYLE_HISTORY_NATE_STYLE_DIR", root.join("global-rules"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args(["next", "--repo"])
        .arg(directory.join("repo"))
        .arg("--ledger")
        .arg(directory.join("ledger.sqlite"))
        .args(["--unit", unit, "--state"])
        .arg(state);
    configure_staff(&mut command, root, directory, staff_source)?;
    Ok(command)
}

fn configure_staff(
    command: &mut FixtureCommand,
    root: &Path,
    directory: &Path,
    source: StaffSource,
) -> TestResult<()> {
    let (home, config_directory) = match source {
        StaffSource::Local => {
            command.env("STAFF_FILE", root.join("staff.json"));
            return Ok(());
        },
        StaffSource::CaseFile => {
            command.env("STAFF_FILE", directory.join("staff.json"));
            return Ok(());
        },
        StaffSource::Remote => (directory.join("home"), directory.join("config")),
        StaffSource::RemoteNamedHome(config_directory) => {
            (directory.join("home"), config_directory)
        },
        StaffSource::RemoteEmptyHome(config_directory) => (PathBuf::new(), config_directory),
    };
    let paths = env::var_os("PATH").ok_or("PATH is missing")?;
    let path =
        env::join_paths(std::iter::once(directory.join("bin")).chain(env::split_paths(&paths)))?;
    command
        .env_remove("STAFF_FILE")
        .env_remove("STAFF_CONFIG")
        .env("HOME", home)
        .env("CONF_DIR", config_directory)
        .env("PATH", path);
    Ok(())
}

impl Projection {
    fn assert_decision_files(&self) -> TestResult<()> {
        for (path, bytes) in &self.decision_files {
            assert_eq!(
                &fs::read(path)?,
                bytes,
                "{} before selection",
                path.display()
            );
        }
        Ok(())
    }

    fn apply(mut self, effects: Vec<Effect>, replay: &DecisionReplay<'_>) -> TestResult<Self> {
        for (index, effect) in effects.into_iter().enumerate() {
            // Match the replay clock in next/oracle.py.
            let updated_at = format!("2100-01-01T00:00:00.{index:06}+00:00");
            match effect {
                Effect::AdvanceTicketCounter { value } => {
                    assert!(
                        value > self.ticket_counter,
                        "ticket counter did not increase"
                    );
                    self.ticket_counter = value;
                },
                Effect::TicketAdd { row } => self.add_ticket(row, &updated_at)?,
                Effect::TicketAssign { ticket, branch } => {
                    let row = self.queued_ticket(&ticket)?;
                    let branch = branch.strip_prefix("refs/heads/").unwrap_or(&branch);
                    row["state"] = json!("assigned");
                    row["branch"] = json!(format!("refs/heads/{branch}"));
                },
                Effect::TicketDrop { ticket } => {
                    self.drop_ticket(&ticket, &updated_at)?;
                },
                Effect::WaitForSync { unit } => {
                    let _ = self.sync_waits.insert(unit);
                },
                Effect::ClearSyncWait { unit } => {
                    let _ = self.sync_waits.remove(&unit);
                },
                Effect::WritePendingSync { target } => {
                    self.pending_sync = PendingSync::Present(format!("{target}\n"));
                },
                Effect::DeletePendingSync => {
                    assert!(
                        matches!(self.pending_sync, PendingSync::Present(_)),
                        "pending-sync file is absent"
                    );
                    self.pending_sync = PendingSync::Absent;
                },
                Effect::FollowDeclarations { tip, outcomes } => {
                    for reading in outcomes {
                        let row = self.finding(&reading.finding_id)?;
                        row.follow(&tip, reading, &updated_at)?;
                    }
                },
                Effect::Waive {
                    finding_ids,
                    reason,
                } => self.waive(replay, &finding_ids, &reason, &updated_at)?,
                Effect::Close { issue, reason } => {
                    self.decision_commands.push(vec![
                        "close".into(),
                        issue,
                        "--reason".into(),
                        reason,
                    ]);
                },
                Effect::Refresh { issue, parent } => {
                    let saved = self
                        .decision_files
                        .get_mut(Path::new(&issue))
                        .ok_or_else(|| format!("missing decision {issue}"))?;
                    *saved = replay.apply(
                        &DecisionReplayEffect::Refresh {
                            issue:  &issue,
                            parent: &parent,
                        },
                        &self.findings,
                    )?;
                    self.decision_commands.push(vec![
                        "refresh".into(),
                        issue,
                        "--parent".into(),
                        parent,
                    ]);
                },
                Effect::Start { issue } => self.decision_commands.push(vec!["start".into(), issue]),
                Effect::Renumber => self.decision_commands.push(vec!["renumber".into()]),
            }
        }
        Ok(self)
    }

    fn drop_ticket(&mut self, ticket: &str, updated_at: &str) -> TestResult<()> {
        let row = self.queued_ticket(ticket)?;
        row["state"] = json!("dropped");
        if row["kind"] == "proposal" {
            for finding in self.findings.values_mut() {
                if finding.state == "filed" && finding.build_ticket == ticket {
                    finding.build_ticket.clear();
                    finding.updated_at = updated_at.into();
                }
            }
        }
        Ok(())
    }

    fn waive(
        &mut self,
        replay: &DecisionReplay<'_>,
        finding_ids: &[String],
        reason: &str,
        updated_at: &str,
    ) -> TestResult<()> {
        self.judgments = replay.apply(
            &DecisionReplayEffect::Waive {
                finding_ids,
                reason,
                updated_at,
            },
            &self.findings,
        )?;
        for id in finding_ids {
            let row = self.finding(id)?;
            row.state = "waived".into();
            row.waive_provenance = "ledger".into();
            row.waived_by = "ledger".into();
            row.updated_at = updated_at.into();
            row.built_at.clear();
        }
        Ok(())
    }

    fn add_ticket(&mut self, mut row: Map<String, Value>, updated_at: &str) -> TestResult<()> {
        let id = row
            .get("id")
            .and_then(Value::as_str)
            .ok_or("ticket_add has no id")?
            .to_owned();
        assert_eq!(
            id.parse::<i64>()?,
            self.ticket_counter,
            "ticket_add counter"
        );
        let _ = row.remove("proposals");
        let finding_ids: Vec<String> = match row.get("finding_ids") {
            Some(ids) => serde_json::from_value(ids.clone())?,
            None => Vec::new(),
        };
        for finding_id in &finding_ids {
            let finding = self.finding(finding_id)?;
            finding.build_ticket.clone_from(&id);
            finding.updated_at = updated_at.into();
        }
        let proposal = row.remove("proposal").unwrap_or_else(|| json!(""));
        row.extend([
            ("state".into(), json!("queued")),
            ("branch".into(), json!("")),
            ("checkpoint".into(), json!("")),
            ("proposal".into(), proposal),
            ("finding_ids".into(), json!(finding_ids)),
        ]);
        assert!(
            self.tickets.insert(id, row).is_none(),
            "ticket_add repeated an id"
        );
        Ok(())
    }

    fn finding(&mut self, id: &str) -> TestResult<&mut FindingRow> {
        self.findings
            .get_mut(id)
            .ok_or_else(|| format!("missing finding {id}").into())
    }

    fn queued_ticket(&mut self, id: &str) -> TestResult<&mut Map<String, Value>> {
        let row = self
            .tickets
            .get_mut(id)
            .ok_or_else(|| format!("missing ticket {id}"))?;
        assert_eq!(row.get("state"), Some(&json!("queued")), "ticket {id}");
        Ok(row)
    }
}

impl DecisionReplay<'_> {
    fn apply<T: DeserializeOwned>(
        &self,
        effect: &DecisionReplayEffect<'_>,
        findings: &BTreeMap<String, FindingRow>,
    ) -> TestResult<T> {
        let output = output_with_input(
            oracle_command(self.checkout, self.root)?
                .arg("-")
                .arg(self.case)
                .arg("replay-effect")
                .arg(serde_json::to_string(&json!({
                    "effect": effect,
                    "findings": findings,
                }))?),
            ORACLE,
        )?;
        assert!(
            output.status.success(),
            "Python decision replay in {}: {}",
            self.case.display(),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(serde_json::from_slice(&output.stdout)?)
    }
}

impl FindingRow {
    fn follow(&mut self, tip: &str, reading: FollowedFinding, updated_at: &str) -> TestResult<()> {
        let (path, line) = match reading.declaration {
            FollowOutcome::DeclarationMoved { path, line } => (path, line),
            FollowOutcome::DeclarationRenamed { path, line } => {
                self.state = "built".into();
                if self.built_at.is_empty() {
                    self.built_at = updated_at.into();
                }
                self.person_read_by.clear();
                (path, line)
            },
            FollowOutcome::FindingSite => match reading.site_evidence {
                SiteProof::Unchanged { site } => (site.path, site.line),
                SiteProof::UnchangedNotProved => return Ok(()),
            },
            FollowOutcome::DeclarationRemoved => {
                self.state = "withdrawn".into();
                self.declaration_gone_at = tip.into();
                self.updated_at = updated_at.into();
                return Ok(());
            },
            FollowOutcome::DeclarationNotRead
            | FollowOutcome::DeclarationInPlace
            | FollowOutcome::DeclaredInSeveralFiles
            | FollowOutcome::DeclaredInAnotherCrate
            | FollowOutcome::DeclarationGoneFromFile
            | FollowOutcome::RenameAwaitingApproval
            | FollowOutcome::KeptForOpenBuild
            | FollowOutcome::TraitIdentityUncertain
            | FollowOutcome::OutsideRenameUnresolved
            | FollowOutcome::StatementNotFollowed => return Ok(()),
        };
        let Anchor::Anchored { commit } = reading.anchor else {
            return Err("cannot project a follow without an anchor".into());
        };
        self.followed_from = std::mem::replace(&mut self.path, path);
        self.followed_from_line = i64::try_from(self.line)?;
        self.followed_from_commit = commit;
        self.line = line;
        self.followed_at = tip.into();
        self.updated_at = updated_at.into();
        Ok(())
    }
}

fn read_entries(directory: &Path, entries: &mut BTreeMap<PathBuf, Entry>) -> TestResult<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        let value = if kind.is_dir() {
            read_entries(&path, entries)?;
            Entry::Directory
        } else if kind.is_symlink() && path.is_dir() {
            Entry::Symlink(fs::read_link(&path)?)
        } else {
            Entry::File(fs::read(&path)?)
        };
        let _ = entries.insert(path, value);
    }
    Ok(())
}
