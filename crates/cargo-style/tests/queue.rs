//! Compare queue tickets with pinned Python and check each exclusion reason.

#[path = "../src/cache_constants.rs"]
mod cache_constants;
#[path = "support/cell_summary.rs"]
mod cell_summary;
#[path = "support/ledger_revision.rs"]
mod ledger_revision;
#[path = "support/search.rs"]
mod search;
#[path = "support/parity.rs"]
mod support;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Output;

use cache_constants::FACT_DATABASE_NAME;
use cache_constants::PARSE_COUNT_ENV;
use cell_summary::StoredSummary;
use cell_summary::clear_summaries;
use cell_summary::drop_ledger_revision;
use cell_summary::set_commits;
use cell_summary::set_ledger_revision;
use cell_summary::set_summaries;
use cell_summary::stored_summaries;
use ledger_revision::observed_revision;
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;
use support::STATE_DIRECTORY;
use support::TestResult;
use support::test_process;
use support::test_process::private_directory;

const UNIT: &str = "101";

#[derive(Deserialize)]
struct QueueCase {
    name:       String,
    exit_code:  i32,
    #[serde(default)]
    reply:      Value,
    #[serde(default)]
    diagnostic: String,
}

#[derive(Debug, Eq, PartialEq)]
enum FixtureEntry {
    Directory,
    File(Vec<u8>),
}

#[test]
fn queue_orders_structure_read_and_listed_tickets() -> TestResult<()> { compare_group("ordering") }

#[test]
fn queue_preserves_slices_and_checks_the_unit_base() -> TestResult<()> { compare_group("slices") }

#[test]
fn queue_explains_each_excluded_cell() -> TestResult<()> { compare_group("exclusions") }

#[test]
fn queue_respects_busy_holders_and_empty_states() -> TestResult<()> {
    compare_group("busy-and-empty")
}

#[test]
fn queue_opens_the_relative_proposal_path_from_the_ledger() -> TestResult<()> {
    compare_group("relative-proposal")
}

#[test]
fn queue_keeps_a_site_held_when_status_uses_a_compact_list() -> TestResult<()> {
    compare_group("compact-status-list")
}

#[test]
fn queue_observes_the_pushed_production_branch_point() -> TestResult<()> {
    compare_group("branch-point")
}

#[test]
fn queue_refuses_a_missing_pushed_branch_point() -> TestResult<()> {
    compare_group("missing-pushed-branch")
}

#[test]
fn queue_prioritizes_first_files_over_stale_cells() -> TestResult<()> {
    compare_group("first-files-before-stale")
}

#[test]
fn queue_keeps_order_when_first_files_have_no_pending_cells() -> TestResult<()> {
    compare_group("first-files-without-pending")
}

#[test]
fn queue_keeps_same_stem_rules_separate_by_scope() -> TestResult<()> {
    compare_group("same-stem-rules")
}

#[test]
fn queue_lists_word_and_regex_matches_in_shell_files() -> TestResult<()> {
    compare_group("shell-sites")
}

#[test]
fn queue_keeps_oversized_listed_files_whole_after_judgment() -> TestResult<()> {
    compare_group("whole-listed-files")
}

#[test]
fn queue_separates_ordinary_name_bindings_by_pending_file() -> TestResult<()> {
    compare_group("ordinary-name-bindings")
}

#[test]
fn queue_groups_ordinary_rules_by_pending_file() -> TestResult<()> {
    compare_group("grouped-read-rules")
}

#[test]
fn queue_ranks_stale_reads_and_omits_current_rule_path_pairs() -> TestResult<()> {
    compare_group("stale-read-order")
}

#[test]
fn queue_releases_held_cells_for_each_non_open_proposal_status() -> TestResult<()> {
    compare_group("non-open-proposals")
}

#[test]
fn queue_selects_a_never_held_cell_after_a_sibling_changes() -> TestResult<()> {
    compare_group("never-held-stale-cell")
}

#[test]
fn queue_ignores_current_cells_of_another_family_in_structure_ranking() -> TestResult<()> {
    compare_group("current-other-family")
}

#[test]
fn queue_blocks_a_read_for_a_filed_higher_rank_finding() -> TestResult<()> {
    compare_group("rank-after-judgment")
}

