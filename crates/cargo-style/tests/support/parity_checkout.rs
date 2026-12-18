//! Adapt the reservation test to the recorded Python ledger.

use std::io;
use std::path::Path;

use cargo_berth_test_support::FixtureCommand;

pub(crate) enum ParityCheckout {
    Enabled(LedgerFixture),
    Missing,
}

pub(crate) struct LedgerFixture;

impl LedgerFixture {
    pub(crate) fn command(&self) -> FixtureCommand {
        let mut command = FixtureCommand::new("python3");
        command.env(
            "CARGO_STYLE_FIXED_SUPPORT",
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support"),
        );
        command
    }
}

pub(crate) fn parity_checkout() -> io::Result<ParityCheckout> {
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixed/ledger_read/oracle.json.gz");
    let fixture = if file.try_exists()? {
        ParityCheckout::Enabled(LedgerFixture)
    } else {
        ParityCheckout::Missing
    };
    match fixture {
        ParityCheckout::Enabled(_) => Ok(fixture),
        ParityCheckout::Missing => Err(io::Error::other("Missing reservation ledger fixture")),
    }
}
