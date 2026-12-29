//! Compare type and trait sites with the pinned Python ledger.

#[path = "sites/parity.rs"]
mod parity;
mod support;

use parity::SitesParityCase;
use parity::run_sites_parity;
use support::TestResult;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TypeGroup {
    FirstListingAndFieldNames,
    ChangedListingAndLocalRules,
    OtherGlobalRules,
}

impl SitesParityCase {
    fn group(&self) -> TypeGroup {
        match self.rule.as_str() {
            "--all" => match self.ledger.as_str() {
                "types.sqlite" => TypeGroup::FirstListingAndFieldNames,
                _ => TypeGroup::ChangedListingAndLocalRules,
            },
            rule if rule.starts_with("local:") => TypeGroup::ChangedListingAndLocalRules,
            rule if rule.starts_with("global:rust/field-") => TypeGroup::FirstListingAndFieldNames,
            _ => TypeGroup::OtherGlobalRules,
        }
    }
}

#[test]
fn first_listing_and_field_names_match_the_python_ledger() -> TestResult<()> {
    check_group(TypeGroup::FirstListingAndFieldNames)
}

#[test]
fn changed_listing_and_local_rules_match_the_python_ledger() -> TestResult<()> {
    check_group(TypeGroup::ChangedListingAndLocalRules)
}

#[test]
fn other_global_type_and_trait_rules_match_the_python_ledger() -> TestResult<()> {
    check_group(TypeGroup::OtherGlobalRules)
}

fn check_group(group: TypeGroup) -> TestResult<()> {
    run_sites_parity("sites/types_oracle", "cargo-style-type-sites-", |case| {
        case.group() == group
    })
}

/// The unreadable file repeats each kind of site and adds an impl of a readable trait. As
/// UTF-8, it changes the reply of every rule in the group. The group has no `pre_filter` rule,
/// because a prefilter refuses the file.
#[test]
fn type_and_trait_sites_skip_a_file_that_is_not_utf8() -> TestResult<()> {
    run_sites_parity(
        "sites/unreadable_types",
        "cargo-style-unreadable-types-",
        |_| true,
    )
}