#[test]
fn queue_blocks_names_with_structure_judged_at_the_unit_tip() -> TestResult<()> {
    compare_group("stale-structure-at-base")
}

#[test]
fn queue_keeps_only_pending_structure_pairs_after_manifest_judgment() -> TestResult<()> {
    compare_group("pending-structure-pairs")
}

#[test]
fn queue_reissues_a_held_cell_after_its_rule_is_restored() -> TestResult<()> {
    compare_group("restored-rule-body")
}

#[test]
fn queue_leaves_names_eligible_beside_unchanged_held_structure() -> TestResult<()> {
    compare_group("held-structure")
}

#[test]
fn queue_releases_a_held_cell_when_its_file_changes() -> TestResult<()> {
    compare_group("edited-held-file")
}

#[test]
fn queue_holds_a_cell_only_if_every_finding_has_an_open_proposal() -> TestResult<()> {
    compare_group("all-findings-filed")
}

#[test]
fn queue_retains_partial_structure_sites_then_allows_family_reads() -> TestResult<()> {
    compare_group("partial-structure")
}

#[test]
fn queue_keeps_pending_structure_pairs_after_a_names_assignment() -> TestResult<()> {
    compare_group("names-assigned")
}

#[test]
fn queue_counts_only_names_cells_in_the_names_pilot_scope() -> TestResult<()> {
    compare_group("structure-pilot")
}

#[test]
fn queue_ignores_structure_pressure_from_a_family_without_a_unit() -> TestResult<()> {
    compare_group("missing-family")
}

#[test]
fn queue_keeps_stale_read_order_after_excluding_structure() -> TestResult<()> {
    compare_group("ordinary-order-after-structure")
}

#[test]
fn queue_skips_a_cell_after_its_ticket_checkpoint_restamps_the_verdict() -> TestResult<()> {
    compare_group("checkpoint-owned-edits")
}

#[test]
fn queue_reissues_a_cell_after_an_outside_change_before_checkpoint() -> TestResult<()> {
    compare_group("checkpoint-outside-edit")
}

#[test]
fn queue_releases_an_old_held_verdict_for_a_new_rule_body() -> TestResult<()> {
    compare_group("held-judgment-rule-change")
}

#[test]
fn queue_reissues_waived_cells_when_their_file_or_rule_changes() -> TestResult<()> {
    compare_group("waived-inputs")
}

#[test]
fn queue_reissues_a_judgment_when_its_named_read_changes() -> TestResult<()> {
    compare_group("named-reads")
}

#[test]
fn queue_uses_the_latest_clean_judgment_after_an_older_hold() -> TestResult<()> {
    compare_group("latest-clean")
}

#[test]
fn queue_ignores_waived_findings_beside_open_proposals() -> TestResult<()> {
    compare_group("waived-and-filed")
}

#[test]
fn queue_reissues_a_held_cell_with_only_final_findings() -> TestResult<()> {
    compare_group("only-final-findings")
}

#[test]
fn queue_excludes_widened_paths_and_rename_references_held_by_peers() -> TestResult<()> {
    compare_group("widened-and-reference-paths")
}

