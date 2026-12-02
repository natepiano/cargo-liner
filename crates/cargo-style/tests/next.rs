//! Compare next outcomes and apply their effects to a copy of the initial state.

#[path = "support/ledger_revision.rs"]
mod ledger_revision;
#[path = "support/parity.rs"]
mod support;

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::Output;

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
use support::ParityCheckout;
use support::STATE_DIRECTORY;
use support::TestResult;
use support::output_with_input;
use support::parity_checkout;
use support::process::start;

const ORACLE: &[u8] = include_bytes!("next/oracle.py");

#[derive(Deserialize)]
struct NextCase {
    name:         String,
    unit:         String,
    #[serde(default)]
    staff_source: StaffSource,
    #[serde(flatten)]
    expected:     ExpectedResult,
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
    checkout: &'a Path,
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
}

#[test]
fn next_selects_new_retained_and_structure_tickets() -> TestResult<()> { compare_group("selected") }

#[test]
fn next_reads_read_windows_and_crate_targets() -> TestResult<()> { compare_group("phase-read") }

#[test]
fn next_reads_structure_held_and_waived_findings() -> TestResult<()> {
    compare_group("phase-structure")
}

#[test]
fn next_reads_proposal_cells_scope_needs_and_widened_paths() -> TestResult<()> {
    compare_group("phase-proposal")
}

#[test]
fn next_drops_or_keeps_queued_tickets() -> TestResult<()> { compare_group("queued") }

#[test]
fn next_resumes_assigned_tickets_at_capacity() -> TestResult<()> {
    compare_groups(["resume-capacity", "resume-pending-sync"])
}

#[test]
fn next_waits_for_checkpoint_footprints() -> TestResult<()> { compare_group("merge") }

#[test]
fn next_records_sync_waits_and_rechecks_the_board() -> TestResult<()> {
    compare_groups([
        "sync-tip-state",
        "sync-main-changes",
        "sync-unit-file",
        "sync-second-board",
    ])
}

#[test]
fn next_reports_structure_style_branch_and_family_waits() -> TestResult<()> {
    compare_groups([
        "idle-structure",
        "idle-style-branch",
        "idle-family-and-board",
    ])
}

#[test]
fn next_builds_approved_decisions() -> TestResult<()> {
    compare_groups([
        "approved-decision-build",
        "queued-proposal-build",
        "build-turn-structure-wait",
        "queued-reads-with-decisions",
    ])
}

#[test]
fn next_fills_decision_batches_to_their_limits() -> TestResult<()> {
    compare_groups([
        "decision-batch-files",
        "decision-batch-lines",
        "decision-batch-secondary-rule",
    ])
}

#[test]
fn next_drops_extra_tickets_for_a_queued_proposal() -> TestResult<()> {
    compare_group("queued-proposal-drops-extras")
}

#[test]
fn next_keeps_waits_and_queued_structure_on_a_build_turn() -> TestResult<()> {
    compare_groups(["build-turn-saved-waits", "build-turn-queued-structure"])
}

#[test]
fn next_selects_only_eligible_decisions() -> TestResult<()> {
    compare_groups([
        "decision-owner-and-family",
        "decision-former-store",
        "decision-approval-and-pin",
    ])
}

#[test]
fn next_reports_and_applies_declaration_follow_effects() -> TestResult<()> {
    compare_groups([
        "follow-moved-declaration",
        "follow-withdrawals",
        "follow-missing-body",
        "follow-unapproved-rename",
    ])
}

#[test]
fn next_keeps_unresolved_declarations_filed() -> TestResult<()> {
    compare_groups([
        "left-several-files",
        "left-another-crate",
        "left-missing-declaration",
    ])
}

#[test]
fn next_waives_only_settled_decision_findings() -> TestResult<()> {
    compare_groups([
        "decision-waive-absent-sites",
        "decision-waive-later-judgment",
        "decision-waive-held-judgment",
    ])
}

#[test]
fn next_checks_scope_rank_and_footprint_for_decisions() -> TestResult<()> {
    compare_groups([
        "decision-scope-and-rank",
        "decision-rank-exemption",
        "decision-structure-and-busy",
        "decision-unsynced-and-footprint",
    ])
}

#[test]
fn next_returns_decision_checkpoint_and_sync_waits() -> TestResult<()> {
    compare_group("decision-wait")
}

#[test]
fn next_checks_queued_structure_with_an_approved_finding() -> TestResult<()> {
    compare_group("queued-structure-decision")
}

#[test]
fn next_waits_for_a_queued_proposal_reference_added_on_main() -> TestResult<()> {
    compare_group("queued-proposal-main-reference")
}

