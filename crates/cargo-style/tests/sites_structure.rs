//! Compare structure sites with the pinned Python ledger.
//! Cover workspace member patterns, absolute paths, and TOML 1.0 parsing.
//! Compare the type and structure sites at two tips that share one state folder.

#[path = "../src/cache_constants.rs"]
mod cache_constants;
#[path = "sites/parity.rs"]
mod parity;
mod support;

use std::collections::BTreeSet;

use cache_constants::FACT_DATABASE_NAME;
use cache_constants::PARSE_COUNT_ENV;
use parity::ExpectedSites;
use parity::SitesParityCase;
use parity::run_sites_parity;
use rusqlite::Connection;
use support::TestResult;
use support::parity::test_process::private_directory;

const STRUCTURE_ORACLE: &str = "sites/structure_oracle";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StructureGroup {
    ListingsAndChangedTip,
    OtherRules,
}

impl SitesParityCase {
    fn group(&self) -> StructureGroup {
        if self.rule == "--all" || self.ledger == "structure changed.sqlite" {
            StructureGroup::ListingsAndChangedTip
        } else {
            StructureGroup::OtherRules
        }
    }
}

#[test]
fn structure_listings_and_changed_tip_match_the_python_ledger() -> TestResult<()> {
    check_group(StructureGroup::ListingsAndChangedTip)
}

#[test]
fn other_structure_rules_match_the_python_ledger() -> TestResult<()> {
    check_group(StructureGroup::OtherRules)
}

fn check_group(group: StructureGroup) -> TestResult<()> {
    run_sites_parity(STRUCTURE_ORACLE, "cargo-style-structure-sites-", |case| {
        case.group() == group
    })
}

#[test]
fn structure_sites_follow_a_changed_tip() -> TestResult<()> {
    compare_changed_tip(STRUCTURE_ORACLE, "cargo-style-structure-tips-")
}

#[test]
fn type_and_trait_sites_follow_a_changed_tip() -> TestResult<()> {
    compare_changed_tip("sites/types_oracle", "cargo-style-type-tips-")
}

/// List every rule at each tip of the group with one state folder. The second pass reads the
/// stored summaries.
fn compare_changed_tip(group: &str, directory_prefix: &str) -> TestResult<()> {
    let directory = private_directory(directory_prefix);
    let root = directory.path();
    let state = root.join("state");
    let cases = parity::oracle_cases(root, group, |case| case.rule == "--all")?;
    let tips: BTreeSet<_> = cases
        .iter()
        .filter_map(|case| match &case.expected {
            ExpectedSites::Reply(reply) => reply["observed"]["tip"].as_str(),
            ExpectedSites::Refusal { .. } => None,
        })
        .collect();
    assert_eq!(tips.len(), 2, "{group}: the cases do not compare two tips");
    for _ in 0..2 {
        for case in &cases {
            let difference =
                case.difference(root, parity::reader(&state).env_remove(PARSE_COUNT_ENV))?;
            assert_eq!(difference, None, "{group}");
        }
    }
    let database = state.join("repo").join(FACT_DATABASE_NAME);
    let stored: u32 = Connection::open(database)?.query_row(
        "SELECT count(*) FROM membership_summaries",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(stored, 2, "{group}: each tip stores one membership summary");
    Ok(())
}