/// The cell projection is stored, served on a hit and replaced when it is damaged or an input
/// changes.
#[test]
fn queue_stores_and_replaces_the_cell_projection() -> TestResult<()> {
    let fixture = private_directory("cargo-style-queue-summary-");
    let root = fixture.path();
    let state = root.join("state");
    let database = state.join("repo").join(FACT_DATABASE_NAME);
    // Each program start adds disk work. One case with all ticket kinds proves the projection.
    let mut case = oracle_cases(root, "ordering")?
        .into_iter()
        .find(|case| case.name == "ordering")
        .ok_or("the ordering group has no ordering case")?;
    let ledger = root.join(&case.name).join("ledger.sqlite");
    clear_summaries(&database)?;
    drop_ledger_revision(&ledger)?;
    observe_revision(&mut case.reply, &json!("absent"));
    compare_case(root, &state, &case)?;
    assert!(
        stored_summaries(&database)?.is_empty(),
        "{}: a ledger without ledger_revision stored cells",
        case.name
    );

    set_ledger_revision(&ledger, 1)?;
    observe_revision(&mut case.reply, &json!({ "revision": 1 }));
    compare_case(root, &state, &case)?;
    let filled = stored_summaries(&database)?;
    assert!(
        !filled.is_empty(),
        "{}: the cold run stored no cells",
        case.name
    );
    compare_case(root, &state, &case)?;
    assert_eq!(
        stored_summaries(&database)?,
        filled,
        "{}: a hit changed the stored cells",
        case.name
    );

    // Planted empty cells are served as stored, so a hit projects nothing.
    set_summaries(&database, b"[]")?;
    let output = run_case(root, &state, &case.name)?;
    let served: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(output.status.code(), Some(case.exit_code));
    assert_ne!(
        sorted(served),
        sorted(case.reply.clone()),
        "the planted cells were not served"
    );

    // A revision that resolves now and did not at the store makes the cells stale.
    set_commits(&database, r#"{"HEAD":"Unresolved"}"#)?;
    compare_case(root, &state, &case)?;
    assert_eq!(
        stored_summaries(&database)?,
        filled,
        "{}: stale cells were not replaced",
        case.name
    );

    // Damaged cells are projected fresh and replaced.
    set_summaries(&database, b"not cells")?;
    compare_case(root, &state, &case)?;
    assert_eq!(
        stored_summaries(&database)?,
        filled,
        "{}: damaged cells were not replaced",
        case.name
    );

    // The reply observes the new revision while each request keeps its row.
    let row_ids = || -> rusqlite::Result<BTreeMap<String, i64>> {
        let store = Connection::open(&database)?;
        let mut statement = store.prepare("SELECT request,rowid FROM cell_summaries")?;
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect()
    };
    let original = row_ids()?;
    set_ledger_revision(&ledger, 2)?;
    observe_revision(&mut case.reply, &json!({ "revision": 2 }));
    compare_case(root, &state, &case)?;
    assert_eq!(row_ids()?, original, "{}", case.name);
    assert_eq!(stored_summaries(&database)?, filled, "{}", case.name);

    compare_changed_judgment(root, &state, &ledger, &case, &filled)
}

fn compare_changed_judgment(
    root: &Path,
    state: &Path,
    ledger: &Path,
    case: &QueueCase,
    filled: &[StoredSummary],
) -> TestResult<()> {
    // Change a current judgment and restore the revision to isolate the content key.
    Connection::open(ledger)?.execute_batch(
        "UPDATE judgments SET input_fingerprint='changed'
         WHERE rule='local:docs/style/structure.md' AND path='crates/delta/src/lib.rs'",
    )?;
    set_ledger_revision(ledger, 2)?;
    let empty = root.join("empty-store");
    let warm = run_case(root, state, &case.name)?;
    let cold = run_case(root, &empty, &case.name)?;
    assert_eq!(warm.status.code(), Some(case.exit_code));
    assert_eq!(warm.status, cold.status);
    assert_eq!(warm.stderr, cold.stderr);
    assert_eq!(
        sorted(serde_json::from_slice(&warm.stdout)?),
        sorted(serde_json::from_slice(&cold.stdout)?),
        "{}",
        case.name
    );
    let rekeyed = stored_summaries(&state.join("repo").join(FACT_DATABASE_NAME))?;
    assert_eq!(rekeyed.len(), filled.len(), "{}", case.name);
    assert!(filled.len() > 1);
    let mut changed = 0;
    for (after, before) in rekeyed.iter().zip(filled) {
        assert_eq!(after.request, before.request, "{}", case.name);
        let request: Value = serde_json::from_str(&after.request)?;
        if request["rule"] == "local:docs/style/structure.md" {
            assert_ne!(after.key, before.key);
            changed += 1;
        } else {
            assert_eq!(after, before);
        }
    }
    assert_eq!(changed, 1);
    assert_eq!(
        rekeyed,
        stored_summaries(&empty.join("repo").join(FACT_DATABASE_NAME))?,
        "{}",
        case.name
    );
    Ok(())
}

/// Expect the ledger revision that the fixture ledger now holds.
fn observe_revision(reply: &mut Value, revision: &Value) {
    if let Some(observed) = reply.pointer_mut("/observed/ledger_revision") {
        observed.clone_from(revision);
    }
}

fn sorted(mut reply: Value) -> Value {
    sort_exclusions(&mut reply);
    reply
}

fn compare_group(group: &str) -> TestResult<()> {
    let fixture = private_directory("cargo-style-queue-");
    let root = fixture.path();
    for case in oracle_cases(root, group)? {
        let state = private_directory("cargo-style-queue-state-");
        compare_case(root, state.path(), &case)?;
    }
    Ok(())
}

fn oracle_cases(root: &Path, group: &str) -> TestResult<Vec<QueueCase>> {
    fs::create_dir(root.join("home"))?;
    let output = support::restore(root, &format!("queue/{group}"))?;
    assert!(
        output.status.success(),
        "Python queue oracle ({group}): {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let cases: Vec<QueueCase> = serde_json::from_slice(&output.stdout)?;
    assert!(
        !cases.is_empty(),
        "Python returned no queue cases for {group}"
    );
    Ok(cases)
}

fn compare_case(root: &Path, state: &Path, case: &QueueCase) -> TestResult<()> {
    let QueueCase {
        name,
        exit_code,
        reply,
        diagnostic: expected_diagnostic,
    } = case;
    let output = run_case(root, state, name)?;
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(*exit_code),
        "{name}: {diagnostic}"
    );
    if expected_diagnostic.is_empty() {
        assert!(diagnostic.is_empty(), "{name}: {diagnostic}");
        let actual: Value = serde_json::from_slice(&output.stdout)?;
        let mut expected = reply.clone();
        // A queue reply observes the case ledger; an unavailable reply reads no ledger.
        if expected["status"] == "queue" {
            let ledger = root.join(name).join("ledger.sqlite");
            observe_revision(&mut expected, &observed_revision(&ledger)?);
        }
        assert_eq!(sorted(actual), sorted(expected), "{name}");
    } else {
        assert!(
            diagnostic.contains(expected_diagnostic.as_str()),
            "{name}: {diagnostic}"
        );
        assert!(output.stdout.is_empty(), "{name} returned a reply");
    }
    Ok(())
}

/// Run one case with the reader state in `state`, and prove that its fixture did not change.
fn run_case(root: &Path, state: &Path, name: &str) -> TestResult<Output> {
    let directory = root.join(name);
    let repo = directory.join("repo");
    let mut before = BTreeMap::new();
    read_entries(&directory, &mut before)?;
    let output = test_process::output(
        Command::new(env!("CARGO_BIN_EXE_cargo-style"))
            .current_dir(&directory)
            .env("PATH", search::path()?)
            .env("HOME", root.join("home"))
            .env(STATE_DIRECTORY, state)
            .env_remove(PARSE_COUNT_ENV)
            .env("XDG_CONFIG_HOME", root.join("xdg-config"))
            .env("STYLE_HISTORY_NATE_STYLE_DIR", root.join("global-rules"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["queue", "--repo"])
            .arg(repo)
            .arg("--ledger")
            .arg(directory.join("ledger.sqlite"))
            .args(["--unit", UNIT, "--state"])
            .arg(directory.join("state.json")),
    )?;
    let mut after = BTreeMap::new();
    read_entries(&directory, &mut after)?;
    assert!(
        before.keys().eq(after.keys()),
        "{name} changed fixture paths"
    );
    for (path, entry) in before {
        assert!(
            after.get(&path) == Some(&entry),
            "{name} changed {}",
            path.display()
        );
    }
    Ok(output)
}

fn sort_exclusions(reply: &mut Value) {
    if let Some(exclusions) = reply.get_mut("exclusions").and_then(Value::as_array_mut) {
        exclusions.sort_by_cached_key(Value::to_string);
    }
}

fn read_entries(directory: &Path, entries: &mut BTreeMap<PathBuf, FixtureEntry>) -> TestResult<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        let value = if entry.file_type()?.is_dir() {
            read_entries(&path, entries)?;
            FixtureEntry::Directory
        } else {
            FixtureEntry::File(fs::read(&path)?)
        };
        let _ = entries.insert(path, value);
    }
    Ok(())
}
