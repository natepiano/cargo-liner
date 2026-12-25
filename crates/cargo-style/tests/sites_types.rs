//! Compare type and trait sites with the pinned Python ledger.

#[path = "sites/parity.rs"]
mod parity;
mod support;

use parity::run_sites_parity;
use support::TestResult;

#[test]
fn type_and_trait_sites_match_the_python_ledger() -> TestResult<()> {
    run_sites_parity("sites/types_oracle", "cargo-style-type-sites-")
}

/// The unreadable file repeats each kind of site and adds an impl of a readable trait. As
/// UTF-8, it changes the reply of every rule in the group. The group has no `pre_filter` rule,
/// because a prefilter refuses the file.
#[test]
fn type_and_trait_sites_skip_a_file_that_is_not_utf8() -> TestResult<()> {
    run_sites_parity("sites/unreadable_types", "cargo-style-unreadable-types-")
}