#[test]
fn next_selects_a_read_after_a_waiver_releases_rank() -> TestResult<()> {
    compare_group("waiver-releases-rank")
}

#[test]
fn next_waits_for_a_reserved_split_destination_named_in_the_finding() -> TestResult<()> {
    compare_group("reserved-split-destination")
}

#[test]
fn next_keeps_a_followed_finding_after_its_queued_proposal_drops() -> TestResult<()> {
    compare_group("drop-keeps-followed-finding")
}

#[test]
fn next_follows_a_released_finding_on_the_second_board_read() -> TestResult<()> {
    compare_group("follow-after-queue-drop")
}

#[test]
fn next_rechecks_site_evidence_after_dropping_a_lower_rank_ticket() -> TestResult<()> {
    compare_group("site-after-queue-drop")
}

#[test]
fn next_checks_the_followed_site_before_taking_a_queued_proposal() -> TestResult<()> {
    compare_group("queued-rank-after-follow")
}

#[test]
fn next_keeps_a_queued_proposal_when_another_unit_holds_its_need() -> TestResult<()> {
    compare_group("queued-proposal-blocked-need")
}

#[test]
fn next_reports_rank_waits_at_a_followed_path() -> TestResult<()> {
    compare_group("rank-notes-after-follow")
}

#[test]
fn next_selects_coverage_on_a_path_released_by_follow() -> TestResult<()> {
    compare_group("coverage-after-follow")
}

#[test]
fn next_selects_a_decision_candidate_at_a_free_followed_path() -> TestResult<()> {
    compare_group("candidates-after-follow")
}

#[test]
fn next_admits_a_decision_when_follow_holds_the_stale_structure_cell() -> TestResult<()> {
    compare_group("stale-structure-after-follow")
}

#[test]
fn next_checks_removal_history_at_a_followed_destination() -> TestResult<()> {
    compare_group("followed-site-removals")
}

#[test]
fn next_checks_a_stored_finding_against_its_commit_history() -> TestResult<()> {
    compare_groups([
        "stored-site-divergent-history",
        "stored-site-removal-and-legacy-history",
    ])
}

#[test]
fn next_checks_the_holding_judgment_for_a_stored_finding() -> TestResult<()> {
    compare_groups([
        "stored-site-holder-pin-and-fingerprint",
        "stored-site-holder-ancestry",
        "stored-site-holder-removal",
        "stored-site-manifest-inputs",
        "stored-site-explicit-inputs",
        "stored-site-file-scope",
    ])
}

#[test]
fn next_checks_rule_pins_and_generations_for_a_stored_finding() -> TestResult<()> {
    compare_group("stored-site-pins")
}

#[test]
fn next_reports_rank_for_a_released_finding_without_a_pending_cell() -> TestResult<()> {
    compare_group("rank-after-queue-drop")
}

#[test]
fn next_keeps_the_values_exemption_in_a_spaced_test_attribute() -> TestResult<()> {
    compare_group("spaced-test-attribute")
}

#[test]
fn next_uses_rank_order_for_decision_rank_notes() -> TestResult<()> {
    compare_group("decision-rank-order")
}

#[test]
fn next_skips_a_decision_when_the_rule_link_cannot_be_read() -> TestResult<()> {
    compare_group("refresh-without-origin")
}

#[test]
fn next_uses_the_original_finding_path_for_rank_when_the_queue_is_empty() -> TestResult<()> {
    compare_group("rank-before-unqueued-follow")
}

#[test]
fn next_replays_build_fields_for_a_renamed_declaration() -> TestResult<()> {
    compare_groups([
        "followed-rename-new-build-time",
        "followed-rename-saved-build-time",
    ])
}

#[test]
fn next_refuses_a_missing_pushed_branch_point() -> TestResult<()> {
    compare_group("missing-branch")
}

#[test]
fn next_checks_decision_store_ownership() -> TestResult<()> { compare_group("decision-stores") }

#[test]
fn next_checks_legacy_decision_store_ownership() -> TestResult<()> {
    compare_group("legacy-decision-stores")
}

#[test]
fn next_keeps_legacy_decisions_when_staff_has_a_visitor() -> TestResult<()> {
    compare_group("visitor-staff")
}

#[test]
fn next_reads_staff_from_the_remote_authority() -> TestResult<()> { compare_group("remote-staff") }

#[test]
fn next_refuses_an_unsupported_staff_schema() -> TestResult<()> {
    compare_group("unsupported-staff-schema")
}

#[test]
fn next_checks_the_merged_predecessors_footprint() -> TestResult<()> {
    compare_group("merged-predecessor")
}

