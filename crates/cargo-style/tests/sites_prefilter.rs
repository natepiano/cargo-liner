//! Compare `pre_filter` sites with the pinned Python ledger.

#[path = "sites/parity.rs"]
mod parity;
mod support;

use parity::run_sites_parity;
use support::TestResult;

#[test]
fn prefilter_sites_match_the_python_ledger() -> TestResult<()> {
    compare_with_oracle("listed_sites_cases")?;
    compare_with_oracle("malformed_manifest_cases")
}

#[test]
fn invalid_prefilter_pattern_matches_the_python_refusal() -> TestResult<()> {
    compare_with_oracle("invalid_pattern_cases")
}

#[test]
fn failing_generator_refuses_the_prefilter_request() -> TestResult<()> {
    compare_with_oracle("invalid_generator_cases")
}

fn compare_with_oracle(entrypoint: &str) -> TestResult<()> {
    run_sites_parity(
        &format!("sites/{entrypoint}"),
        "cargo-style-prefilter-sites-",
        |_| true,
    )
}
