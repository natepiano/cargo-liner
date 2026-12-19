//! Adapt the reservation test to the recorded Python ledger.

use std::io;
use std::path::Path;

use cargo_berth_test_support::FixtureCommand;

pub(super) fn parity_checkout() -> io::Result<FixtureCommand> {
    let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let ledger = tests.join("fixed/ledger_read/oracle.json.gz");
    if !ledger.try_exists()? {
        return Err(io::Error::other("Missing reservation ledger fixture"));
    }

    let mut command = FixtureCommand::new("python3");
    command.env("CARGO_STYLE_FIXED_SUPPORT", tests.join("support"));
    Ok(command)
}
