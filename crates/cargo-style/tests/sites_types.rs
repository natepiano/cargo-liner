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