#[test]
fn next_expands_a_merged_predecessors_reference_paths() -> TestResult<()> {
    compare_group("merged-predecessor-reference")
}

#[test]
fn next_checks_the_reservation_for_an_empty_structure_ticket() -> TestResult<()> {
    compare_group("crate-reservation")
}

#[test]
fn next_preserves_all_rules_of_a_retained_listed_ticket() -> TestResult<()> {
    compare_group("retained-listed")
}

#[test]
fn next_advances_the_ticket_counter_and_refuses_legacy_ids() -> TestResult<()> {
    compare_group("ticket-counter")
}

#[test]
fn next_returns_a_stored_answer_only_while_its_inputs_hold() -> TestResult<()> {
    let ParityCheckout::Enabled(checkout) = parity_checkout() else {
        return Ok(());
    };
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

    for change in [
        AnswerInput::StateFile,
        AnswerInput::StaffFile,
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

/// A reply that only a stored answer can give.
const STORED_MARK: &str = r#"{"stored":"mark"}"#;
const STORED_MARK_LINE: &[u8] = b"{\"stored\":\"mark\"}\n";

/// One input of a stored answer, changed alone.
#[derive(Clone, Copy, Debug)]
enum AnswerInput {
    StateFile,
    StaffFile,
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

    fn next_without_store(&self) -> TestResult<Output> {
        run_next(self.root, self.directory, self.unit, StaffSource::Local)
    }

    fn database(&self) -> TestResult<Connection> {
        Ok(Connection::open(self.store.join("repo/selection.sqlite"))?)
    }

    /// Replace the stored reply with a mark, and prove that the next request returns the mark.
    fn assert_stored_answer_is_the_reply(&self) -> TestResult<()> {
        let marked = self.database()?.execute(
            "UPDATE next_answers SET reply = CAST(?1 AS BLOB) WHERE unit = ?2",
            [STORED_MARK, self.unit],
        )?;
        assert_eq!(marked, 1, "one stored answer for {}", self.unit);
        let output = self.next(self.unit)?;
        assert_eq!(
            output.stdout,
            STORED_MARK_LINE,
            "the stored answer: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }

    fn change(&self, input: AnswerInput) -> TestResult<()> {
        match input {
            AnswerInput::StateFile => append_line(&self.directory.join("state.json")),
            AnswerInput::StaffFile => append_line(&self.root.join("staff.json")),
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

fn compare_groups<const N: usize>(groups: [&str; N]) -> TestResult<()> {
    groups.into_iter().try_for_each(compare_group)
}

fn compare_group(group: &str) -> TestResult<()> {
    let ParityCheckout::Enabled(checkout) = parity_checkout() else {
        return Ok(());
    };
    let fixture = fixture_tempdir("cargo-style-next-");
    let root = fixture.path();
    for case in oracle_cases(&checkout, root, group)? {
        compare_case(&checkout, root, case)?;
    }
    Ok(())
}

/// Build the fixtures of one oracle group under `root` and return its cases.
fn oracle_cases(checkout: &Path, root: &Path, group: &str) -> TestResult<Vec<NextCase>> {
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

fn oracle_command(checkout: &Path, root: &Path) -> TestResult<FixtureCommand> {
    let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let helpers = env::join_paths([tests.join("queue"), tests.join("oracle")])?;
    let mut command = FixtureCommand::new(checkout.join("scripts/lib/py"));
    command
        .current_dir(checkout)
        .env("HOME", root.join("home"))
        .env("XDG_CACHE_HOME", root.join("python-cache"))
        .env("XDG_CONFIG_HOME", root.join("xdg-config"))
        .env("CONF_DIR", root.join("config"))
        .env("STYLE_HISTORY_NATE_STYLE_DIR", root.join("global-rules"))
        .env("STYLE_TEST_READER_SOURCE", "python")
        .env("PYTHONPATH", helpers)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null");
    Ok(command)
}

fn compare_case(checkout: &Path, root: &Path, case: NextCase) -> TestResult<()> {
    let NextCase {
        name,
        unit,
        staff_source,
        expected,
    } = case;
    let directory = root.join(&name);
    let mut before = BTreeMap::new();
    read_entries(&directory, &mut before)?;
    let output = run_next(root, &directory, &unit, staff_source)?;
    let mut after = BTreeMap::new();
    read_entries(&directory, &mut after)?;
    assert!(after == before, "{name}: next changed its input files");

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
        .arg(directory.join("state.json"));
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
        let value = if entry.file_type()?.is_dir() {
            read_entries(&path, entries)?;
            Entry::Directory
        } else {
            Entry::File(fs::read(&path)?)
        };
        let _ = entries.insert(path, value);
    }
    Ok(())
}
